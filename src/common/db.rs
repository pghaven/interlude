use crate::common::config::Config;
use anyhow::Context;
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use std::str::FromStr;

pub async fn connect(cfg: &Config) -> anyhow::Result<PgPool> {
    let url = cfg
        .postgres_url
        .as_ref()
        .context("POSTGRES_URL is required for DB-backed commands")?;

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(url)
        .await
        .context("failed to connect to postgres")?;

    Ok(pool)
}

/// Session options that make every connection in a pool read-only by default.
fn read_only_session_options() -> [(&'static str, &'static str); 1] {
    [("default_transaction_read_only", "on")]
}

/// Connect with every session defaulting to read-only transactions.
pub async fn connect_read_only(cfg: &Config) -> anyhow::Result<PgPool> {
    let url = cfg
        .postgres_url
        .as_ref()
        .context("POSTGRES_URL is required for DB-backed commands")?;

    let options = PgConnectOptions::from_str(url)
        .context("POSTGRES_URL is not a valid postgres connection string")?
        .options(read_only_session_options());

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(options)
        .await
        .context("failed to connect to postgres")?;

    Ok(pool)
}

/// Fail unless the pool's sessions really are read-only.
pub async fn ensure_read_only(pool: &PgPool) -> anyhow::Result<()> {
    let value: String = sqlx::query_scalar("SHOW transaction_read_only")
        .fetch_one(pool)
        .await
        .context("failed to check transaction_read_only")?;
    if value != "on" {
        anyhow::bail!("database connection is not read-only (transaction_read_only is {value})");
    }
    Ok(())
}

pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::migrate!()
        .run(pool)
        .await
        .context("failed to run migrations")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    /// #39: sqlx records each applied migration's checksum and refuses to start when a
    /// file's bytes change, so an edit to an applied migration (even a comment) stops
    /// production at its next deploy. Every migration's checksum is pinned here.
    #[test]
    fn applied_migrations_never_change() {
        let recorded: std::collections::BTreeMap<i64, String> =
            include_str!("../../migrations/checksums.txt")
                .lines()
                .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
                .map(|l| {
                    let (v, sum) = l.split_once(' ').expect("VERSION SHA384");
                    (v.parse().expect("version"), sum.trim().to_string())
                })
                .collect();
        let actual: std::collections::BTreeMap<i64, String> = sqlx::migrate!()
            .iter()
            .map(|m| (m.version, hex::encode(&m.checksum)))
            .collect();
        assert_eq!(
            actual, recorded,
            "a migration changed, or a new one has no line in migrations/checksums.txt"
        );
    }

    use super::*;

    #[test]
    fn read_only_session_options_sets_default_transaction_read_only_on() {
        assert_eq!(
            read_only_session_options(),
            [("default_transaction_read_only", "on")]
        );
    }
}
