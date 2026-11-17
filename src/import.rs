// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The `import` command: a directory of release archives read into the
store and the database. The directory is laid out as the collection it
was written for: one subdirectory per section (`wp-core`, `wp-plugins`,
`wp-themes`, `composer`, `drupal`, `apps`). Which release an archive is
it says itself ([identify]); the section it is filed in is the hint
that decides between two readings. An archive that cannot be identified
fails with the reason and is left for `ingest --file`, where the key is
spelled out.
*/

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use anyhow::{Context, Result, bail};
use futures_util::stream::{self, StreamExt};
use knownfiles_model::digest::from_hex;
use knownfiles_model::{Ecosystem, Kind, ReleaseKey, Source};
use sqlx::PgPool;
use strum::{Display, EnumString};
use tokio::task;
use walkdir::WalkDir;

use crate::archive::{ArchiveFormat, Limits};
use crate::hash::Sums;
use crate::identify::identify;
use crate::ingest::{self, Contents, Outcome, Recorded};
use crate::store::Store;

/// The fewest archives read at a time, where the machine's size is not known.
const MIN_PARALLEL: usize = 2;

static SEL_ARCHIVE_KNOWN: &str = "SELECT EXISTS (SELECT 1 FROM release WHERE archive_blake3 = $1)";

/// The subdirectories of a collection, each named as it is on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumString)]
#[strum(serialize_all = "kebab-case")]
pub enum Section {
    WpCore,
    WpPlugins,
    WpThemes,
    Composer,
    /// Drupal core
    Drupal,
    /// Whatever has no ecosystem: named by its file, `<name>-<version>`
    Apps,
}

/// The counts of a run, for its last line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub ingested: usize,
    pub kept: usize,
    pub failed: usize,
}

/// One archive found in a collection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    path: PathBuf,
    format: ArchiveFormat,
    /// [None] when the archive is not under a section's directory.
    section: Option<Section>,
}

impl Section {
    /// What an archive filed here is expected to be.
    fn expects(self) -> (Ecosystem, Kind) {
        match self {
            Self::WpCore => (Ecosystem::Wordpress, Kind::Core),
            Self::WpPlugins => (Ecosystem::Wordpress, Kind::Plugin),
            Self::WpThemes => (Ecosystem::Wordpress, Kind::Theme),
            Self::Composer => (Ecosystem::Composer, Kind::Package),
            Self::Drupal => (Ecosystem::Drupal, Kind::Core),
            Self::Apps => (Ecosystem::App, Kind::Package),
        }
    }
}

/// The archives under `dir`, each with the section its first directory names.
fn find(dir: &Path) -> Result<Vec<Found>> {
    let mut found = Vec::new();
    for entry in WalkDir::new(dir).sort_by_file_name() {
        let entry = entry?;
        let (true, Some(format)) =
            (entry.file_type().is_file(), ArchiveFormat::of_path(entry.path()))
        else {
            continue;
        };
        let section: Option<Section> = entry
            .path()
            .strip_prefix(dir)
            .ok()
            .and_then(|rel| rel.components().next())
            .and_then(|first| first.as_os_str().to_str())
            .and_then(|name| name.parse().ok());
        found.push(Found { path: entry.into_path(), format, section });
    }
    Ok(found)
}

/// One archive: read, identified and recorded; [None] if a release was read from it already.
async fn one(
    pool: &PgPool,
    store: Arc<dyn Store>,
    limits: Limits,
    found: Found,
) -> Result<Option<(Recorded, ReleaseKey)>> {
    let Found { path, format, section } = found;
    let stem: String = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => format.stem(name).to_string(),
        None => bail!("its name is not UTF-8"),
    };
    let hashed = path.clone();
    let whole: Sums = task::spawn_blocking(move || ingest::whole_sums(&hashed)).await??;
    let digest: Vec<u8> = from_hex(&whole.blake3).context("a digest of ours is not hex")?;
    if sqlx::query_scalar(SEL_ARCHIVE_KNOWN).bind(&digest).fetch_one(pool).await? {
        return Ok(None);
    }
    let (contents, key) = task::spawn_blocking(move || -> Result<(Contents, ReleaseKey)> {
        let contents: Contents = ingest::read(&path, format, whole, store.as_ref(), &limits)?;
        let hint: Option<(Ecosystem, Kind)> = section.map(Section::expects);
        let key: ReleaseKey = identify(&contents, store.as_ref(), &stem, hint)?;
        Ok((contents, key))
    })
    .await??;
    for skipped in &contents.skipped {
        eprintln!("{key}: left out: {skipped}");
    }
    match ingest::record(pool, &key, Source::Import, &contents).await? {
        Outcome::Ingested(done) => Ok(Some((done, key))),
        Outcome::Kept(_) => Ok(None),
    }
}

/// The command: every archive under `dir`, several at a time, each held to `limits`.
pub async fn run(pool: &PgPool, store: Arc<dyn Store>, limits: Limits, dir: &Path) -> Result<Totals> {
    let found: Vec<Found> = find(dir)?;
    let parallel: usize = thread::available_parallelism().map_or(MIN_PARALLEL, |n| n.get());
    let mut outcomes = stream::iter(found)
        .map(|found| {
            let store = Arc::clone(&store);
            async move {
                let shown: String = found.path.display().to_string();
                (shown, one(pool, store, limits, found).await)
            }
        })
        .buffer_unordered(parallel);
    let mut totals = Totals::default();
    while let Some((shown, outcome)) = outcomes.next().await {
        match outcome {
            Ok(Some((done, key))) => {
                totals.ingested += 1;
                println!("{key}: revision {}, {} files", done.revision, done.files);
            }
            Ok(None) => totals.kept += 1,
            Err(e) => {
                totals.failed += 1;
                eprintln!("failed: {shown}: {e:#}");
            }
        }
    }
    Ok(totals)
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use std::fs;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use tar::{Builder, Header};

    use super::*;
    use crate::archive::tests::{Scratch, sample_tar_gz, sample_zip};
    use crate::db;
    use crate::store::DirStore;

    static SEL_KEYS: &str = "SELECT c.ecosystem::text, c.kind, c.slug, r.version, r.archive_root \
        FROM release r JOIN component c ON c.id = r.component_id \
        ORDER BY c.ecosystem, c.kind, c.slug, r.version";

    /// A gzipped tar of `files` under the directory `top`.
    fn tar_gz(top: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        for (path, data) in files {
            let mut header = Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            tar.append_data(&mut header, format!("{top}/{path}"), *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn a_section_is_named_as_its_directory() {
        assert_eq!("wp-plugins".parse(), Ok(Section::WpPlugins));
        assert_eq!(Section::Apps.to_string(), "apps");
        assert_eq!(Section::Drupal.expects(), (Ecosystem::Drupal, Kind::Core));
    }

    #[tokio::test]
    async fn a_collection_is_read_once_and_what_cannot_be_identified_fails() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let scratch = Scratch::new("import");
        let store: Arc<dyn Store> = Arc::new(DirStore::open(&scratch.0.join("store")).unwrap());
        let dir: PathBuf = scratch.0.join("vendor-arch");
        let put = |path: &str, data: Vec<u8>| {
            let path: PathBuf = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        };
        let composer_json: &[u8] = br#"{"name": "acme/demo-lib", "type": "library"}"#;
        let headed: &[u8] = b"<?php\n/*\nPlugin Name: Headed\nVersion: 2.5.3\n*/\n";
        put("wp-plugins/demo.1.0.zip", sample_zip());
        put("apps/demo-1.0.tar.gz", sample_tar_gz());
        put(
            "composer/acme-demo-lib.2.0.1.tar.gz",
            tar_gz("demo-lib-2.0.1", &[("composer.json", composer_json), ("src/Demo.php", b"<?php\n")]),
        );
        // named by what is in them: a plugin without a version in its name, a package filed elsewhere
        put("wp-plugins/headed.tar.gz", tar_gz("headed", &[("headed.php", headed)]));
        put("drupal/tool-8.4.12.tar.gz", tar_gz("tool-8.4.12", &[("composer.json", br#"{"name": "acme/tool"}"#)]));
        // none of these can be identified: no version, a damaged archive, a header against the name, nothing
        put("wp-plugins/bare.tar.gz", tar_gz("bare", &[("bare.php", b"<?php\n")]));
        put("wp-plugins/broken.1.0.zip", b"not a zip".to_vec());
        put("wp-plugins/headed.2.5.4.tar.gz", tar_gz("headed", &[("headed.php", headed), ("x", b"")]));
        put("elsewhere/thing.1.0.tar.gz", tar_gz("thing", &[("readme.txt", b"thing")]));
        put("wp-plugins/demo.1.0.zip.manifest.json", b"{}".to_vec());

        let totals: Totals = run(&pool, Arc::clone(&store), Limits::NONE, &dir).await.unwrap();
        assert_eq!(totals, Totals { ingested: 5, kept: 0, failed: 4 });
        let keys: Vec<(String, String, String, String, String)> =
            sqlx::query_as(SEL_KEYS).fetch_all(&pool).await.unwrap();
        let key = |e: &str, k: &str, s: &str, v: &str, root: &str| {
            (e.to_string(), k.to_string(), s.to_string(), v.to_string(), root.to_string())
        };
        assert_eq!(
            keys,
            [
                key("wordpress", "plugin", "demo", "1.0", "demo"),
                key("wordpress", "plugin", "headed", "2.5.3", "headed"),
                key("composer", "package", "acme/demo-lib", "2.0.1", "demo-lib-2.0.1"),
                key("composer", "package", "acme/tool", "8.4.12", "tool-8.4.12"),
                key("app", "package", "demo", "1.0", "demo"),
            ]
        );
        // a second run reads nothing again
        let again: Totals = run(&pool, store, Limits::NONE, &dir).await.unwrap();
        assert_eq!(again, Totals { ingested: 0, kept: 5, failed: 4 });
    }
}
