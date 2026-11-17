// Copyright (c) 2026 Mikko Tanner. All rights reserved.

/*!
The API's clients: a label and a token each. A token is random, shown
once when it is made, and kept only as its SHA-256: it is long and
random, so nothing slower is needed to keep it from being guessed back.
A revoked token stays in the table as the record of it, and its label
can be given a new one.
*/

use anyhow::{Context, Result, anyhow, bail};
use knownfiles_model::digest::to_hex;
use knownfiles_model::key::plain_part;
use sha2::{Digest, Sha256};
use sqlx::Error as SqlError;
use sqlx::PgPool;

/// What every token begins with, so one is known for what it is where it turns up.
const PREFIX: &str = "kf_";
/// The random bytes of a token, written as hex after the prefix.
const SECRET_BYTES: usize = 32;
/// A token's use is written down at most this often, in seconds.
const USE_NOTED_SECONDS: f64 = 60.0;

static INS_TOKEN: &str = "INSERT INTO api_token (label, token_hash) VALUES ($1, $2)";
static UPD_REVOKE: &str =
    "UPDATE api_token SET revoked_at = now() WHERE label = $1 AND revoked_at IS NULL";
static UPD_USED: &str = "UPDATE api_token SET last_used_at = now() WHERE id = $1";
static SEL_VERIFY: &str = include_str!("../sql/token/verify.sql");
static SEL_LIST: &str = include_str!("../sql/token/list.sql");

/// A token of the listing: its label and its dates, to the minute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub label: String,
    pub created: String,
    pub last_used: Option<String>,
    pub revoked: Option<String>,
}

/// What is kept of a token.
fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Whether `token` has the shape of one made here: the cheap test before the database is asked.
fn shaped(token: &str) -> bool {
    token.strip_prefix(PREFIX).is_some_and(|secret| {
        secret.len() == SECRET_BYTES * 2 && secret.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/**
Make a token for the client `label` and give it: the one time it is
seen. A label is a plain name, as a key's parts are, and has one token
in use at a time.
*/
pub async fn add(pool: &PgPool, label: &str) -> Result<String> {
    if !plain_part(label) {
        bail!("{label:?}: a label is letters, digits and . _ + - ~");
    }
    let mut secret = [0u8; SECRET_BYTES];
    getrandom::fill(&mut secret).map_err(|e| anyhow!("no random bytes for a token: {e}"))?;
    let token: String = format!("{PREFIX}{}", to_hex(&secret));
    match sqlx::query(INS_TOKEN).bind(label).bind(hash(&token)).execute(pool).await {
        Ok(_) => Ok(token),
        Err(SqlError::Database(e)) if e.is_unique_violation() => {
            bail!("{label}: has a token in use; revoke it before making another")
        }
        Err(e) => Err(e).context("recording the token"),
    }
}

/// The label of the client `token` is of; [None] unless it is a token in use.
pub async fn verify(pool: &PgPool, token: &str) -> Result<Option<String>> {
    if !shaped(token) {
        return Ok(None);
    }
    let found: Option<(i64, String, bool)> =
        sqlx::query_as(SEL_VERIFY).bind(hash(token)).bind(USE_NOTED_SECONDS).fetch_optional(pool).await?;
    let Some((id, label, stale)) = found else {
        return Ok(None);
    };
    if stale {
        sqlx::query(UPD_USED).bind(id).execute(pool).await?;
    }
    Ok(Some(label))
}

/// Stop accepting the token of `label`; `false` if it has none in use.
pub async fn revoke(pool: &PgPool, label: &str) -> Result<bool> {
    Ok(sqlx::query(UPD_REVOKE).bind(label).execute(pool).await?.rows_affected() > 0)
}

/// Every token ever made, those in use first.
pub async fn list(pool: &PgPool) -> Result<Vec<Listed>> {
    let rows: Vec<(String, String, Option<String>, Option<String>)> =
        sqlx::query_as(SEL_LIST).fetch_all(pool).await?;
    let listed = rows
        .into_iter()
        .map(|(label, created, last_used, revoked)| Listed { label, created, last_used, revoked });
    Ok(listed.collect())
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[tokio::test]
    async fn a_token_is_made_once_per_label_used_and_revoked() {
        let Some((_turn, pool)) = db::tests::fresh().await else { return };
        let token: String = add(&pool, "scanner-1").await.unwrap();
        assert!(shaped(&token), "{token}");
        assert_eq!(token.len(), PREFIX.len() + 64);
        assert_ne!(add(&pool, "scanner-2").await.unwrap(), token);
        assert!(add(&pool, "scanner-1").await.unwrap_err().to_string().contains("in use"));
        assert!(add(&pool, "two words").await.is_err());
        assert!(add(&pool, "").await.is_err());

        // only the token itself opens anything
        assert_eq!(verify(&pool, &token).await.unwrap().as_deref(), Some("scanner-1"));
        let other: String = format!("{PREFIX}{}", "0".repeat(SECRET_BYTES * 2));
        for wrong in [other.as_str(), "", "scanner-1", &token[PREFIX.len()..], &token.to_uppercase()] {
            assert_eq!(verify(&pool, wrong).await.unwrap(), None, "{wrong}");
        }
        let listed: Vec<Listed> = list(&pool).await.unwrap();
        assert_eq!(listed.iter().map(|l| l.label.as_str()).collect::<Vec<_>>(), ["scanner-1", "scanner-2"]);
        assert!(listed[0].last_used.is_some() && listed[0].revoked.is_none());
        assert!(listed[1].last_used.is_none());

        // revoked, it opens nothing, and the label can have a new one
        assert!(revoke(&pool, "scanner-1").await.unwrap());
        assert!(!revoke(&pool, "scanner-1").await.unwrap());
        assert!(!revoke(&pool, "nobody").await.unwrap());
        assert_eq!(verify(&pool, &token).await.unwrap(), None);
        let renewed: String = add(&pool, "scanner-1").await.unwrap();
        assert_eq!(verify(&pool, &renewed).await.unwrap().as_deref(), Some("scanner-1"));
        let listed: Vec<Listed> = list(&pool).await.unwrap();
        let shown: Vec<(&str, bool)> =
            listed.iter().map(|l| (l.label.as_str(), l.revoked.is_some())).collect();
        assert_eq!(shown, [("scanner-1", false), ("scanner-2", false), ("scanner-1", true)]);
    }
}
