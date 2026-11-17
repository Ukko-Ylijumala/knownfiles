// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
What the API answers from the database: the release a key names, with
its manifest, and the contents a digest names, with where they occur.
A release that is not known is asked of its upstream through the
queue, so the answer for it is what the queue knows: pending, not
published, or given up on.
*/

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow};
use knownfiles_model::digest::from_hex;
use knownfiles_model::{
    Algo, Answer, Checked, Content, Digests, Ecosystem, Entry, Lookup, Manifest, Occurrence, ReleaseKey,
    Served, Source,
};
use sqlx::PgPool;

use crate::queue::{self, State};
use crate::upstream::Upstream;

static SEL_PICK: &str = include_str!("../sql/api/release_pick.sql");
static SEL_MANIFEST: &str = include_str!("../sql/api/manifest_files.sql");
static SEL_OCCURRENCES: &str = include_str!("../sql/api/blob_occurrences.sql");
static SEL_OCCURRENCE_COUNT: &str = "SELECT count(*) FROM release_file WHERE blob_id = $1";
static SEL_BLOB_BY_MD5: &str = "SELECT id, encode(blake3, 'hex'), encode(sha256, 'hex'), \
    encode(md5, 'hex'), size, stored FROM blob WHERE md5 = $1 ORDER BY id";
static SEL_BLOB_BY_SHA256: &str = "SELECT id, encode(blake3, 'hex'), encode(sha256, 'hex'), \
    encode(md5, 'hex'), size, stored FROM blob WHERE sha256 = $1 ORDER BY id";
static SEL_BLOB_BY_BLAKE3: &str = "SELECT id, encode(blake3, 'hex'), encode(sha256, 'hex'), \
    encode(md5, 'hex'), size, stored FROM blob WHERE blake3 = $1 ORDER BY id";

/// A content's row: its id, BLAKE3, SHA-256, MD5, size, and whether it is kept.
type BlobRow = (i64, String, String, String, i64, bool);
/// A row of where a content occurs: the key's parts, revision, source, verdict, path.
type OccurrenceRow = (String, String, String, String, String, i32, String, String, String);

/**
The source a served manifest names. A WordPress release whose every
file is as wordpress.org lists it is wordpress.org's, whichever way its
archive came here: the cross-check is what an imported archive's origin
is known by.
*/
fn source_served(key: &ReleaseKey, recorded: Source, checked: Checked) -> Source {
    match key.ecosystem() {
        Ecosystem::Wordpress if checked.is_as_published() => Source::WordpressOrg,
        _ => recorded,
    }
}

/// The release `key` names as it is served, if it has been read.
async fn served(pool: &PgPool, key: &ReleaseKey) -> Result<Option<Served>> {
    let picked: Option<(i64, i32, String, String)> = sqlx::query_as(SEL_PICK)
        .bind(key.ecosystem().to_string())
        .bind(key.kind().to_string())
        .bind(key.slug())
        .bind(key.version())
        .bind(key.variant())
        .fetch_optional(pool)
        .await?;
    let Some((release_id, revision, source, checked)) = picked else {
        return Ok(None);
    };
    let source: Source = source.parse().with_context(|| format!("{key}: the source {source:?}"))?;
    let checked: Checked = checked.parse().with_context(|| format!("{key}: the verdict {checked:?}"))?;
    let rows: Vec<(String, i64, String, String, String)> =
        sqlx::query_as(SEL_MANIFEST).bind(release_id).fetch_all(pool).await?;
    let files: BTreeMap<String, Entry> = rows
        .into_iter()
        .map(|(path, size, blake3, sha256, md5)| {
            let digests = Digests { md5: vec![md5], sha256: vec![sha256], blake3: vec![blake3] };
            (path, Entry { size: u64::try_from(size).ok(), digests })
        })
        .collect();
    let manifest = Manifest { source: source_served(key, source, checked), files };
    Ok(Some(Served { revision: u32::try_from(revision)?, checked, manifest }))
}

/**
The answer for the release `key`. One that has not been read and has
an upstream is queued by being asked for, once: asking again tells
what became of it.
*/
pub async fn release(pool: &PgPool, upstream: &Upstream, key: &ReleaseKey) -> Result<Answer> {
    if let Some(served) = served(pool, key).await? {
        return Ok(Answer::Found(served));
    }
    if upstream.archive_url(key).is_none() {
        return Ok(Answer::Unknown);
    }
    let answer: Answer = match queue::ask(pool, key).await? {
        State::Pending | State::Fetching => Answer::Pending,
        State::Unpublished => Answer::Unpublished,
        State::Failed => Answer::Failed,
        // fetched between the two looks; and if its release is gone again, nothing is known
        State::Done => served(pool, key).await?.map_or(Answer::Unknown, Answer::Found),
    };
    Ok(answer)
}

/**
The contents `hex` names as a digest of each of `algos`, each with at
most `limit` of the places it occurs in. `hex` is a digest of those
algorithms in lowercase.
*/
pub async fn digest(pool: &PgPool, hex: &str, algos: &[Algo], limit: i64) -> Result<Lookup> {
    let raw: Vec<u8> = from_hex(hex).ok_or_else(|| anyhow!("{hex:?}: not a hex digest"))?;
    let mut contents: Vec<Content> = Vec::new();
    for algo in algos {
        let select: &str = match algo {
            Algo::Md5 => SEL_BLOB_BY_MD5,
            Algo::Sha256 => SEL_BLOB_BY_SHA256,
            Algo::Blake3 => SEL_BLOB_BY_BLAKE3,
        };
        let blobs: Vec<BlobRow> = sqlx::query_as(select).bind(&raw).fetch_all(pool).await?;
        for (id, blake3, sha256, md5, size, stored) in blobs {
            let occurrences: i64 = sqlx::query_scalar(SEL_OCCURRENCE_COUNT).bind(id).fetch_one(pool).await?;
            let rows: Vec<OccurrenceRow> =
                sqlx::query_as(SEL_OCCURRENCES).bind(id).bind(limit).fetch_all(pool).await?;
            let releases: Vec<Occurrence> = rows.into_iter().map(occurrence).collect::<Result<_>>()?;
            contents.push(Content {
                blake3,
                sha256,
                md5,
                size: u64::try_from(size)?,
                stored,
                occurrences: u64::try_from(occurrences)?,
                releases,
            });
        }
    }
    Ok(Lookup { digest: hex.to_string(), contents })
}

fn occurrence(row: OccurrenceRow) -> Result<Occurrence> {
    let (ecosystem, kind, slug, version, variant, revision, source, checked, path) = row;
    let key = ReleaseKey::new(ecosystem.parse()?, kind.parse()?, &slug, &version, &variant)
        .with_context(|| format!("a recorded {ecosystem}/{kind}/{slug}/{version}"))?;
    Ok(Occurrence {
        key,
        revision: u32::try_from(revision)?,
        source: source.parse().with_context(|| format!("the source {source:?}"))?,
        checked: checked.parse().with_context(|| format!("the verdict {checked:?}"))?,
        path,
    })
}
