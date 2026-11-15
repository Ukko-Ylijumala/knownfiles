// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The `import` command: a directory of release archives read into the
store and the database. The directory is laid out as the collection it
was written for: one subdirectory per section (`wp-core`, `wp-plugins`,
`wp-themes`, `composer`, `drupal`, `apps`), each with its own way of
naming an archive after its release. An archive whose name does not
give its release unambiguously fails with the reason and is left for
`ingest --file`, where the key is spelled out.
*/

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::stream::{self, StreamExt};
use knownfiles_model::digest::from_hex;
use knownfiles_model::{Ecosystem, Kind, ReleaseKey, Source};
use serde::Deserialize;
use sqlx::PgPool;
use strum::{Display, EnumString};
use tokio::task;
use walkdir::WalkDir;

use crate::archive::ArchiveFormat;
use crate::hash::Sums;
use crate::ingest::{self, Contents, Outcome, Recorded};
use crate::store::{Shelf, Store};

/// What a WordPress core archive's name begins with.
const WP_CORE_PREFIX: &str = "wordpress-";
/// The name of Drupal core's archives.
const DRUPAL_CORE_NAME: &str = "drupal";
/// A Composer package's own description, at its root.
const COMPOSER_JSON: &str = "composer.json";
/// The longest `composer.json` read for a package's name.
const COMPOSER_JSON_MAX: u64 = 4 * 1024 * 1024;
/// The fewest archives read at a time, where the machine's size is not known.
const MIN_PARALLEL: usize = 2;

static SEL_ARCHIVE_KNOWN: &str = "SELECT EXISTS (SELECT 1 FROM release WHERE archive_blake3 = $1)";

/// The subdirectories of a collection, each named as it is on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumString)]
#[strum(serialize_all = "kebab-case")]
pub enum Section {
    /// `wordpress-<version>.zip`
    WpCore,
    /// `<slug>.<version>.zip`, wordpress.org's own naming
    WpPlugins,
    WpThemes,
    /// `<vendor>-<package>.<version>.tar.gz`; the vendor ends where the archive's `composer.json` says
    Composer,
    /// `drupal-<version>.tar.gz`
    Drupal,
    /// `<name>-<version>.tar.gz`
    Apps,
}

/// The part of a `composer.json` that is read.
#[derive(Debug, Deserialize)]
struct ComposerJson {
    #[serde(default)]
    name: Option<String>,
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

/// The name a Composer package gives itself, read out of the store where the archive's contents are.
fn composer_name(contents: &Contents, store: &dyn Store) -> Result<String> {
    let path: String = match contents.top() {
        Some(top) => format!("{top}/{COMPOSER_JSON}"),
        None => COMPOSER_JSON.to_string(),
    };
    let sums: &Sums = contents.files.get(&path).with_context(|| format!("it has no {path}"))?;
    let mut text = String::new();
    store.get(Shelf::Blob, &sums.blake3)?.take(COMPOSER_JSON_MAX).read_to_string(&mut text)?;
    let json: ComposerJson = serde_json::from_str(&text).with_context(|| format!("its {path}"))?;
    json.name.with_context(|| format!("its {path} has no name"))
}

/**
The release an archive in `section` is, by its file name without the
format's ending (`stem`). `composer_name` is asked only for a Composer
archive, whose file name alone does not say where the vendor ends.
*/
fn key_of(
    section: Section,
    stem: &str,
    composer_name: impl FnOnce() -> Result<String>,
) -> Result<ReleaseKey> {
    let no_version = || anyhow!("{stem:?} does not name a version");
    let key = match section {
        Section::WpCore => {
            let version: &str = stem.strip_prefix(WP_CORE_PREFIX).ok_or_else(no_version)?;
            ReleaseKey::core(Ecosystem::Wordpress, version, "")?
        }
        Section::WpPlugins | Section::WpThemes => {
            let kind = if section == Section::WpPlugins { Kind::Plugin } else { Kind::Theme };
            let (slug, version) = stem.split_once('.').ok_or_else(no_version)?;
            ReleaseKey::new(Ecosystem::Wordpress, kind, slug, version, "")?
        }
        Section::Composer => {
            let name: String = composer_name()?;
            let prefix: String = format!("{}.", name.replace('/', "-"));
            let Some(version) = stem.strip_prefix(prefix.as_str()) else {
                bail!("its composer.json names it {name}, which {stem:?} does not begin with");
            };
            ReleaseKey::new(Ecosystem::Composer, Kind::Package, &name, version, "")?
        }
        Section::Drupal => match stem.rsplit_once('-') {
            Some((DRUPAL_CORE_NAME, version)) => ReleaseKey::core(Ecosystem::Drupal, version, "")?,
            _ => bail!("{stem:?} is not Drupal core, and nothing else is known by name here"),
        },
        Section::Apps => {
            let (name, version) = stem.rsplit_once('-').ok_or_else(no_version)?;
            ReleaseKey::new(Ecosystem::App, Kind::Package, name, version, "")?
        }
    };
    Ok(key)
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

/// One archive: read, named and recorded; [None] if a release was read from it already.
async fn one(
    pool: &PgPool,
    store: Arc<dyn Store>,
    found: Found,
) -> Result<Option<(Recorded, ReleaseKey)>> {
    let Found { path, format, section } = found;
    let Some(section) = section else {
        bail!("not under a section's directory");
    };
    let stem: String = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => format.stem(name).to_string(),
        None => bail!("its name is not UTF-8"),
    };
    // a name that gives no key fails before anything is read, known archive or not
    let named: Option<ReleaseKey> = match section {
        Section::Composer => None,
        _ => Some(key_of(section, &stem, || bail!("only a Composer archive is asked"))?),
    };
    let hashed = path.clone();
    let whole: Sums = task::spawn_blocking(move || ingest::whole_sums(&hashed)).await??;
    let digest: Vec<u8> = from_hex(&whole.blake3).context("a digest of ours is not hex")?;
    if sqlx::query_scalar(SEL_ARCHIVE_KNOWN).bind(&digest).fetch_one(pool).await? {
        return Ok(None);
    }
    let (contents, key) = task::spawn_blocking(move || -> Result<(Contents, ReleaseKey)> {
        let contents: Contents = ingest::read(&path, format, whole, store.as_ref())?;
        let key: ReleaseKey = match named {
            Some(key) => key,
            None => key_of(section, &stem, || composer_name(&contents, store.as_ref()))?,
        };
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

/// The command: every archive under `dir`, several at a time.
pub async fn run(pool: &PgPool, store: Arc<dyn Store>, dir: &Path) -> Result<Totals> {
    let found: Vec<Found> = find(dir)?;
    let parallel: usize = thread::available_parallelism().map_or(MIN_PARALLEL, |n| n.get());
    let mut outcomes = stream::iter(found)
        .map(|found| {
            let store = Arc::clone(&store);
            async move {
                let shown: String = found.path.display().to_string();
                (shown, one(pool, store, found).await)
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
    fn a_section_names_its_archives_its_own_way() {
        let composer = |name: &'static str| move || Ok(name.to_string());
        let unasked = || -> Result<String> { panic!("only a Composer archive is asked") };
        for (section, stem, key) in [
            (Section::WpCore, "wordpress-6.4.3", "wordpress/core/wordpress/6.4.3"),
            (Section::WpPlugins, "akismet.5.3", "wordpress/plugin/akismet/5.3"),
            (Section::WpPlugins, "wpforms-lite.2.0.0.4", "wordpress/plugin/wpforms-lite/2.0.0.4"),
            (Section::WpThemes, "twentytwenty.2.1", "wordpress/theme/twentytwenty/2.1"),
            (Section::Drupal, "drupal-7.103", "drupal/core/drupal/7.103"),
            (Section::Apps, "elfinder-2.1.24", "app/package/elfinder/2.1.24"),
            (Section::Apps, "timthumb-master", "app/package/timthumb/master"),
        ] {
            assert_eq!(key_of(section, stem, unasked).unwrap().to_string(), key, "{stem}");
        }
        for (section, stem) in [
            (Section::WpCore, "wp-6.4.3"),
            (Section::WpPlugins, "wp-db-backup"),
            (Section::Drupal, "drush-8.4.12"),
            (Section::Apps, "moodle"),
        ] {
            assert!(key_of(section, stem, unasked).is_err(), "{stem}");
        }
        // Composer: the package's own name says where the vendor ends, and must be the file's
        let key = key_of(Section::Composer, "voku-portable-utf8.6.1.1", composer("voku/portable-utf8"));
        assert_eq!(key.unwrap().to_string(), "composer/package/voku/portable-utf8/6.1.1");
        let renamed = key_of(Section::Composer, "guzzlehttp-guzzle.1.0.4", composer("guzzle/guzzle"));
        assert!(renamed.unwrap_err().to_string().contains("names it guzzle/guzzle"));
        assert!(key_of(Section::Composer, "a-b.1", || bail!("it has no composer.json")).is_err());
        assert_eq!("wp-plugins".parse(), Ok(Section::WpPlugins));
        assert_eq!(Section::Apps.to_string(), "apps");
    }

    #[tokio::test]
    async fn a_collection_is_read_once_and_what_cannot_be_named_fails() {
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
        put("wp-plugins/demo.1.0.zip", sample_zip());
        put("apps/demo-1.0.tar.gz", sample_tar_gz());
        put(
            "composer/acme-demo-lib.2.0.1.tar.gz",
            tar_gz("demo-lib-2.0.1", &[("composer.json", composer_json), ("src/Demo.php", b"<?php\n")]),
        );
        // none of these can be named: no version, a damaged archive, a renamed package, no section
        put("wp-plugins/demo.zip", sample_zip());
        put("wp-plugins/broken.1.0.zip", b"not a zip".to_vec());
        put("composer/other-lib.1.0.tar.gz", tar_gz("x", &[("composer.json", composer_json)]));
        put("elsewhere/demo.1.0.zip", sample_zip());
        put("wp-plugins/demo.1.0.zip.manifest.json", b"{}".to_vec());

        let totals: Totals = run(&pool, Arc::clone(&store), &dir).await.unwrap();
        assert_eq!(totals, Totals { ingested: 3, kept: 0, failed: 4 });
        let keys: Vec<(String, String, String, String, String)> =
            sqlx::query_as(SEL_KEYS).fetch_all(&pool).await.unwrap();
        let key = |e: &str, k: &str, s: &str, v: &str, root: &str| {
            (e.to_string(), k.to_string(), s.to_string(), v.to_string(), root.to_string())
        };
        assert_eq!(
            keys,
            [
                key("wordpress", "plugin", "demo", "1.0", "demo"),
                key("composer", "package", "acme/demo-lib", "2.0.1", "demo-lib-2.0.1"),
                key("app", "package", "demo", "1.0", "demo"),
            ]
        );
        // a second run reads nothing again
        let again: Totals = run(&pool, store, &dir).await.unwrap();
        assert_eq!(again, Totals { ingested: 0, kept: 3, failed: 4 });
    }
}
