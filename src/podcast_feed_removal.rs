//! Removing a podcast feed (#261). Removal is a request: the CLI and the web
//! handler only set `podcast_feeds.remove_requested_at`, because the web
//! process must not touch the NAS (#128). Each worker cycle,
//! [`process_feed_removals`] marks the feed's episodes for deletion, so
//! `process_delete_requests` deletes their files, `.lrc` and Navidrome
//! records, and deletes the feed once none are left.

// Also compiled into the `interlude` binary, which uses only the request side;
// the worker phase is dead code there.
#![allow(dead_code)]

use anyhow::{Context, Result};
use sqlx::PgPool;
use tracing::info;

/// What a removal request found.
#[derive(Debug, Clone, PartialEq)]
pub struct RemovalSummary {
    pub title: Option<String>,
    pub episodes: i64,
}

/// What removing a feed would delete.
#[derive(Debug, Clone, PartialEq)]
pub struct RemovalPreview {
    pub title: Option<String>,
    pub episodes: i64,
    /// Episodes with a file on the NAS (`final_path` set).
    pub files: i64,
}

/// Ask the worker to remove a feed and delete its episodes. An earlier
/// request keeps its time. `None` when there is no such feed.
pub async fn request_removal(pool: &PgPool, feed_id: i32) -> Result<Option<RemovalSummary>> {
    let row: Option<(Option<String>, i64)> = sqlx::query_as(
        r#"
        WITH marked AS (
            UPDATE podcast_feeds
               SET remove_requested_at = COALESCE(remove_requested_at, now())
             WHERE id = $1
            RETURNING id, title
        )
        SELECT marked.title,
               (SELECT COUNT(*) FROM podcast_episodes e WHERE e.feed_id = marked.id)
          FROM marked
        "#,
    )
    .bind(feed_id)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("failed to request removal of feed {feed_id}"))?;
    Ok(row.map(|(title, episodes)| RemovalSummary { title, episodes }))
}

/// What removing the feed would delete; changes nothing.
pub async fn removal_preview(pool: &PgPool, feed_id: i32) -> Result<Option<RemovalPreview>> {
    let row: Option<(Option<String>, i64, i64)> = sqlx::query_as(
        r#"
        SELECT f.title,
               (SELECT COUNT(*) FROM podcast_episodes e WHERE e.feed_id = f.id),
               (SELECT COUNT(*) FROM podcast_episodes e
                 WHERE e.feed_id = f.id AND e.final_path IS NOT NULL)
          FROM podcast_feeds f
         WHERE f.id = $1
        "#,
    )
    .bind(feed_id)
    .fetch_optional(pool)
    .await
    .with_context(|| format!("failed to preview removal of feed {feed_id}"))?;
    Ok(row.map(|(title, episodes, files)| RemovalPreview {
        title,
        episodes,
        files,
    }))
}

/// Whether a feed with this URL is waiting to be removed.
pub async fn is_being_removed(pool: &PgPool, rss_url: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM podcast_feeds \
                         WHERE rss_url = $1 AND remove_requested_at IS NOT NULL)",
    )
    .bind(rss_url)
    .fetch_one(pool)
    .await
    .context("failed to check whether the feed is being removed")
}

/// Worker phase: mark every episode of a feed being removed for deletion,
/// then delete the removed feeds that have no episodes left. Returns the
/// number of feeds deleted.
///
/// Marking runs every cycle, so an episode that arrived just before the
/// request is caught too. The feed is deleted on the cycle after its last
/// episode goes; an episode whose delete gave up (`MAX_DELETE_ATTEMPTS`)
/// keeps the feed until someone retries or deletes it.
pub async fn process_feed_removals(pool: &PgPool) -> Result<usize> {
    let marked = sqlx::query(
        r#"
        UPDATE podcast_episodes
           SET delete_requested_at = COALESCE(delete_requested_at, now())
         WHERE delete_requested_at IS NULL
           AND feed_id IN (SELECT id FROM podcast_feeds WHERE remove_requested_at IS NOT NULL)
        "#,
    )
    .execute(pool)
    .await
    .context("failed to mark episodes of removed feeds for deletion")?
    .rows_affected();
    if marked > 0 {
        info!(
            count = marked,
            "marked episodes of removed feeds for deletion"
        );
    }

    let deleted: Vec<(i32, Option<String>)> = sqlx::query_as(
        r#"
        DELETE FROM podcast_feeds f
         WHERE f.remove_requested_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM podcast_episodes e WHERE e.feed_id = f.id)
        RETURNING f.id, f.title
        "#,
    )
    .fetch_all(pool)
    .await
    .context("failed to delete emptied removed feeds")?;
    for (id, title) in &deleted {
        info!(
            feed_id = id,
            "removed feed '{}'",
            title.as_deref().unwrap_or("untitled")
        );
    }
    Ok(deleted.len())
}
