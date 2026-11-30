// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
Fetching: a release brought from its upstream into the store and the
database, and held against the checksums published for it. One release
at a time and a pause after each, so an upstream sees a slow and
steady client. The worker takes the queue's due jobs through this; the
`ingest` command without a file goes the same way for one release.
*/

use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use knownfiles_model::{Ecosystem, ReleaseKey, Source};
use sqlx::PgPool;
use tokio::time;

use crate::archive::{self, Limits};
use crate::check::{self, Verdict};
use crate::ingest::{self, Outcome};
use crate::queue::{self, Job, State};
use crate::store::Store;
use crate::upstream::Upstream;

/// How many jobs a worker takes at a time. One: a job taken is a job being fetched.
const TAKE: i64 = 1;

/// A release as it was fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub outcome: Outcome,
    pub verdict: Verdict,
    /// The archive's entries that are no files of the release.
    pub skipped: Vec<String>,
}

/// The counts of a worker's run, for its last line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub done: usize,
    pub unpublished: usize,
    pub failed: usize,
}

/// Where a release fetched from an upstream is said to come from.
fn source_of(key: &ReleaseKey) -> Source {
    match key.ecosystem() {
        Ecosystem::Wordpress => Source::WordpressOrg,
        _ => Source::Unknown,
    }
}

/**
Fetch the release `key`, read it and check it. [None] if its upstream
has no such release; an error if no upstream is known for it, the
archive is past one of `limits`, or anything else on the way fails.
The archive is kept in the store, not where it was fetched to.
*/
pub async fn release(
    pool: &PgPool,
    store: Arc<dyn Store>,
    upstream: &Upstream,
    limits: Limits,
    key: &ReleaseKey,
) -> Result<Option<Fetched>> {
    let Some(url) = upstream.archive_url(key) else {
        bail!("no upstream is known for {key}");
    };
    let name: &str = url.rsplit('/').next().unwrap_or_default();
    let dir = tempfile::tempdir().context("a directory to fetch into")?;
    let path: PathBuf = dir.path().join(name);
    let mut file = BufWriter::new(File::create(&path)?);
    if !upstream.archive(&url, &mut file).await? {
        return Ok(None);
    }
    drop(file);
    let (outcome, contents) = ingest::ingest_file(pool, store, key, source_of(key), &path, limits).await?;
    let (Outcome::Ingested(recorded) | Outcome::Kept(recorded)) = outcome;
    let verdict: Verdict = check::release(pool, upstream, recorded.release_id, key).await?;
    Ok(Some(Fetched { outcome, verdict, skipped: contents.skipped }))
}

/// One job: fetched, and the queue told what became of it.
async fn job(
    pool: &PgPool,
    store: Arc<dyn Store>,
    upstream: &Upstream,
    limits: Limits,
    job: &Job,
) -> Result<State> {
    match release(pool, store, upstream, limits, &job.key).await {
        Ok(Some(fetched)) => {
            let Verdict { checked, note } = &fetched.verdict;
            let note: String = note.as_deref().map(|note| format!(": {note}")).unwrap_or_default();
            println!("{}: fetched, {checked}{note}", job.key);
            queue::finish(pool, job, State::Done).await?;
            Ok(State::Done)
        }
        Ok(None) => {
            println!("{}: the upstream has no such release", job.key);
            queue::finish(pool, job, State::Unpublished).await?;
            Ok(State::Unpublished)
        }
        // the same archive would be past the same limit the next time
        Err(e) if archive::exceeded(&e).is_some() => {
            queue::give_up(pool, job, &format!("{e:#}")).await?;
            eprintln!("failed: {} (given up on): {e:#}", job.key);
            Ok(State::Failed)
        }
        Err(e) => {
            let state: State = queue::fail(pool, job, &format!("{e:#}")).await?;
            eprintln!("failed: {} (attempt {}, now {state}): {e:#}", job.key, job.attempts);
            Ok(state)
        }
    }
}

/// The next job that is due, fetched: what became of it, or [None] when none is due.
pub async fn next(
    pool: &PgPool,
    store: Arc<dyn Store>,
    upstream: &Upstream,
    limits: Limits,
) -> Result<Option<State>> {
    let Some(taken) = queue::take(pool, TAKE).await?.into_iter().next() else {
        return Ok(None);
    };
    job(pool, store, upstream, limits, &taken).await.map(Some)
}

/// The worker: the queue's due jobs one after another, with `pause` between, until none is due.
pub async fn work(
    pool: &PgPool,
    store: Arc<dyn Store>,
    upstream: &Upstream,
    limits: Limits,
    pause: Duration,
) -> Result<Totals> {
    let mut totals = Totals::default();
    while let Some(state) = next(pool, Arc::clone(&store), upstream, limits).await? {
        match state {
            State::Done => totals.done += 1,
            State::Unpublished => totals.unpublished += 1,
            _ => totals.failed += 1,
        }
        time::sleep(pause).await;
    }
    Ok(totals)
}

/* ===== tests ===== */

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Cursor;

    use knownfiles_model::{Checked, Kind};
    use miniutils::ScratchDir;

    use super::*;
    use crate::archive::tests::sample_zip;
    use crate::db;
    use crate::hash::{self, Sums, Wanted};
    use crate::store::DirStore;
    use crate::upstream::tests::Stub;

    static SEL_RELEASES: &str = "SELECT r.version, r.source, r.archive_name, r.checked, r.check_note \
        FROM release r ORDER BY r.version";

    /// A plugin's checksum list of `files`: path and content.
    pub(crate) fn checksums(files: &[(&str, &[u8])]) -> Vec<u8> {
        let entries: Vec<String> = files
            .iter()
            .map(|(path, content)| {
                let sums: Sums = hash::sums(&mut Cursor::new(content), Wanted::File).unwrap();
                format!(r#""{path}": {{"md5": "{}", "sha256": "{}"}}"#, sums.md5, sums.sha256)
            })
            .collect();
        format!(r#"{{"files": {{{}}}}}"#, entries.join(", ")).into_bytes()
    }

    #[tokio::test]
    async fn the_worker_fetches_checks_and_remembers_what_is_not_there() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let scratch = ScratchDir::new("knownfiles-fetch");
        let store: Arc<dyn Store> = Arc::new(DirStore::open(&scratch.join("store")).unwrap());
        let php: &[u8] = b"<?php // demo\n";
        let stub = Stub::serve(vec![
            ("/plugin/demo.1.0.zip", Some(sample_zip())),
            ("/plugin-checksums/demo/1.0.json", Some(checksums(&[("demo.php", php), ("empty.txt", b"")]))),
            // 1.1: published with another content and a file more; 1.2: no checksums
            ("/plugin/demo.1.1.zip", Some(sample_zip())),
            ("/plugin-checksums/demo/1.1.json", Some(checksums(&[("demo.php", b"<?php\n"), ("new.php", b"")]))),
            ("/plugin/demo.1.2.zip", Some(sample_zip())),
            ("/plugin/demo.1.3.zip", None),
            ("/plugin/demo.1.4.zip", Some(sample_zip())),
            ("/theme/demo.1.0.zip", Some(sample_zip())),
        ])
        .await;
        let upstream: Upstream = stub.upstream();
        let key = |kind: Kind, slug: &str, version: &str| {
            ReleaseKey::new(Ecosystem::Wordpress, kind, slug, version, "").unwrap()
        };
        for version in ["1.0", "1.1", "1.2", "1.3", "9.9"] {
            queue::ask(&pool, &key(Kind::Plugin, "demo", version)).await.unwrap();
        }
        let run = |limits: Limits| {
            let (pool, store, upstream) = (pool.clone(), Arc::clone(&store), upstream.clone());
            async move { work(&pool, store, &upstream, limits, Duration::ZERO).await.unwrap() }
        };
        let totals: Totals = run(Limits::NONE).await;
        assert_eq!(totals, Totals { done: 3, unpublished: 1, failed: 1 });

        let releases: Vec<(String, String, String, String, Option<String>)> =
            sqlx::query_as(SEL_RELEASES).fetch_all(&pool).await.unwrap();
        let row = |version: &str, checked: Checked, note: Option<&str>| {
            (
                version.to_string(),
                "wordpress.org".to_string(),
                format!("demo.{version}.zip"),
                checked.to_string(),
                note.map(str::to_string),
            )
        };
        let note = "1 differ (demo.php); 1 are missing (new.php); 1 are not listed (empty.txt)";
        assert_eq!(
            releases,
            [
                row("1.0", Checked::Matched, None),
                row("1.1", Checked::Differed, Some(note)),
                row("1.2", Checked::Unpublished, None),
            ]
        );
        // what is not there is remembered, what failed is due again later, and nothing more is due now
        let listed = queue::list(&pool).await.unwrap();
        let shown: Vec<(&str, State, i32)> =
            listed.iter().map(|l| (l.key.version(), l.state, l.attempts)).collect();
        assert_eq!(shown, [("1.3", State::Pending, 1), ("9.9", State::Unpublished, 1)]);
        assert!(listed[0].last_error.as_deref().unwrap().contains("500"));
        assert_eq!(run(Limits::NONE).await, Totals::default());

        /*
        An archive past a limit is given up on at its first attempt, and
        records nothing. Told to be tried again, with the limit raised, it
        is fetched.
        */
        queue::ask(&pool, &key(Kind::Plugin, "demo", "1.4")).await.unwrap();
        let tight = Limits { entry: 13, ..Limits::NONE };
        assert_eq!(run(tight).await, Totals { done: 0, unpublished: 0, failed: 1 });
        let listed = queue::list(&pool).await.unwrap();
        let given_up = listed.iter().find(|l| l.key.version() == "1.4").unwrap();
        assert_eq!((given_up.state, given_up.attempts), (State::Failed, 1));
        let why: &str = given_up.last_error.as_deref().unwrap();
        assert!(why.contains("demo/demo.php") && why.contains("more than 13 bytes"), "{why}");
        assert_eq!(run(Limits::NONE).await, Totals::default());
        assert!(queue::retry(&pool, &key(Kind::Plugin, "demo", "1.4")).await.unwrap());
        assert_eq!(run(Limits::NONE).await, Totals { done: 1, unpublished: 0, failed: 0 });

        // one release without the queue: a theme has an archive and no checksums to hold it against
        let one = |key: ReleaseKey| {
            let (pool, store, upstream) = (pool.clone(), Arc::clone(&store), upstream.clone());
            async move { release(&pool, store, &upstream, Limits::NONE, &key).await }
        };
        let theme = one(key(Kind::Theme, "demo", "1.0")).await;
        let theme: Fetched = theme.unwrap().unwrap();
        assert!(matches!(theme.outcome, Outcome::Ingested(_)));
        assert_eq!(theme.verdict.checked, Checked::Unchecked);
        assert_eq!(theme.skipped, ["demo/link: a symbolic link"]);
        let ghost = one(key(Kind::Theme, "ghost", "1.0")).await;
        assert_eq!(ghost.unwrap(), None);
        let package = ReleaseKey::new(Ecosystem::Composer, Kind::Package, "acme/demo", "1.0", "").unwrap();
        assert!(one(package).await.is_err());
    }
}
