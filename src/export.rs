// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The `digests` command: the BLAKE3 of every content the releases hold,
as a digest list (the model crate has its format). This is what an
allowlist of known files is built from, by the tool that owns the
allowlist's own format: a content is on the list because a release
ships it, whatever path it has there.

A release whose files differed from the checksums its upstream
publishes is left out unless asked for: what it holds beyond the
published is exactly what nothing vouches for. A content it shares with
a release that did not differ is on the list through that one.
*/

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process;

use anyhow::{Context, Result, bail};
use futures_util::TryStreamExt;
use knownfiles_model::{Algo, Ecosystem, Kind, list};
use sqlx::PgPool;

static SEL_DIGESTS: &str = include_str!("../sql/export/digests.sql");
static SEL_RELEASES: &str = include_str!("../sql/export/releases.sql");

/// Which releases an export takes its contents from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// Only these ecosystems; all of them when empty.
    pub ecosystems: Vec<Ecosystem>,
    /// Only these kinds; all of them when empty.
    pub kinds: Vec<Kind>,
    /// Also the releases that differed from their upstream's checksums.
    pub differed: bool,
}

/// The counts of an export, for its last line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exported {
    pub digests: usize,
    /// The releases the digests are of.
    pub releases: i64,
    /// The releases left out for having differed.
    pub left_out: i64,
}

impl Selection {
    fn ecosystems(&self) -> Vec<String> {
        self.ecosystems.iter().map(ToString::to_string).collect()
    }

    fn kinds(&self) -> Vec<String> {
        self.kinds.iter().map(ToString::to_string).collect()
    }
}

/// Write the digest list of `selection` to `out`, as the database gives the digests.
pub async fn digests(pool: &PgPool, selection: &Selection, out: &mut dyn Write) -> Result<Exported> {
    let (releases, left_out): (i64, i64) = sqlx::query_as(SEL_RELEASES)
        .bind(selection.differed)
        .bind(selection.ecosystems())
        .bind(selection.kinds())
        .fetch_one(pool)
        .await?;
    let mut rows = sqlx::query_scalar::<_, String>(SEL_DIGESTS)
        .bind(selection.differed)
        .bind(selection.ecosystems())
        .bind(selection.kinds())
        .fetch(pool);
    out.write_all(list::head(Algo::Blake3).as_bytes())?;
    let mut count: usize = 0;
    while let Some(hex) = rows.try_next().await? {
        out.write_all(list::line(&hex).as_bytes())?;
        count += 1;
    }
    out.write_all(list::tail(count).as_bytes())?;
    out.flush()?;
    Ok(Exported { digests: count, releases, left_out })
}

/// As [digests], into the file at `path`: whole or not at all, written beside it and renamed.
pub async fn digests_to(pool: &PgPool, selection: &Selection, path: &Path) -> Result<Exported> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        bail!("{}: not a file's name", path.display());
    };
    let staged: PathBuf = path.with_file_name(format!(".{name}.{}.tmp", process::id()));
    let written: Result<Exported> = async {
        let mut out = BufWriter::new(File::create(&staged)?);
        let exported: Exported = digests(pool, selection, &mut out).await?;
        out.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        fs::rename(&staged, path)?;
        Ok(exported)
    }
    .await;
    if written.is_err() {
        let _ = fs::remove_file(&staged);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use knownfiles_model::{ReleaseKey, Source};

    use super::*;
    use crate::archive::Limits;
    use crate::archive::tests::{Scratch, sample_tar_gz, sample_zip, tar_gz};
    use crate::db;
    use crate::ingest;
    use crate::store::{DirStore, Store};

    static UPD_DIFFERED: &str = "UPDATE release SET checked = 'differed' WHERE id = $1";

    #[tokio::test]
    async fn the_list_is_every_content_once_of_the_releases_chosen() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let scratch = Scratch::new("export");
        let store: Arc<dyn Store> = Arc::new(DirStore::open(&scratch.0.join("store")).unwrap());
        let put = |name: &str, data: Vec<u8>| {
            let path: PathBuf = scratch.0.join(name);
            fs::write(&path, data).unwrap();
            path
        };
        let ingest = |key: ReleaseKey, path: PathBuf| {
            let (pool, store) = (pool.clone(), Arc::clone(&store));
            async move {
                let read = ingest::ingest_file(&pool, store, &key, Source::Import, &path, Limits::NONE).await;
                let (ingest::Outcome::Ingested(recorded) | ingest::Outcome::Kept(recorded)) = read.unwrap().0;
                recorded.release_id
            }
        };
        // two releases with the same two contents, and one with a content of its own
        let zip: PathBuf = put("demo.1.0.zip", sample_zip());
        let tar: PathBuf = put("demo-1.0.tar.gz", sample_tar_gz());
        let other: PathBuf = put("other.2.0.tar.gz", tar_gz("other", &[("other.php", b"<?php // other\n")]));
        let plugin = |slug: &str, version: &str| {
            ReleaseKey::new(Ecosystem::Wordpress, Kind::Plugin, slug, version, "").unwrap()
        };
        ingest(plugin("demo", "1.0"), zip).await;
        ingest(ReleaseKey::new(Ecosystem::App, Kind::Package, "demo", "1.0", "").unwrap(), tar).await;
        let differing: i64 = ingest(plugin("other", "2.0"), other).await;

        let digest = |content: &[u8]| blake3::hash(content).to_hex().to_string();
        let (php, empty, lone) = (digest(b"<?php // demo\n"), digest(b""), digest(b"<?php // other\n"));
        let sorted = |mut digests: Vec<&String>| -> Vec<String> {
            digests.sort();
            digests.into_iter().cloned().collect()
        };
        let export = |selection: Selection| {
            let pool = pool.clone();
            async move {
                let mut out: Vec<u8> = Vec::new();
                let exported: Exported = digests(&pool, &selection, &mut out).await.unwrap();
                let text: String = String::from_utf8(out).unwrap();
                let (algo, listed) = list::parse(&text).unwrap();
                assert_eq!(algo, Algo::Blake3);
                (exported, listed.into_iter().map(str::to_string).collect::<Vec<String>>())
            }
        };

        let (exported, listed) = export(Selection::default()).await;
        assert_eq!(exported, Exported { digests: 3, releases: 3, left_out: 0 });
        assert_eq!(listed, sorted(vec![&php, &empty, &lone]));
        let apps = Selection { ecosystems: vec![Ecosystem::App], ..Selection::default() };
        let (exported, listed) = export(apps).await;
        assert_eq!((exported.releases, listed), (1, sorted(vec![&php, &empty])));
        let themes = Selection { kinds: vec![Kind::Theme], ..Selection::default() };
        assert_eq!(export(themes).await, (Exported { digests: 0, releases: 0, left_out: 0 }, Vec::new()));

        // a release that differed is left out, and with it what only it holds
        sqlx::query(UPD_DIFFERED).bind(differing).execute(&pool).await.unwrap();
        let (exported, listed) = export(Selection::default()).await;
        assert_eq!(exported, Exported { digests: 2, releases: 2, left_out: 1 });
        assert_eq!(listed, sorted(vec![&php, &empty]));
        let all = Selection { differed: true, ..Selection::default() };
        let (exported, listed) = export(all.clone()).await;
        assert_eq!((exported, listed.len()), (Exported { digests: 3, releases: 3, left_out: 0 }, 3));

        // into a file: whole, under its name, and nothing left beside it
        let out: PathBuf = scratch.0.join("out/vendor.digests");
        assert!(digests_to(&pool, &all, &out).await.is_err(), "no such directory");
        fs::create_dir(scratch.0.join("out")).unwrap();
        fs::write(&out, "an older list\n").unwrap();
        assert_eq!(digests_to(&pool, &all, &out).await.unwrap().digests, 3);
        assert_eq!(list::parse(&fs::read_to_string(&out).unwrap()).unwrap().1, listed);
        assert_eq!(fs::read_dir(scratch.0.join("out")).unwrap().count(), 1);
    }
}
