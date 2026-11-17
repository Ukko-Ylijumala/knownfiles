// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The queue: the releases that have been asked for, each once, and what
became of asking. A job is pending until a worker takes it; a release
that was read is done, one the upstream does not have is unpublished
and stays so (the negative cache), and one that keeps failing is tried
again later and later, and given up on after a number of attempts.
Workers take jobs with `FOR UPDATE SKIP LOCKED`, so several can run. A
job a worker died with comes due again by itself.
*/

use anyhow::{Context, Result};
use knownfiles_model::ReleaseKey;
use sqlx::PgPool;
use strum::{Display, EnumString};

/// How long a worker may hold a job before it is taken as abandoned, in seconds.
const HOLD_SECONDS: f64 = 30.0 * 60.0;
/// The wait after a first failure; each further one waits `RETRY_FACTOR` times longer.
const RETRY_SECONDS: f64 = 60.0;
const RETRY_FACTOR: f64 = 4.0;
/// A job that failed this many times is not tried again.
const MAX_ATTEMPTS: i32 = 5;

static INS_ASK: &str = include_str!("../sql/queue/ask.sql");
static UPD_TAKE: &str = include_str!("../sql/queue/take.sql");
static UPD_FINISH: &str = include_str!("../sql/queue/finish.sql");
static SEL_LIST: &str = include_str!("../sql/queue/list.sql");
static SEL_COUNTS: &str = "SELECT state::text, count(*) FROM fetch_job GROUP BY state ORDER BY state";

/// A row of the listing: the key's parts, the state, the attempts, the last error.
type ListedRow = (String, String, String, String, String, String, i32, Option<String>);

/// A job's state, as the database's `fetch_state` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display, EnumString)]
#[strum(serialize_all = "snake_case")]
pub enum State {
    Pending,
    Fetching,
    Done,
    /// The upstream has no such release.
    Unpublished,
    /// Given up on.
    Failed,
}

/// A job a worker holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: i64,
    pub key: ReleaseKey,
    /// How many times it has been taken, this time included.
    pub attempts: i32,
}

/// A job that is not done, for the listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub key: ReleaseKey,
    pub state: State,
    pub attempts: i32,
    pub last_error: Option<String>,
}

fn key_of(ecosystem: &str, kind: &str, slug: &str, version: &str, variant: &str) -> Result<ReleaseKey> {
    let key = ReleaseKey::new(ecosystem.parse()?, kind.parse()?, slug, version, variant);
    key.with_context(|| format!("the queue's {ecosystem}/{kind}/{slug}/{version}"))
}

/// Ask for `key`: queued if it never was. The state it has, which is not pending if it was asked before.
pub async fn ask(pool: &PgPool, key: &ReleaseKey) -> Result<State> {
    let state: String = sqlx::query_scalar(INS_ASK)
        .bind(key.ecosystem().to_string())
        .bind(key.kind().to_string())
        .bind(key.slug())
        .bind(key.version())
        .bind(key.variant())
        .fetch_one(pool)
        .await?;
    Ok(state.parse()?)
}

/// Take at most `limit` of the jobs that are due.
pub async fn take(pool: &PgPool, limit: i64) -> Result<Vec<Job>> {
    let rows: Vec<(i64, String, String, String, String, String, i32)> =
        sqlx::query_as(UPD_TAKE).bind(limit).bind(HOLD_SECONDS).fetch_all(pool).await?;
    rows.into_iter()
        .map(|(id, ecosystem, kind, slug, version, variant, attempts)| {
            Ok(Job { id, key: key_of(&ecosystem, &kind, &slug, &version, &variant)?, attempts })
        })
        .collect()
}

/// A held job ended as `state`, which is done or unpublished.
pub async fn finish(pool: &PgPool, job: &Job, state: State) -> Result<()> {
    sqlx::query(UPD_FINISH)
        .bind(job.id)
        .bind(state.to_string())
        .bind(None::<&str>)
        .bind(0.0_f64)
        .execute(pool)
        .await?;
    Ok(())
}

/// A held job failed with `error`: due again after a wait that grows, or given up on. The state it has now.
pub async fn fail(pool: &PgPool, job: &Job, error: &str) -> Result<State> {
    let (state, wait): (State, f64) = match job.attempts >= MAX_ATTEMPTS {
        true => (State::Failed, 0.0),
        false => (State::Pending, RETRY_SECONDS * RETRY_FACTOR.powi(job.attempts.max(1) - 1)),
    };
    sqlx::query(UPD_FINISH)
        .bind(job.id)
        .bind(state.to_string())
        .bind(error)
        .bind(wait)
        .execute(pool)
        .await?;
    Ok(state)
}

/// The jobs that are not done.
pub async fn list(pool: &PgPool) -> Result<Vec<Listed>> {
    let rows: Vec<ListedRow> = sqlx::query_as(SEL_LIST).fetch_all(pool).await?;
    rows.into_iter()
        .map(|(ecosystem, kind, slug, version, variant, state, attempts, last_error)| {
            let key: ReleaseKey = key_of(&ecosystem, &kind, &slug, &version, &variant)?;
            Ok(Listed { key, state: state.parse()?, attempts, last_error })
        })
        .collect()
}

/// How many jobs are in each state that has any.
pub async fn counts(pool: &PgPool) -> Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(SEL_COUNTS).fetch_all(pool).await?)
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use knownfiles_model::{Ecosystem, Kind};

    use super::*;
    use crate::db;

    static SEL_DUE_IN: &str =
        "SELECT (extract(epoch FROM next_try - now()))::float8 FROM fetch_job WHERE id = $1";

    #[tokio::test]
    async fn a_job_is_asked_once_taken_once_and_retried_later_and_later() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let key = |slug: &str| ReleaseKey::new(Ecosystem::Wordpress, Kind::Plugin, slug, "1.0", "").unwrap();
        assert_eq!(ask(&pool, &key("a")).await.unwrap(), State::Pending);
        assert_eq!(ask(&pool, &key("a")).await.unwrap(), State::Pending);
        assert_eq!(ask(&pool, &key("b")).await.unwrap(), State::Pending);
        assert_eq!(ask(&pool, &key("c")).await.unwrap(), State::Pending);

        // each job goes to one taker, and a taken one is not due
        let first: Vec<Job> = take(&pool, 2).await.unwrap();
        let second: Vec<Job> = take(&pool, 2).await.unwrap();
        assert_eq!(first.iter().map(|j| j.key.slug()).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(second.iter().map(|j| j.key.slug()).collect::<Vec<_>>(), ["c"]);
        assert!(take(&pool, 2).await.unwrap().is_empty());
        assert_eq!(first[0].attempts, 1);

        finish(&pool, &first[0], State::Done).await.unwrap();
        finish(&pool, &first[1], State::Unpublished).await.unwrap();
        // asked again, what is known is the answer: nothing is queued twice
        assert_eq!(ask(&pool, &key("a")).await.unwrap(), State::Done);
        assert_eq!(ask(&pool, &key("b")).await.unwrap(), State::Unpublished);

        // a failure waits, longer each time, and the last attempt is the end
        assert_eq!(fail(&pool, &second[0], "timed out").await.unwrap(), State::Pending);
        let due_in: f64 = sqlx::query_scalar(SEL_DUE_IN).bind(second[0].id).fetch_one(&pool).await.unwrap();
        assert!((50.0..=60.0).contains(&due_in), "{due_in}");
        let third = Job { attempts: 3, ..second[0].clone() };
        fail(&pool, &third, "timed out").await.unwrap();
        let due_in: f64 = sqlx::query_scalar(SEL_DUE_IN).bind(third.id).fetch_one(&pool).await.unwrap();
        assert!((950.0..=960.0).contains(&due_in), "{due_in}");
        let last = Job { attempts: MAX_ATTEMPTS, ..third };
        assert_eq!(fail(&pool, &last, "timed out").await.unwrap(), State::Failed);

        let listed: Vec<Listed> = list(&pool).await.unwrap();
        let shown: Vec<(&str, State, Option<&str>)> =
            listed.iter().map(|l| (l.key.slug(), l.state, l.last_error.as_deref())).collect();
        assert_eq!(shown, [("b", State::Unpublished, None), ("c", State::Failed, Some("timed out"))]);
        let counts: Vec<(String, i64)> = counts(&pool).await.unwrap();
        assert_eq!(counts.len(), 3);
    }
}
