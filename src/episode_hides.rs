//! Per-person episode hides (#20): an episode a person hides is left out of
//! that person's mixes only. The file and every other person's mixes are
//! untouched.

use std::collections::HashSet;

use sqlx::PgPool;

/// Hide `song_id` from `user_id`'s mixes. Hiding twice is fine.
pub async fn hide_episode(pool: &PgPool, user_id: i32, song_id: &str) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO podcast_episode_hides (user_id, navidrome_song_id)
         VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(song_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Bring a hidden episode back into `user_id`'s mixes. Unhiding one that is not
/// hidden is fine.
pub async fn unhide_episode(pool: &PgPool, user_id: i32, song_id: &str) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM podcast_episode_hides WHERE user_id = $1 AND navidrome_song_id = $2")
        .bind(user_id)
        .bind(song_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Every Navidrome song id `user_id` has hidden.
pub async fn hidden_song_ids(pool: &PgPool, user_id: i32) -> anyhow::Result<HashSet<String>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT navidrome_song_id FROM podcast_episode_hides WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(ids.into_iter().collect())
}

/// The song ids `user_id` has hidden, newest hide first.
pub async fn hidden_song_ids_newest_first(
    pool: &PgPool,
    user_id: i32,
) -> anyhow::Result<Vec<String>> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT navidrome_song_id FROM podcast_episode_hides
         WHERE user_id = $1 ORDER BY created_at DESC, navidrome_song_id",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}
