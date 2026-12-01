// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The cross-check: a release that was read, held against the checksums
its upstream publishes for it. The verdict is recorded on the release
and stops nothing: a release that differs is still what the archive
held, and the note says how far apart the two are. An archive fetched
from the upstream itself and one imported from a directory are checked
the same way, from the database.
*/

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Result;
use knownfiles_model::{Checked, Digests, Manifest, ReleaseKey};
use sqlx::PgPool;
use tokio::time;

use crate::upstream::Upstream;

/// How many paths of each kind a note names.
const NOTE_PATHS: usize = 5;

static SEL_RELEASE_FILES: &str = include_str!("../sql/check/release_files.sql");
static SEL_UNCHECKED: &str = include_str!("../sql/check/unchecked.sql");
static SEL_UNSETTLED: &str = include_str!("../sql/check/unsettled.sql");
static UPD_CHECKED: &str =
    "UPDATE release SET checked = $2, check_note = $3, checked_at = now() WHERE id = $1";

/// The outcome of one comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub checked: Checked,
    /// What differed, for a release that did.
    pub note: Option<String>,
}

/// The counts of a run over the unchecked releases, for its last line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub matched: usize,
    pub subset: usize,
    pub differed: usize,
    pub unpublished: usize,
    pub failed: usize,
}

/// One part of a note: `3 differ (a.php, b.php, c.php)`, or nothing for none.
fn part(what: &str, paths: &[&str]) -> Option<String> {
    if paths.is_empty() {
        return None;
    }
    let more: &str = if paths.len() > NOTE_PATHS { ", ..." } else { "" };
    let named: String = paths.iter().take(NOTE_PATHS).copied().collect::<Vec<&str>>().join(", ");
    Some(format!("{} {what} ({named}{more})", paths.len()))
}

/**
Compare a release's files (`ours`: path to MD5 and SHA-256) with what
is published. It matches only if both have the same paths and every
content is one of those listed for its path: a file the upstream does
not list is as much a difference as one whose content is another, and
so is one it lists without a digest to hold it against. A release that
only lacks listed files is a subset, not a difference.
*/
pub fn compare(ours: &BTreeMap<String, (String, String)>, published: &Manifest) -> Verdict {
    let (mut differ, mut missing): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
    for (path, listed) in &published.files {
        match ours.get(path) {
            None => missing.push(path),
            Some((md5, sha256)) => {
                // either kind may be all a list has (core: MD5 alone); what it has must agree
                let listed: &Digests = &listed.digests;
                let same: bool = (listed.md5.is_empty() || listed.md5.contains(md5))
                    && (listed.sha256.is_empty() || listed.sha256.contains(sha256))
                    && !(listed.md5.is_empty() && listed.sha256.is_empty());
                if !same {
                    differ.push(path);
                }
            }
        }
    }
    let extra: Vec<&str> =
        ours.keys().filter(|path| !published.files.contains_key(*path)).map(String::as_str).collect();
    let parts: Vec<String> =
        [part("differ", &differ), part("are missing", &missing), part("are not listed", &extra)]
            .into_iter()
            .flatten()
            .collect();
    let checked: Checked = match (differ.is_empty() && extra.is_empty(), missing.is_empty()) {
        (true, true) => return Verdict { checked: Checked::Matched, note: None },
        (true, false) => Checked::Subset,
        (false, _) => Checked::Differed,
    };
    Verdict { checked, note: Some(parts.join("; ")) }
}

/**
Hold the recorded release `release_id` of `key` against its upstream's
checksums and record the verdict. A kind nothing publishes checksums
for stays unchecked, without a request.
*/
pub async fn release(
    pool: &PgPool,
    upstream: &Upstream,
    release_id: i64,
    key: &ReleaseKey,
) -> Result<Verdict> {
    if upstream.checksums_url(key).is_none() {
        return Ok(Verdict { checked: Checked::Unchecked, note: None });
    }
    let verdict: Verdict = match upstream.checksums(key).await? {
        None => Verdict { checked: Checked::Unpublished, note: None },
        Some(published) => {
            let files: Vec<(String, String, String)> =
                sqlx::query_as(SEL_RELEASE_FILES).bind(release_id).fetch_all(pool).await?;
            let ours: BTreeMap<String, (String, String)> =
                files.into_iter().map(|(path, md5, sha256)| (path, (md5, sha256))).collect();
            compare(&ours, &published)
        }
    };
    sqlx::query(UPD_CHECKED)
        .bind(release_id)
        .bind(verdict.checked.to_string())
        .bind(verdict.note.as_deref())
        .execute(pool)
        .await?;
    Ok(verdict)
}

/**
The `check` command: every unchecked release whose upstream publishes
checksums, one at a time; with `again`, also those that did not match
when they were checked.
*/
pub async fn run(pool: &PgPool, upstream: &Upstream, pause: Duration, again: bool) -> Result<Totals> {
    let select: &str = if again { SEL_UNSETTLED } else { SEL_UNCHECKED };
    let unchecked: Vec<(i64, String, String, String, String, String)> =
        sqlx::query_as(select).fetch_all(pool).await?;
    let mut totals = Totals::default();
    for (release_id, ecosystem, kind, slug, version, variant) in unchecked {
        let key = ReleaseKey::new(ecosystem.parse()?, kind.parse()?, &slug, &version, &variant)?;
        if upstream.checksums_url(&key).is_none() {
            continue;
        }
        match release(pool, upstream, release_id, &key).await {
            Ok(Verdict { checked, note }) => {
                match checked {
                    Checked::Matched => totals.matched += 1,
                    Checked::Subset => totals.subset += 1,
                    Checked::Differed => totals.differed += 1,
                    Checked::Unpublished | Checked::Unchecked => totals.unpublished += 1,
                }
                match note {
                    Some(note) => println!("{key}: {checked}: {note}"),
                    None => println!("{key}: {checked}"),
                }
            }
            Err(e) => {
                totals.failed += 1;
                eprintln!("failed: {key}: {e:#}");
            }
        }
        time::sleep(pause).await;
    }
    Ok(totals)
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use knownfiles_model::{Entry, Source};

    use super::*;

    fn ours(files: &[(&str, &str, &str)]) -> BTreeMap<String, (String, String)> {
        files.iter().map(|(p, md5, sha256)| (p.to_string(), (md5.to_string(), sha256.to_string()))).collect()
    }

    fn published(files: &[(&str, &[&str], &[&str])]) -> Manifest {
        let listed = |digests: &[&str]| digests.iter().map(|d| d.to_string()).collect();
        let files = files.iter().map(|(path, md5, sha256)| {
            let digests = Digests { md5: listed(md5), sha256: listed(sha256), blake3: Vec::new() };
            (path.to_string(), Entry { size: None, digests })
        });
        Manifest { source: Source::WordpressOrg, files: files.collect() }
    }

    #[test]
    fn a_release_matches_only_with_the_same_paths_and_listed_contents() {
        let release = ours(&[("a.php", "m1", "s1"), ("b/c.php", "m2", "s2")]);
        let same = published(&[("a.php", &["m1"], &["s1"]), ("b/c.php", &["m0", "m2"], &["s0", "s2"])]);
        assert_eq!(compare(&release, &same), Verdict { checked: Checked::Matched, note: None });
        // MD5 alone is what core publishes
        let md5_only = published(&[("a.php", &["m1"], &[]), ("b/c.php", &["m2"], &[])]);
        assert_eq!(compare(&release, &md5_only).checked, Checked::Matched);

        let other = published(&[("a.php", &["m1"], &["sX"]), ("b/c.php", &["mX"], &[]), ("d.php", &["m3"], &[])]);
        let verdict = compare(&ours(&[("a.php", "m1", "s1"), ("b/c.php", "m2", "s2"), ("x.php", "m9", "s9")]), &other);
        assert_eq!(verdict.checked, Checked::Differed);
        assert_eq!(
            verdict.note.as_deref(),
            Some("2 differ (a.php, b/c.php); 1 are missing (d.php); 1 are not listed (x.php)")
        );
        // lacking listed files alone is no difference in what is there
        let more = published(&[("a.php", &["m1"], &[]), ("b/c.php", &["m2"], &[]), ("ci/x.json", &["m3"], &[])]);
        let verdict = compare(&release, &more);
        assert_eq!(verdict.checked, Checked::Subset);
        assert_eq!(verdict.note.as_deref(), Some("1 are missing (ci/x.json)"));
        // SHA-256 alone holds as MD5 alone does; a file listed with no digest holds nothing
        let sha_only = published(&[("a.php", &[], &["s1"]), ("b/c.php", &["m2"], &[])]);
        assert_eq!(compare(&release, &sha_only).checked, Checked::Matched);
        let bare = published(&[("a.php", &[], &[]), ("b/c.php", &["m2"], &[])]);
        assert_eq!(compare(&release, &bare).note.as_deref(), Some("1 differ (a.php)"));
        // a long list is cut
        let many: Vec<String> = (0..9).map(|n| format!("f{n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(part("differ", &many).unwrap(), "9 differ (f0, f1, f2, f3, f4, ...)");
        assert_eq!("differed".parse(), Ok(Checked::Differed));
    }
}
