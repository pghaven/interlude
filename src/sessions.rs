//! Sign-in sessions (#20): stored server-side, each holding the person's Subsonic token
//! and salt sealed with the server's secret key. Only the sha256 of the cookie value is
//! stored, so a database read cannot be replayed as a cookie.

use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::common::secret::SecretKey;

pub const SESSION_COOKIE: &str = "interlude_session";
pub const SESSION_DAYS: i64 = 30;

#[derive(Clone)]
pub struct ActiveSession {
    pub user_id: i32,
    pub username: String,
    pub is_admin: bool,
    pub token: String,
    pub salt: String,
    pub can_see_podcasts: bool,
}

impl std::fmt::Debug for ActiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveSession")
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("is_admin", &self.is_admin)
            .field("can_see_podcasts", &self.can_see_podcasts)
            .finish_non_exhaustive()
    }
}

fn hash_cookie(cookie_value: &str) -> String {
    hex::encode(Sha256::digest(cookie_value.as_bytes()))
}

/// Starts a session and returns the raw cookie value (never stored).
pub async fn create_session(
    pool: &PgPool,
    key: &SecretKey,
    user_id: i32,
    token: &str,
    salt: &str,
    can_see_podcasts: bool,
) -> anyhow::Result<String> {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let cookie_value = hex::encode(raw);
    let sealed = key.seal(format!("{token}:{salt}").as_bytes());

    sqlx::query("DELETE FROM interlude_sessions WHERE user_id = $1 AND expires_at <= now()")
        .bind(user_id)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO interlude_sessions \
         (id_hash, user_id, subsonic_credential_enc, can_see_podcasts, expires_at) \
         VALUES ($1, $2, $3, $4, now() + make_interval(days => $5))",
    )
    .bind(hash_cookie(&cookie_value))
    .bind(user_id)
    .bind(sealed)
    .bind(can_see_podcasts)
    .bind(SESSION_DAYS as i32)
    .execute(pool)
    .await?;
    Ok(cookie_value)
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    user_id: i32,
    navidrome_username: String,
    is_admin: bool,
    subsonic_credential_enc: Vec<u8>,
    can_see_podcasts: bool,
    live: bool,
}

/// The live session for a cookie, or `None` for an unknown, expired or unopenable one
/// (the last two are deleted).
pub async fn lookup_session(
    pool: &PgPool,
    key: &SecretKey,
    cookie_value: &str,
) -> anyhow::Result<Option<ActiveSession>> {
    let id_hash = hash_cookie(cookie_value);
    let row = sqlx::query_as::<_, SessionRow>(
        "SELECT s.*, u.navidrome_username, u.is_admin, (s.expires_at > now()) AS live \
         FROM interlude_sessions s JOIN interlude_users u ON u.id = s.user_id \
         WHERE s.id_hash = $1",
    )
    .bind(&id_hash)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };

    let credential = if row.live {
        key.open(&row.subsonic_credential_enc)
            .ok()
            .and_then(|plain| String::from_utf8(plain).ok())
            .and_then(|text| {
                text.split_once(':')
                    .map(|(token, salt)| (token.to_string(), salt.to_string()))
            })
    } else {
        None
    };
    let Some((token, salt)) = credential else {
        delete_by_hash(pool, &id_hash).await?;
        return Ok(None);
    };
    Ok(Some(ActiveSession {
        user_id: row.user_id,
        username: row.navidrome_username,
        is_admin: row.is_admin,
        token,
        salt,
        can_see_podcasts: row.can_see_podcasts,
    }))
}

async fn delete_by_hash(pool: &PgPool, id_hash: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM interlude_sessions WHERE id_hash = $1")
        .bind(id_hash)
        .execute(pool)
        .await?;
    Ok(())
}

/// Ends every session of `user_id` created before `before` (#34): a Navidrome
/// refusal ends the sessions that existed when the refused request began, so a
/// sign-in that completes while it is in flight survives. Returns how many ended.
pub async fn delete_user_sessions_before(
    pool: &PgPool,
    user_id: i32,
    before: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<u64> {
    let done = sqlx::query("DELETE FROM interlude_sessions WHERE user_id = $1 AND created_at < $2")
        .bind(user_id)
        .bind(before)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

/// Whether `user_id` has a session created at or after `since` (#34): a sign-in that
/// completed while a refused request was in flight.
pub async fn has_session_since(
    pool: &PgPool,
    user_id: i32,
    since: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM interlude_sessions WHERE user_id = $1 AND created_at >= $2",
    )
    .bind(user_id)
    .bind(since)
    .fetch_one(pool)
    .await?;
    Ok(n > 0)
}

/// Ends one session; an unknown cookie is not an error.
pub async fn delete_session(pool: &PgPool, cookie_value: &str) -> anyhow::Result<()> {
    delete_by_hash(pool, &hash_cookie(cookie_value)).await
}
