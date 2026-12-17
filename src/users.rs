//! Interlude's people (#20): one row per Navidrome account.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::common::navidrome::NavidromeClient;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct User {
    pub id: i32,
    pub navidrome_username: String,
    pub is_admin: bool,
    pub created_at: DateTime<Utc>,
    pub last_login_at: Option<DateTime<Utc>>,
}

/// Creates the user, or updates the admin flag of the existing one.
pub async fn upsert_user(pool: &PgPool, username: &str, is_admin: bool) -> anyhow::Result<User> {
    let user = sqlx::query_as::<_, User>(
        "INSERT INTO interlude_users (navidrome_username, is_admin) VALUES ($1, $2) \
         ON CONFLICT (navidrome_username) DO UPDATE SET is_admin = EXCLUDED.is_admin \
         RETURNING *",
    )
    .bind(username)
    .bind(is_admin)
    .fetch_one(pool)
    .await?;
    Ok(user)
}

/// Stamps a sign-in on the person's row.
pub async fn record_login(pool: &PgPool, user_id: i32) -> anyhow::Result<()> {
    sqlx::query("UPDATE interlude_users SET last_login_at = now() WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Stores a live admin flag for the person.
pub async fn set_admin(pool: &PgPool, user_id: i32, is_admin: bool) -> anyhow::Result<()> {
    sqlx::query("UPDATE interlude_users SET is_admin = $2 WHERE id = $1")
        .bind(user_id)
        .bind(is_admin)
        .execute(pool)
        .await?;
    Ok(())
}

/// Creates the user as a non-admin if new; an existing user keeps their stored flag.
pub async fn get_or_create_user(pool: &PgPool, username: &str) -> anyhow::Result<User> {
    sqlx::query(
        "INSERT INTO interlude_users (navidrome_username) VALUES ($1) \
         ON CONFLICT (navidrome_username) DO NOTHING",
    )
    .bind(username)
    .execute(pool)
    .await?;
    let user =
        sqlx::query_as::<_, User>("SELECT * FROM interlude_users WHERE navidrome_username = $1")
            .bind(username)
            .fetch_one(pool)
            .await?;
    Ok(user)
}

/// Start-up: makes the env account a user and gives it a default mix. Navidrome
/// being down never stops start-up: the account is then created as a non-admin, or
/// kept as it is.
pub async fn ensure_owner(
    pool: &PgPool,
    client: &NavidromeClient,
    username: &str,
) -> anyhow::Result<User> {
    let user = match client.get_user(username).await {
        // Navidrome's own spelling of the name is the canonical one.
        Ok(nd) => upsert_user(pool, &nd.username, nd.admin_role).await?,
        Err(e) => {
            tracing::warn!(
                "could not ask Navidrome about {username}: {e:#}; keeping the stored admin flag"
            );
            get_or_create_user(pool, username).await?
        }
    };
    crate::podcast_config::ensure_default_mix(pool, user.id).await?;
    Ok(user)
}
