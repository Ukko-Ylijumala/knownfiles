// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The database: its connections and its schema, which the migrations beside the crate
//! make and the binary carries.

use anyhow::{Context, Result};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

/// The connections one process holds at most.
const MAX_CONNECTIONS: u32 = 8;

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Connect to the database at `url`.
pub async fn connect(url: &str) -> Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .connect(url)
        .await
        .context("connecting to the database")
}

/// Bring the schema up to date; how many migrations the database has after it.
pub async fn migrate(pool: &PgPool) -> Result<usize> {
    MIGRATOR.run(pool).await.context("migrating the database")?;
    Ok(MIGRATOR.iter().count())
}

/* ===== tests ===== */

#[cfg(test)]
pub(crate) mod tests {
    use std::env;

    use tokio::sync::{Mutex, MutexGuard};

    use super::*;

    /// Names the database the tests may empty; without it they are skipped.
    const TEST_URL_VAR: &str = "KNOWNFILES_TEST_DATABASE_URL";
    /// What that database's name must end in, so a wrong URL costs nothing.
    const TEST_NAME_SUFFIX: &str = "_test";
    static SEL_DATABASE: &str = "SELECT current_database()";
    static SEL_TABLES: &str = "SELECT count(*) FROM information_schema.tables \
        WHERE table_schema = 'public' AND table_name = ANY($1)";
    static RESET_SCHEMA: &str = "DROP SCHEMA public CASCADE; CREATE SCHEMA public";

    /// The tests share one database, so they take turns.
    static TURN: Mutex<()> = Mutex::const_new(());

    /**
    The test database emptied and migrated, and the turn to use it;
    [None] when no test database is named. Panics rather than touch a
    database not named as one for tests.
    */
    pub(crate) async fn fresh() -> Option<(MutexGuard<'static, ()>, PgPool)> {
        let Ok(url) = env::var(TEST_URL_VAR) else {
            eprintln!("skipped: {TEST_URL_VAR} is not set");
            return None;
        };
        let turn = TURN.lock().await;
        let pool: PgPool = connect(&url).await.unwrap();
        let name: String = sqlx::query_scalar(SEL_DATABASE).fetch_one(&pool).await.unwrap();
        assert!(name.ends_with(TEST_NAME_SUFFIX), "{name}: not a test database");
        sqlx::raw_sql(RESET_SCHEMA).execute(&pool).await.unwrap();
        migrate(&pool).await.unwrap();
        Some((turn, pool))
    }

    #[tokio::test]
    async fn the_migrations_apply_and_are_applied_once() {
        let Some((_turn, pool)) = fresh().await else { return };
        assert!(migrate(&pool).await.unwrap() >= 1);
        let tables = vec!["blob", "component", "release", "path", "release_file", "fetch_job", "api_token"];
        let found: i64 = sqlx::query_scalar(SEL_TABLES).bind(&tables).fetch_one(&pool).await.unwrap();
        assert_eq!(found, tables.len() as i64);
    }
}
