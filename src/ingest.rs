// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
Ingest: one release archive read into the store and the database. The
archive is never unpacked to disk: each entry goes through the hashers
once, its content into the store unless the store has it, and then one
transaction records the release, its paths and its contents. The same
archive under the same key is recorded once; another archive under
that key becomes the release's next revision.
*/

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Seek};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use knownfiles_model::digest::from_hex;
use knownfiles_model::{Ecosystem, Kind, ReleaseKey, Source};
use sqlx::PgPool;
use tempfile::SpooledTempFile;
use tokio::task;

use crate::archive::{self, ArchiveFormat, EntryKind, Limits};
use crate::hash::{self, Sums, Wanted};
use crate::store::{Shelf, Store};

/// An entry up to this size is held in memory on its way to the store; a larger one in a file.
const SPOOL_LIMIT: usize = 16 * 1024 * 1024;
/// What separates the parts of an archive entry's path.
const PATH_SEP: char = '/';
/// The directory a WordPress core archive holds everything under.
const WORDPRESS_CORE_DIR: &str = "wordpress";

static SEL_RELEASE_SAME: &str = include_str!("../sql/ingest/release_same.sql");
static INS_COMPONENT: &str = include_str!("../sql/ingest/component_upsert.sql");
static INS_RELEASE: &str = include_str!("../sql/ingest/release_insert.sql");
static INS_BLOBS: &str = include_str!("../sql/ingest/blobs_upsert.sql");
static INS_PATHS: &str = include_str!("../sql/ingest/paths_insert.sql");
static INS_FILES: &str = include_str!("../sql/ingest/files_insert.sql");

/// An archive as it was read: its own digests and those of its files, the contents in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    /// The archive's file name.
    pub name: String,
    pub format: ArchiveFormat,
    pub whole: Sums,
    /// The regular files by path, as the archive has them (its leading directory included).
    pub files: BTreeMap<String, Sums>,
    /// The entries that are not a release's files, each with why: links, names not usable.
    pub skipped: Vec<String>,
}

/// A recorded release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    pub release_id: i64,
    pub revision: i32,
    pub files: i32,
}

/// What became of an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ingested(Recorded),
    /// This archive is the release's already.
    Kept(Recorded),
}

impl Contents {
    /// The one directory every file is under, if there is one: `akismet` of `akismet/akismet.php`.
    pub fn top(&self) -> Option<&str> {
        let mut tops = self.files.keys().map(|path| path.split_once(PATH_SEP).map(|(top, _)| top));
        let first: &str = tops.next()??;
        tops.all(|top| top == Some(first)).then_some(first)
    }
}

/// An entry's path as a release's file path, or why it cannot be one.
fn clean_path(raw: &[u8]) -> Result<String, &'static str> {
    let Ok(text) = str::from_utf8(raw) else {
        return Err("its name is not UTF-8");
    };
    if text.chars().any(char::is_control) {
        return Err("its name has a control character");
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in text.split(PATH_SEP) {
        match part {
            "" | "." => {}
            ".." => return Err("its name leads out of the archive"),
            part => parts.push(part),
        }
    }
    if parts.is_empty() {
        return Err("it has no name");
    }
    Ok(parts.join("/"))
}

/// The digests of the archive file itself, in every algorithm an upstream publishes.
pub fn whole_sums(path: &Path) -> Result<Sums> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(hash::sums(&mut BufReader::new(file), Wanted::Archive)?)
}

/**
Read the archive at `path`, whose digests `whole` are, into `store`:
the archive itself and every content the store lacks. Nothing is
recorded yet. A path the archive has twice counts as its last entry,
as unpacking it would leave it. An archive past one of `limits` is not
read to its end; the contents put in the store until then stay there,
named by nothing.
*/
pub fn read(
    path: &Path,
    format: ArchiveFormat,
    whole: Sums,
    store: &dyn Store,
    limits: &Limits,
) -> Result<Contents> {
    let name: String = match path.file_name().and_then(|n| n.to_str()) {
        Some(name) => name.to_string(),
        None => bail!("the archive's name is not UTF-8"),
    };
    let mut files: BTreeMap<String, Sums> = BTreeMap::new();
    let mut skipped: Vec<String> = Vec::new();
    archive::walk(path, format, limits, &mut |entry, reader| {
        let shown = || String::from_utf8_lossy(&entry.path).into_owned();
        let what: &str = match &entry.kind {
            EntryKind::Dir => return Ok(()),
            EntryKind::File => "",
            EntryKind::Symlink { .. } => "a symbolic link",
            EntryKind::Hardlink { .. } => "a hard link",
            EntryKind::Other(_) => "not a regular file",
        };
        if !what.is_empty() {
            skipped.push(format!("{}: {what}", shown()));
            return Ok(());
        }
        let clean: String = match clean_path(&entry.path) {
            Ok(clean) => clean,
            Err(why) => {
                skipped.push(format!("{}: {why}", shown()));
                return Ok(());
            }
        };
        let mut spool = SpooledTempFile::new(SPOOL_LIMIT);
        let sums: Sums = hash::tee(reader, Wanted::File, &mut spool)
            .with_context(|| format!("reading {clean}"))?;
        if !store.has(Shelf::Blob, &sums.blake3)? {
            spool.rewind()?;
            store.put(Shelf::Blob, &sums.blake3, &mut spool)?;
        }
        files.insert(clean, sums);
        Ok(())
    })?;
    if files.is_empty() {
        bail!("the archive has no files");
    }
    let shelf = Shelf::Archive(format);
    if !store.has(shelf, &whole.blake3)? {
        store.put(shelf, &whole.blake3, &mut File::open(path)?)?;
    }
    Ok(Contents { name, format, whole, files, skipped })
}

/**
The leading directory a release's paths are stored without. A
WordPress archive's must be the component's own (`akismet/`, core's
`wordpress/`), which also catches an archive filed under a wrong name;
one without a leading directory is taken as it is. Elsewhere a single
leading directory is the archive's wrapping, whatever its name.
*/
fn root_of<'a>(key: &ReleaseKey, contents: &'a Contents) -> Result<&'a str> {
    let Some(top) = contents.top() else {
        return Ok("");
    };
    if key.ecosystem() != Ecosystem::Wordpress {
        return Ok(top);
    }
    let expected: &str = match key.kind() {
        Kind::Core => WORDPRESS_CORE_DIR,
        _ => key.slug(),
    };
    if !top.eq_ignore_ascii_case(expected) {
        bail!("the archive's directory is {top:?}, not {expected:?}: not an archive of {key}");
    }
    Ok(top)
}

/// A hex digest of ours as the bytes the database keeps.
fn raw(hex: &str) -> Result<Vec<u8>> {
    from_hex(hex).ok_or_else(|| anyhow!("{hex:?}: not a hex digest"))
}

/// Record `contents` as a release of `key`, in one transaction; the store has the contents already.
pub async fn record(
    pool: &PgPool,
    key: &ReleaseKey,
    source: Source,
    contents: &Contents,
) -> Result<Outcome> {
    let root: &str = root_of(key, contents)?;
    let archive_blake3: Vec<u8> = raw(&contents.whole.blake3)?;
    let ecosystem: String = key.ecosystem().to_string();
    let kind: String = key.kind().to_string();

    let mut tx = pool.begin().await?;
    // the component first: its row is the lock two ingests of one component queue on
    let component: i64 = sqlx::query_scalar(INS_COMPONENT)
        .bind(&ecosystem)
        .bind(&kind)
        .bind(key.slug())
        .fetch_one(&mut *tx)
        .await?;
    let same: Option<(i64, i32, i32)> = sqlx::query_as(SEL_RELEASE_SAME)
        .bind(&ecosystem)
        .bind(&kind)
        .bind(key.slug())
        .bind(key.version())
        .bind(key.variant())
        .bind(&archive_blake3)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some((release_id, revision, files)) = same {
        return Ok(Outcome::Kept(Recorded { release_id, revision, files }));
    }

    /*
    The paths without the root, in step with their contents, and the
    contents once each. Both come out sorted (the map's order, which
    taking a common root off does not change): two ingests then lock
    the rows they share in one order.
    */
    let mut paths: Vec<&str> = Vec::with_capacity(contents.files.len());
    let mut path_blobs: Vec<Vec<u8>> = Vec::with_capacity(contents.files.len());
    let mut blobs: BTreeMap<Vec<u8>, &Sums> = BTreeMap::new();
    for (path, sums) in &contents.files {
        let path: &str = match root {
            "" => path,
            root => &path[root.len() + PATH_SEP.len_utf8()..],
        };
        let blake3: Vec<u8> = raw(&sums.blake3)?;
        paths.push(path);
        path_blobs.push(blake3.clone());
        blobs.insert(blake3, sums);
    }
    let file_count = i32::try_from(paths.len()).context("more files than a release can have")?;
    let (mut sha256s, mut md5s, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
    for sums in blobs.values() {
        sha256s.push(raw(&sums.sha256)?);
        md5s.push(raw(&sums.md5)?);
        sizes.push(i64::try_from(sums.size)?);
    }
    let blake3s: Vec<Vec<u8>> = blobs.into_keys().collect();
    let sha1: &str = contents.whole.sha1.as_deref().context("the archive's SHA-1 was not computed")?;

    let (release_id, revision): (i64, i32) = sqlx::query_as(INS_RELEASE)
        .bind(component)
        .bind(key.version())
        .bind(key.variant())
        .bind(source.to_string())
        .bind(&contents.name)
        .bind(contents.format.to_string())
        .bind(i64::try_from(contents.whole.size)?)
        .bind(&archive_blake3)
        .bind(raw(&contents.whole.sha256)?)
        .bind(raw(sha1)?)
        .bind(raw(&contents.whole.md5)?)
        .bind(root)
        .bind(file_count)
        .bind(i32::try_from(contents.skipped.len())?)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query(INS_BLOBS)
        .bind(&blake3s)
        .bind(&sha256s)
        .bind(&md5s)
        .bind(&sizes)
        .execute(&mut *tx)
        .await?;
    sqlx::query(INS_PATHS).bind(&paths).execute(&mut *tx).await?;
    let linked: u64 = sqlx::query(INS_FILES)
        .bind(release_id)
        .bind(&paths)
        .bind(&path_blobs)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if linked != paths.len() as u64 {
        bail!("{linked} of {} files could be recorded", paths.len());
    }
    tx.commit().await?;
    Ok(Outcome::Ingested(Recorded { release_id, revision, files: file_count }))
}

/// Read the archive at `path` and record it as the release `key`. The reading runs off the async threads.
pub async fn ingest_file(
    pool: &PgPool,
    store: Arc<dyn Store>,
    key: &ReleaseKey,
    source: Source,
    path: &Path,
    limits: Limits,
) -> Result<(Outcome, Contents)> {
    let Some(format) = ArchiveFormat::of_path(path) else {
        bail!("{}: not an archive format that is read", path.display());
    };
    let owned = path.to_path_buf();
    let contents: Contents = task::spawn_blocking(move || {
        let whole: Sums = whole_sums(&owned)?;
        read(&owned, format, whole, store.as_ref(), &limits)
    })
    .await??;
    let outcome: Outcome = record(pool, key, source, &contents).await?;
    Ok((outcome, contents))
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use miniutils::ScratchDir;

    use super::*;
    use crate::archive::tests::{sample_tar_gz, sample_zip};
    use crate::db;
    use crate::store::DirStore;

    static SEL_RELEASES: &str = "SELECT r.revision, r.source, r.archive_name, r.archive_format, \
        r.archive_root, r.file_count, r.skipped_count \
        FROM release r ORDER BY r.id";
    static SEL_FILES: &str = "SELECT p.path, encode(b.blake3, 'hex'), b.size, b.stored \
        FROM release_file f JOIN path p ON p.id = f.path_id JOIN blob b ON b.id = f.blob_id \
        WHERE f.release_id = $1 ORDER BY p.path";
    static SEL_COUNTS: &str = "SELECT (SELECT count(*) FROM component), \
        (SELECT count(*) FROM release), (SELECT count(*) FROM path), (SELECT count(*) FROM blob)";

    fn contents_of(paths: &[&str]) -> Contents {
        let sums = Sums {
            size: 0,
            md5: String::new(),
            sha256: String::new(),
            blake3: String::new(),
            sha1: None,
            sha512: None,
        };
        Contents {
            name: "x.zip".to_string(),
            format: ArchiveFormat::Zip,
            whole: sums.clone(),
            files: paths.iter().map(|p| (p.to_string(), sums.clone())).collect(),
            skipped: Vec::new(),
        }
    }

    #[test]
    fn an_entry_path_is_cleaned_or_refused() {
        for (raw, clean) in [
            (&b"akismet/akismet.php"[..], Ok("akismet/akismet.php")),
            (b"./akismet//views/./a.php", Ok("akismet/views/a.php")),
            (b"/etc/passwd", Ok("etc/passwd")),
            (b"a/../../b", Err("its name leads out of the archive")),
            (b"a/b\tc", Err("its name has a control character")),
            (b"a/\xff", Err("its name is not UTF-8")),
            (b"./", Err("it has no name")),
        ] {
            assert_eq!(clean_path(raw), clean.map(str::to_string), "{raw:?}");
        }
    }

    #[test]
    fn the_leading_directory_is_one_all_files_share() {
        assert_eq!(contents_of(&["a/x", "a/y/z"]).top(), Some("a"));
        assert_eq!(contents_of(&["a/x", "b/y"]).top(), None);
        assert_eq!(contents_of(&["a/x", "readme.txt"]).top(), None);
        assert_eq!(contents_of(&["readme.txt"]).top(), None);
        assert_eq!(contents_of(&[]).top(), None);

        // WordPress: the component's own directory or none; elsewhere whatever wraps the files
        let plugin = |slug: &str| ReleaseKey::new(Ecosystem::Wordpress, Kind::Plugin, slug, "1", "").unwrap();
        let core = ReleaseKey::core(Ecosystem::Wordpress, "6.4.3", "fi").unwrap();
        let app = ReleaseKey::new(Ecosystem::App, Kind::Package, "smf", "2.1.4", "").unwrap();
        let wrapped: Contents = contents_of(&["Akismet/a.php", "Akismet/b/c.php"]);
        assert_eq!(root_of(&plugin("akismet"), &wrapped).unwrap(), "Akismet");
        assert!(root_of(&plugin("akismet-1"), &wrapped).is_err());
        assert!(root_of(&core, &wrapped).is_err());
        assert_eq!(root_of(&core, &contents_of(&["wordpress/index.php"])).unwrap(), "wordpress");
        assert_eq!(root_of(&plugin("akismet"), &contents_of(&["a.php", "b/c.php"])).unwrap(), "");
        assert_eq!(root_of(&app, &wrapped).unwrap(), "Akismet");
    }

    #[tokio::test]
    async fn a_release_is_recorded_once_and_another_archive_is_its_next_revision() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let scratch = ScratchDir::new("knownfiles-ingest");
        let store: Arc<dyn Store> = Arc::new(DirStore::open(&scratch.join("store")).unwrap());
        let zip: PathBuf = scratch.join("demo.1.0.zip");
        let tar: PathBuf = scratch.join("demo-1.0.tar.gz");
        fs::write(&zip, sample_zip()).unwrap();
        fs::write(&tar, sample_tar_gz()).unwrap();
        let key = ReleaseKey::new(Ecosystem::Wordpress, Kind::Plugin, "demo", "1.0", "").unwrap();
        let ingest = |key: ReleaseKey, path: PathBuf| {
            let (pool, store) = (pool.clone(), Arc::clone(&store));
            async move { ingest_file(&pool, store, &key, Source::Import, &path, Limits::NONE).await }
        };

        let (outcome, contents) = ingest(key.clone(), zip.clone()).await.unwrap();
        let Outcome::Ingested(first) = outcome else { panic!("{outcome:?}") };
        assert_eq!((first.revision, first.files), (1, 2));
        assert_eq!(contents.skipped, ["demo/link: a symbolic link"]);
        // the files without the archive's directory, their contents and the archive in the store
        let php: String = blake3::hash(b"<?php // demo\n").to_hex().to_string();
        let empty: String = blake3::hash(b"").to_hex().to_string();
        let files: Vec<(String, String, i64, bool)> =
            sqlx::query_as(SEL_FILES).bind(first.release_id).fetch_all(&pool).await.unwrap();
        assert_eq!(
            files,
            [("demo.php".to_string(), php.clone(), 14, true), ("empty.txt".to_string(), empty, 0, true)]
        );
        let mut content = String::new();
        store.get(Shelf::Blob, &php).unwrap().read_to_string(&mut content).unwrap();
        assert_eq!(content, "<?php // demo\n");
        assert!(store.has(Shelf::Archive(ArchiveFormat::Zip), &contents.whole.blake3).unwrap());

        // the same archive again changes nothing
        let (again, _) = ingest(key.clone(), zip.clone()).await.unwrap();
        assert_eq!(again, Outcome::Kept(first));
        // under a name its directory does not bear it is refused, and leaves nothing
        let other = ReleaseKey::new(Ecosystem::Wordpress, Kind::Plugin, "other", "1.0", "").unwrap();
        let refused = ingest(other, zip.clone()).await.unwrap_err();
        assert!(format!("{refused:#}").contains("not an archive of wordpress/plugin/other/1.0"));
        // another archive of the release is its second revision, and shares paths and contents
        let (outcome, _) = ingest(key.clone(), tar.clone()).await.unwrap();
        let Outcome::Ingested(second) = outcome else { panic!("{outcome:?}") };
        assert_eq!((second.revision, second.files), (2, 2));
        // elsewhere than WordPress the directory is the archive's wrapping
        let app = ReleaseKey::new(Ecosystem::App, Kind::Package, "sample", "1.0", "").unwrap();
        ingest(app, tar.clone()).await.unwrap();

        let counts: (i64, i64, i64, i64) = sqlx::query_as(SEL_COUNTS).fetch_one(&pool).await.unwrap();
        assert_eq!(counts, (2, 3, 2, 2));
        let releases: Vec<(i32, String, String, String, String, i32, i32)> =
            sqlx::query_as(SEL_RELEASES).fetch_all(&pool).await.unwrap();
        let row = |revision: i32, name: &str, format: &str, skipped: i32| {
            (revision, "import".to_string(), name.to_string(), format.to_string(), "demo".to_string(), 2, skipped)
        };
        assert_eq!(
            releases,
            [
                row(1, "demo.1.0.zip", "zip", 1),
                row(2, "demo-1.0.tar.gz", "targz", 2),
                row(1, "demo-1.0.tar.gz", "targz", 2),
            ]
        );
    }
}
