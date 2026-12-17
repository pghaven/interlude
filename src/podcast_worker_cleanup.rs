// This module is primarily used by the podcast_worker binary.
// It is also included in the main binary so podcast_feed_cli can call delete_episode.
// The remaining functions are dead code only in that binary context.
#![allow(dead_code)]

use crate::common::config::Config;
use crate::podcast_download_models::PodcastEpisode;
use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use std::fs;
use tracing::{error, info, warn};

/// Retention settings for one feed: per-feed overrides, falling back to global
/// config where an override is NULL.
///
/// This is the single source of truth for "is this episode too old to keep".
/// The retention phase, the CLI dry-run preview and the feed ingestion filter
/// all derive the cutoff from here.
///
/// Issue #48: ingestion previously applied no age check at all, so it kept
/// re-inserting items that retention had deleted minutes earlier — 143,337
/// download/delete cycles across six feeds. Both sides now read the same
/// expression, so they cannot drift back out of agreement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub max_episodes: i32,
    pub max_age_days: i32,
}

impl RetentionPolicy {
    /// Load a feed's effective policy.
    pub async fn for_feed(pool: &PgPool, config: &Config, feed_id: i32) -> Result<Self> {
        let row = sqlx::query(
            "SELECT max_episodes_override, max_age_days_override FROM podcast_feeds WHERE id = $1",
        )
        .bind(feed_id)
        .fetch_optional(pool)
        .await
        .context("failed to fetch feed overrides")?;

        Ok(Self {
            max_episodes: row
                .as_ref()
                .and_then(|r| {
                    sqlx::Row::try_get::<Option<i32>, _>(r, "max_episodes_override")
                        .ok()
                        .flatten()
                })
                .unwrap_or(config.podcast_config.max_episodes_per_feed),
            max_age_days: row
                .as_ref()
                .and_then(|r| {
                    sqlx::Row::try_get::<Option<i32>, _>(r, "max_age_days_override")
                        .ok()
                        .flatten()
                })
                .unwrap_or(config.podcast_config.max_age_days),
        })
    }

    /// The cutoff bound to `pe.published_at < $3` in the retention queries.
    /// Do not recompute this expression at a call site — call this instead.
    pub fn age_cutoff(&self, now: DateTime<Utc>) -> DateTime<Utc> {
        now - Duration::days(self.max_age_days as i64)
    }

    /// True when retention's age predicate would select this episode for
    /// deletion, and therefore when ingestion must not insert it.
    ///
    /// Mirrors SQL three-valued logic: `NULL < timestamptz` evaluates to NULL,
    /// not true, so an episode with no `published_at` is never age-deleted and
    /// must not be filtered out at ingest either.
    pub fn is_expired_by_age(
        &self,
        published_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> bool {
        match published_at {
            Some(published_at) => published_at < self.age_cutoff(now),
            None => false,
        }
    }
}

/// Clean up old episodes across all feeds based on retention policies.
/// Returns the number of episodes deleted. The caller is responsible for
/// triggering a Navidrome scan if the count is nonzero.
pub async fn cleanup_old_episodes(pool: &PgPool, config: &Config) -> Result<usize> {
    info!("starting cleanup of old episodes");

    // Get all feed IDs
    let feed_ids: Vec<i32> = sqlx::query_scalar("SELECT id FROM podcast_feeds ORDER BY id")
        .fetch_all(pool)
        .await
        .context("failed to fetch feed IDs")?;

    if feed_ids.is_empty() {
        info!("no feeds found, skipping cleanup");
        return Ok(0);
    }

    info!("checking {} feeds for cleanup", feed_ids.len());

    let mut total_deleted = 0usize;

    // Clean up each feed
    for feed_id in feed_ids {
        match cleanup_feed_episodes(pool, config, feed_id).await {
            Ok(deleted_count) => {
                if deleted_count > 0 {
                    info!("deleted {} episodes from feed {}", deleted_count, feed_id);
                    total_deleted += deleted_count;
                }
            }
            Err(e) => {
                error!("failed to cleanup feed {}: {:#}", feed_id, e);
                // Continue with other feeds
            }
        }
    }

    if total_deleted > 0 {
        info!(
            "cleanup completed: deleted {} total episodes",
            total_deleted
        );
    } else {
        info!("cleanup completed: no episodes deleted");
    }

    Ok(total_deleted)
}

/// Clean up old episodes for a specific feed based on retention policies
pub async fn cleanup_feed_episodes(pool: &PgPool, config: &Config, feed_id: i32) -> Result<usize> {
    let policy = RetentionPolicy::for_feed(pool, config, feed_id).await?;
    let cutoff_date = policy.age_cutoff(Utc::now());

    // Query episodes to delete using CTE with ROW_NUMBER()
    // We want to delete episodes that:
    // 1. Are ranked beyond max_episodes_per_feed (by published_at DESC)
    // 2. OR were published before cutoff_date
    // Include pending and failed (in addition to completed) so they don't accumulate
    // unbounded. Exclude downloading/staged/processed — those are in-flight.
    let episodes_to_delete = sqlx::query_as::<_, PodcastEpisode>(
        r#"
        WITH ranked AS (
            SELECT id,
                   ROW_NUMBER() OVER (PARTITION BY feed_id ORDER BY published_at DESC NULLS LAST) AS row_num
            FROM podcast_episodes
            WHERE feed_id = $1 AND status IN ('pending', 'failed', 'completed', 'reprocessing')
        )
        SELECT pe.* FROM podcast_episodes pe
        JOIN ranked r ON pe.id = r.id
        WHERE r.row_num > $2 OR pe.published_at < $3
        ORDER BY pe.published_at ASC NULLS FIRST
        "#
    )
    .bind(feed_id)
    .bind(policy.max_episodes)
    .bind(cutoff_date)
    .fetch_all(pool)
    .await
    .context("failed to query episodes for cleanup")?;

    if episodes_to_delete.is_empty() {
        return Ok(0);
    }

    let mut deleted_count = 0usize;

    for episode in episodes_to_delete {
        match delete_episode(pool, &config.podcast_config.media_dir, &episode).await {
            Ok(_) => {
                deleted_count += 1;
                info!(
                    "deleted episode '{}' (id={}, feed={})",
                    episode.title.as_deref().unwrap_or("untitled"),
                    episode.id,
                    feed_id
                );
            }
            Err(e) => {
                error!(
                    "failed to delete episode '{}' (id={}): {:#}",
                    episode.title.as_deref().unwrap_or("untitled"),
                    episode.id,
                    e
                );
                // Continue with other episodes
            }
        }
    }

    Ok(deleted_count)
}

/// Query episodes that would be deleted by the retention policy for a feed,
/// without actually deleting them. Used by the CLI cleanup --dry-run path.
pub async fn preview_feed_cleanup(
    pool: &PgPool,
    config: &Config,
    feed_id: i32,
) -> anyhow::Result<Vec<PodcastEpisode>> {
    let policy = RetentionPolicy::for_feed(pool, config, feed_id).await?;
    let cutoff_date = policy.age_cutoff(Utc::now());

    let episodes = sqlx::query_as::<_, PodcastEpisode>(
        r#"
        WITH ranked AS (
            SELECT id,
                   ROW_NUMBER() OVER (PARTITION BY feed_id ORDER BY published_at DESC NULLS LAST) AS row_num
            FROM podcast_episodes
            WHERE feed_id = $1 AND status IN ('pending', 'failed', 'completed', 'reprocessing')
        )
        SELECT pe.* FROM podcast_episodes pe
        JOIN ranked r ON pe.id = r.id
        WHERE r.row_num > $2 OR pe.published_at < $3
        ORDER BY pe.published_at ASC NULLS FIRST
        "#
    )
    .bind(feed_id)
    .bind(policy.max_episodes)
    .bind(cutoff_date)
    .fetch_all(pool)
    .await
    .context("failed to query episodes for cleanup preview")?;

    Ok(episodes)
}

/// What happened to an episode's final published file during cleanup.
/// Determines whether the database row can be deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinalFileOutcome {
    /// The file is gone — deleted just now, already absent, or confirmed
    /// absent by a re-stat after a `remove_file` error. Safe to delete the row.
    Removed,
    /// A re-stat after a `remove_file` error shows the file is still there:
    /// a real failure. Keep the row so the next cycle retries.
    Kept,
    /// The re-stat itself failed too: genuinely unknown. Leave the row
    /// alone rather than guess in either direction.
    Unknown,
}

/// Clean up an episode's on-disk files: final, `.lrc` sidecar, staging, and
/// original. Each is attempted independently of the others' outcome, so a
/// failure on one never skips the rest. Returns the final file's outcome,
/// which the caller uses to decide whether the episode's row can be deleted.
///
/// `remove_final_file` is injectable so tests can simulate an NFS `unlink`
/// that times out but actually completes on the server — `remove_file` is
/// not idempotent over NFS, and its return value does not tell you whether
/// the server performed it. See issue #61.
fn cleanup_episode_files(
    episode: &PodcastEpisode,
    remove_final_file: impl Fn(&str) -> std::io::Result<()>,
) -> FinalFileOutcome {
    let final_outcome = match &episode.final_path {
        None => FinalFileOutcome::Removed,
        Some(final_path) => match fs::metadata(final_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                warn!(
                    "final file not found at '{}': removing DB record only",
                    final_path
                );
                FinalFileOutcome::Removed
            }
            Err(e) => {
                warn!(
                    "cannot access final file '{}': {} — leaving DB record alone",
                    final_path, e
                );
                FinalFileOutcome::Unknown
            }
            Ok(_) => match remove_final_file(final_path) {
                Ok(()) => {
                    info!("deleted file: {}", final_path);
                    FinalFileOutcome::Removed
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Already gone by the time remove_file ran.
                    FinalFileOutcome::Removed
                }
                Err(e) => {
                    // A timed-out unlink is indistinguishable from a failed
                    // one, and the server may have completed it anyway.
                    // Re-stat rather than assume failure.
                    warn!(
                        "remove_file failed for final file '{}': {} — re-checking",
                        final_path, e
                    );
                    match fs::metadata(final_path) {
                        Err(e2) if e2.kind() == std::io::ErrorKind::NotFound => {
                            info!(
                                "final file '{}' confirmed absent after remove_file error \
                                 ({}): treating as deleted",
                                final_path, e
                            );
                            FinalFileOutcome::Removed
                        }
                        Err(e2) => {
                            warn!(
                                "cannot re-check final file '{}' after remove_file error: {} \
                                 — leaving DB record alone",
                                final_path, e2
                            );
                            FinalFileOutcome::Unknown
                        }
                        Ok(_) => {
                            warn!(
                                "final file '{}' still present after remove_file error {} \
                                 — keeping DB record for retry",
                                final_path, e
                            );
                            FinalFileOutcome::Kept
                        }
                    }
                }
            },
        },
    };

    // Delete .lrc sidecar file if it exists — independent of final_outcome.
    if let Some(final_path) = &episode.final_path {
        let lrc_path = std::path::Path::new(final_path).with_extension("lrc");
        if lrc_path.exists() {
            match fs::remove_file(&lrc_path) {
                Ok(_) => info!("deleted lrc sidecar: {}", lrc_path.display()),
                Err(e) => warn!("failed to delete lrc sidecar {}: {}", lrc_path.display(), e),
            }
        }
    }

    // Delete staging file if it exists — independent of final_outcome.
    if let Some(staging_path) = &episode.staging_path {
        if fs::metadata(staging_path).is_ok() {
            match fs::remove_file(staging_path) {
                Ok(_) => info!("deleted staging file: {}", staging_path),
                Err(e) => warn!("failed to delete staging file '{}': {}", staging_path, e),
            }
        }
    }

    // Delete original file if it exists — independent of final_outcome.
    if let Some(original_path) = &episode.original_path {
        match fs::metadata(original_path) {
            Ok(_) => {
                if let Err(e) = fs::remove_file(original_path) {
                    warn!("failed to delete original file '{}': {}", original_path, e);
                } else {
                    info!("deleted original file: {}", original_path);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Already gone — fine
            }
            Err(e) => {
                warn!("cannot access original file '{}': {}", original_path, e);
            }
        }
    }

    final_outcome
}

/// Tombstone reason for episodes the user deleted from the UI.
const USER_DELETED_REASON: &str = "user_deleted";

/// Automatic attempts for a requested delete (one per worker cycle, about 25
/// minutes). After that the request waits for the user to retry or cancel it,
/// instead of failing silently every cycle forever (#130).
pub const MAX_DELETE_ATTEMPTS: i32 = 5;

/// Record a failed attempt so the UI can show it and the retries stop at
/// `MAX_DELETE_ATTEMPTS`. Best effort: if even this fails, the request is
/// simply retried next cycle, as before.
async fn record_delete_failure(pool: &PgPool, episode: &PodcastEpisode, error: &anyhow::Error) {
    if let Err(e) = sqlx::query(
        "UPDATE podcast_episodes
         SET delete_attempts = delete_attempts + 1, delete_error = $1
         WHERE id = $2",
    )
    .bind(format!("{error:#}"))
    .bind(episode.id)
    .execute(pool)
    .await
    {
        error!(
            "failed to record the delete failure for episode id={}: {:#}",
            episode.id, e
        );
    }
}

/// Delete episodes whose removal was requested from the web UI.
///
/// The web process cannot touch the NAS (no Full Disk Access; an NFS unlink
/// from it hangs, #128), so it only sets `delete_requested_at`. This runs in the
/// worker, reuses `delete_episode` (files, pending-purge record, row), and
/// returns the number deleted so the caller can fold it into the scan decision.
/// A failure on one episode leaves its request in place for the next cycle.
///
/// Each episode is tombstoned *before* it is deleted. The ingest query skips
/// tombstoned `(feed_id, guid)` pairs, so an episode that is still in the feed
/// is not re-downloaded after the user deleted it (#132). The order matters: a
/// crash in between leaves a tombstone with the row still present, which is
/// harmless, whereas deleting first could leave the row gone with no record
/// that it was seen (the #48 re-ingestion loop). Retention deletes are
/// deliberately not tombstoned (migration 027).
pub async fn process_delete_requests(pool: &PgPool, config: &Config) -> Result<usize> {
    let requested: Vec<PodcastEpisode> = sqlx::query_as(
        "SELECT * FROM podcast_episodes \
         WHERE delete_requested_at IS NOT NULL AND delete_attempts < $1 \
         ORDER BY delete_requested_at",
    )
    .bind(MAX_DELETE_ATTEMPTS)
    .fetch_all(pool)
    .await
    .context("failed to fetch episodes with a pending delete request")?;

    let mut deleted = 0usize;
    for episode in &requested {
        if let Err(e) = sqlx::query(
            r#"
            INSERT INTO podcast_episode_tombstones (feed_id, guid, reason, title)
            VALUES ($1, $2, $3, $4)
            ON CONFLICT (feed_id, guid) DO UPDATE
                SET deleted_at = now(),
                    reason = EXCLUDED.reason
            "#,
        )
        .bind(episode.feed_id)
        .bind(&episode.guid)
        .bind(USER_DELETED_REASON)
        .bind(episode.title.as_deref())
        .execute(pool)
        .await
        {
            // Without the tombstone the episode could come back, so leave the
            // request in place and retry the whole thing next cycle.
            let e = anyhow::Error::new(e).context("failed to record the tombstone");
            error!(
                "failed to tombstone requested episode '{}' (id={}), will retry: {:#}",
                episode.title.as_deref().unwrap_or("untitled"),
                episode.id,
                e
            );
            record_delete_failure(pool, episode, &e).await;
            continue;
        }
        match delete_episode(pool, &config.podcast_config.media_dir, episode).await {
            Ok(()) => {
                deleted += 1;
                info!(
                    "deleted requested episode '{}' (id={})",
                    episode.title.as_deref().unwrap_or("untitled"),
                    episode.id
                );
            }
            Err(e) => {
                error!(
                    "failed to delete requested episode '{}' (id={}), will retry: {:#}",
                    episode.title.as_deref().unwrap_or("untitled"),
                    episode.id,
                    e
                );
                record_delete_failure(pool, episode, &e).await;
            }
        }
    }
    Ok(deleted)
}

/// Delete a single episode (file and database record)
pub async fn delete_episode(
    pool: &PgPool,
    media_dir: &std::path::Path,
    episode: &PodcastEpisode,
) -> Result<()> {
    match cleanup_episode_files(episode, |path| fs::remove_file(path)) {
        FinalFileOutcome::Removed => {}
        FinalFileOutcome::Kept => {
            anyhow::bail!(
                "final file for episode {} still present after remove_file failure \
                 — keeping DB record for retry",
                episode.id
            );
        }
        FinalFileOutcome::Unknown => {
            anyhow::bail!(
                "could not determine final file state for episode {} — leaving DB record alone",
                episode.id
            );
        }
    }

    // Remember the path so the worker may purge Navidrome's "missing" record.
    if let Some(final_path) = &episode.final_path {
        crate::podcast_pending_purge::record(pool, media_dir, final_path).await?;
    }

    // Delete database record
    let result = sqlx::query("DELETE FROM podcast_episodes WHERE id = $1")
        .bind(episode.id)
        .execute(pool)
        .await
        .context("failed to delete episode from database")?;

    if result.rows_affected() == 0 {
        warn!("episode {} not found in database", episode.id);
    }

    Ok(())
}

/// Remove completed episodes whose final_path no longer exists on disk.
/// Called before renumbering to prevent repeated "No such file or directory" errors.
/// Returns the number of stale episodes removed, and removes none when
/// `media_dir` is missing or empty, nor any whose stored path is outside it
/// (#262). This only deletes DB records
/// for files already missing from disk — it never changes what Navidrome sees,
/// so it does not itself warrant a Navidrome scan.
///
/// Each removal writes a tombstone in the same transaction as the delete, so
/// ingestion will not treat the item as new on the next feed check. Issue #48:
/// this path is the second way into the download/delete loop, and unlike the
/// retention path it has no age component to filter on at ingest — a file that
/// goes missing (see #46) would otherwise be re-downloaded on every cycle.
pub async fn remove_stale_completed_episodes(
    pool: &PgPool,
    media_dir: &std::path::Path,
) -> Result<usize> {
    // #262: with the NAS unmounted every file looks missing, and this loop
    // would forget and tombstone every completed episode in one cycle.
    if let Some(reason) = media_dir_unavailable(media_dir).await {
        warn!(
            "skipping stale episode cleanup: {} (is the NAS mounted?)",
            reason
        );
        return Ok(0);
    }

    let episodes: Vec<PodcastEpisode> = sqlx::query_as(
        "SELECT * FROM podcast_episodes WHERE status = 'completed' AND final_path IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .context("failed to fetch completed episodes")?;

    let mut removed = 0usize;
    let mut outside = 0usize;
    let mut outside_example: Option<&str> = None;
    for episode in &episodes {
        let path = episode.final_path.as_deref().unwrap(); // safe: IS NOT NULL in query
        if !is_inside_media_dir(path, media_dir) {
            outside += 1;
            outside_example.get_or_insert(path);
            continue;
        }
        match tokio::fs::try_exists(path).await {
            Ok(true) => continue, // file exists, nothing to do
            Ok(false) => {}       // file missing — remove DB entry
            Err(e) => {
                warn!(
                    episode_id = episode.id,
                    path, "could not check episode file: {}", e
                );
                continue;
            }
        }
        info!(
            episode_id = episode.id,
            path, "removing stale episode: file no longer exists on disk"
        );

        // Tombstone and delete atomically. If these were separate statements a
        // crash in between would leave the row gone with no record that it had
        // been seen, which is exactly the re-ingestion loop this guards against.
        let mut tx = pool
            .begin()
            .await
            .context("failed to open transaction for stale episode removal")?;

        sqlx::query(
            r#"
            INSERT INTO podcast_episode_tombstones (feed_id, guid, reason, title)
            VALUES ($1, $2, 'stale_missing_file', $3)
            ON CONFLICT (feed_id, guid) DO UPDATE
                SET deleted_at = now(),
                    reason = EXCLUDED.reason
            "#,
        )
        .bind(episode.feed_id)
        .bind(&episode.guid)
        .bind(episode.title.as_deref())
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to tombstone stale episode {}", episode.id))?;

        sqlx::query("DELETE FROM podcast_episodes WHERE id = $1")
            .bind(episode.id)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to delete stale episode {}", episode.id))?;

        tx.commit()
            .await
            .with_context(|| format!("failed to commit removal of stale episode {}", episode.id))?;

        // Only after the commit: a deleted file cannot be rolled back. Once
        // the row is gone nothing else knows this sidecar had a parent (#72).
        remove_orphaned_sidecar(episode.id, path).await;

        removed += 1;
    }

    if let Some(example) = outside_example {
        // One line per cycle, not per row: after a NAS move every row is
        // outside, and this phase runs every 5 minutes.
        warn!(
            count = outside,
            example,
            media_dir = %media_dir.display(),
            "left completed episodes alone: stored path is outside the media folder"
        );
    }

    if removed > 0 {
        info!(count = removed, "removed stale completed episodes");
    }

    Ok(removed)
}

/// Whether a stored `final_path` lies inside `media_dir`. A path outside it
/// (the old mount after a NAS move) says nothing about whether the file is
/// gone, so the stale cleanup leaves that row alone (#262).
fn is_inside_media_dir(final_path: &str, media_dir: &std::path::Path) -> bool {
    let path = std::path::Path::new(final_path);
    path.starts_with(media_dir)
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

/// Why `media_dir` cannot be trusted to show which files are missing, or
/// `None` when it can (#262).
async fn media_dir_unavailable(media_dir: &std::path::Path) -> Option<String> {
    let not_a_folder = || format!("{} is not a folder", media_dir.display());
    match tokio::fs::metadata(media_dir).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Some(not_a_folder()),
        Err(e) => return Some(format!("{}: {}", not_a_folder(), e)),
    }
    let mut entries = match tokio::fs::read_dir(media_dir).await {
        Ok(entries) => entries,
        Err(e) => return Some(format!("could not read {}: {}", media_dir.display(), e)),
    };
    match entries.next_entry().await {
        Ok(Some(_)) => None,
        Ok(None) => Some(format!("{} is empty", media_dir.display())),
        Err(e) => Some(format!("could not read {}: {}", media_dir.display(), e)),
    }
}

/// Remove the `.lrc` sidecar of an episode whose audio file is gone. A
/// missing sidecar is the common case and not an error; any other failure is
/// logged and left for the housekeeping sweep.
async fn remove_orphaned_sidecar(episode_id: i32, final_path: &str) {
    let lrc_path = std::path::Path::new(final_path).with_extension("lrc");
    match tokio::fs::remove_file(&lrc_path).await {
        Ok(()) => info!(
            episode_id,
            path = %lrc_path.display(),
            "deleted lrc sidecar of stale episode"
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => warn!(
            episode_id,
            path = %lrc_path.display(),
            "failed to delete lrc sidecar of stale episode: {}",
            e
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_deleted_tombstone_reason_is_stable() {
        // Stored in podcast_episode_tombstones.reason and read by operators;
        // changing it orphans existing rows from any query that filters on it.
        assert_eq!(USER_DELETED_REASON, "user_deleted");
    }
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32, h: u32) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    /// Issue #48. Feed 3 ("The 7") retains 3 days. The 2026-09-24 item was
    /// deleted by retention at 16:01Z on 2026-09-27 and then re-ingested on
    /// the next feed check, because ingestion applied no age filter at all —
    /// it looped 9 times for that item and 143,337 times across all feeds.
    ///
    /// Ingest and retention must agree: if retention would delete an item on
    /// arrival, ingestion must not insert it in the first place.
    #[test]
    fn expired_item_is_not_re_ingested_after_cleanup_deletes_it() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 3,
            max_age_days: 3,
        };
        let published = at(2026, 9, 24, 0);

        // Retention's own predicate (pe.published_at < $3) selects it for deletion...
        assert!(
            published < policy.age_cutoff(now),
            "retention should delete this item, or the regression is not reproduced"
        );

        // ...so the ingest-side filter must reject the very same item.
        assert!(
            policy.is_expired_by_age(Some(published), now),
            "ingest must skip an item retention would immediately delete"
        );
    }

    /// The other half of the agreement: an item inside the window must still
    /// be ingested. A filter that rejects everything would pass the test above.
    #[test]
    fn item_inside_retention_window_is_still_ingested() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 3,
            max_age_days: 3,
        };
        let published = at(2026, 9, 25, 0);

        assert!(published >= policy.age_cutoff(now));
        assert!(!policy.is_expired_by_age(Some(published), now));
    }

    /// Mirrors SQL three-valued logic: `NULL < timestamptz` is NULL, not true,
    /// so retention never age-deletes an episode with no published_at. Ingest
    /// must not be stricter than retention here, or feeds whose items lack a
    /// pubDate would never be ingested at all.
    #[test]
    fn null_published_at_is_never_expired() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 3,
            max_age_days: 3,
        };

        assert!(!policy.is_expired_by_age(None, now));
    }

    /// The SQL comparison is strict (`<`), so an item exactly at the cutoff
    /// survives retention and must therefore survive the ingest filter too.
    #[test]
    fn item_exactly_at_cutoff_is_not_expired() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 10,
            max_age_days: 30,
        };
        let published = policy.age_cutoff(now);

        assert!(!policy.is_expired_by_age(Some(published), now));
    }

    /// The default 30-day / 10-episode policy still expires old back catalogue,
    /// which is the feed 19/20/27/29 case from the issue: feeds whose entire
    /// back catalogue predates the window were ingesting every single cycle
    /// while retaining nothing.
    #[test]
    fn default_policy_expires_old_back_catalogue() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 10,
            max_age_days: 30,
        };

        assert!(policy.is_expired_by_age(Some(at(2024, 11, 22, 0)), now));
    }

    /// Minimal `PodcastEpisode` for `cleanup_episode_files` tests. No `Default`
    /// impl exists on the model (it's always built by sqlx from a DB row), so
    /// this local builder fills every field with an inert value and lets the
    /// caller override the paths under test.
    fn test_episode(
        final_path: Option<&str>,
        staging_path: Option<&str>,
        original_path: Option<&str>,
    ) -> PodcastEpisode {
        PodcastEpisode {
            id: 1,
            feed_id: 1,
            guid: "guid-1".to_string(),
            title: Some("Test Episode".to_string()),
            description: None,
            audio_url: None,
            published_at: None,
            downloaded_at: None,
            duration_seconds: None,
            file_size_bytes: None,
            status: "completed".to_string(),
            staging_path: staging_path.map(str::to_string),
            final_path: final_path.map(str::to_string),
            navidrome_track_id: None,
            retry_count: 0,
            error_message: None,
            artwork_url: None,
            transcript_status: None,
            transcript_error: None,
            youtube_video_id: None,
            sponsorblock_status: None,
            sponsorblock_segments: None,
            original_path: original_path.map(str::to_string),
            processing_settings_hash: None,
            created_at: at(2026, 9, 27, 0),
            updated_at: at(2026, 9, 27, 0),
        }
    }

    /// Issue #61, defect 1. NFS `unlink` is not idempotent: a timed-out
    /// `remove_file` call can still have succeeded on the server. A fake
    /// `remove_file` that reports `ETIMEDOUT` while actually deleting the
    /// file reproduces that — the re-stat must see the file is gone and
    /// treat it as success, not as a failure to keep retrying forever.
    #[test]
    fn timed_out_remove_that_actually_succeeded_is_treated_as_removed() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("episode.mp3");
        std::fs::write(&final_path, b"episode bytes").unwrap();
        let final_path_str = final_path.to_string_lossy().into_owned();

        let episode = test_episode(Some(&final_path_str), None, None);

        let outcome = cleanup_episode_files(&episode, |path| {
            std::fs::remove_file(path).unwrap(); // actually removed...
            Err(std::io::Error::from_raw_os_error(60)) // ...but reports ETIMEDOUT
        });

        assert_eq!(outcome, FinalFileOutcome::Removed);
        assert!(!final_path.exists());
    }

    /// The other branch of the same re-stat: `remove_file` fails and the file
    /// really is still there. This must stay a real failure so the row is
    /// kept for retry, not silently treated as deleted.
    #[test]
    fn remove_failure_with_file_still_present_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("episode.mp3");
        std::fs::write(&final_path, b"episode bytes").unwrap();
        let final_path_str = final_path.to_string_lossy().into_owned();

        let episode = test_episode(Some(&final_path_str), None, None);

        let outcome = cleanup_episode_files(&episode, |_path| {
            Err(std::io::Error::from_raw_os_error(60)) // file left untouched
        });

        assert_eq!(outcome, FinalFileOutcome::Kept);
        assert!(
            final_path.exists(),
            "a real failure must not delete the file"
        );
    }

    /// `NotFound` returned by `remove_file` itself (not just the pre-check
    /// `metadata` call) must also count as success — the file can vanish
    /// between the `metadata` check and the `remove_file` call.
    #[test]
    fn not_found_from_remove_file_itself_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("episode.mp3");
        std::fs::write(&final_path, b"episode bytes").unwrap();
        let final_path_str = final_path.to_string_lossy().into_owned();

        let episode = test_episode(Some(&final_path_str), None, None);

        let outcome = cleanup_episode_files(&episode, |_path| {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        });

        assert_eq!(outcome, FinalFileOutcome::Removed);
    }

    /// Issue #61, defect 2. The sidecar, staging file and original file are
    /// independent resources: a final-file failure must not skip them. This
    /// was also one source of the orphaned `.lrc` files in #49.
    #[test]
    fn sidecar_staging_and_original_are_cleaned_up_despite_final_file_failure() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("episode.mp3");
        let sidecar_path = dir.path().join("episode.lrc");
        let staging_path = dir.path().join("staging.mp3");
        let original_path = dir.path().join("original.mp3");
        std::fs::write(&final_path, b"episode bytes").unwrap();
        std::fs::write(&sidecar_path, b"lyrics").unwrap();
        std::fs::write(&staging_path, b"staged bytes").unwrap();
        std::fs::write(&original_path, b"original bytes").unwrap();

        let episode = test_episode(
            Some(&final_path.to_string_lossy()),
            Some(&staging_path.to_string_lossy()),
            Some(&original_path.to_string_lossy()),
        );

        let outcome = cleanup_episode_files(&episode, |_path| {
            Err(std::io::Error::from_raw_os_error(60)) // final file left in place: Kept
        });

        assert_eq!(outcome, FinalFileOutcome::Kept);
        assert!(
            !sidecar_path.exists(),
            "sidecar must be cleaned up regardless of the final file's outcome"
        );
        assert!(
            !staging_path.exists(),
            "staging file must be cleaned up regardless of the final file's outcome"
        );
        assert!(
            !original_path.exists(),
            "original file must be cleaned up regardless of the final file's outcome"
        );
    }

    /// A staging-file delete failure must not prevent the original file's
    /// cleanup from running — each resource is independent of the others,
    /// not just independent of the final file.
    #[test]
    fn staging_delete_failure_does_not_block_original_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("episode.mp3");
        let original_path = dir.path().join("original.mp3");
        std::fs::write(&final_path, b"episode bytes").unwrap();
        std::fs::write(&original_path, b"original bytes").unwrap();

        // staging_path points at a file that doesn't exist as a *file* --
        // it's a directory, so remove_file on it fails with a real error
        // that isn't NotFound.
        let staging_dir = dir.path().join("staging-is-a-dir");
        std::fs::create_dir(&staging_dir).unwrap();

        let episode = test_episode(
            Some(&final_path.to_string_lossy()),
            Some(&staging_dir.to_string_lossy()),
            Some(&original_path.to_string_lossy()),
        );

        let outcome = cleanup_episode_files(&episode, |path| std::fs::remove_file(path));

        assert_eq!(outcome, FinalFileOutcome::Removed);
        assert!(!original_path.exists(), "original cleanup must still run");
    }

    /// No `final_path` recorded at all (e.g. an episode that never finished
    /// moving) must still be treated as removable, matching the pre-fix
    /// behavior of skipping straight to the DB delete.
    #[test]
    fn missing_final_path_is_removed() {
        let episode = test_episode(None, None, None);
        let outcome = cleanup_episode_files(&episode, |_path| {
            panic!("remove_file must not be called when there is no final_path")
        });
        assert_eq!(outcome, FinalFileOutcome::Removed);
    }

    #[tokio::test]
    async fn a_missing_media_dir_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let reason = media_dir_unavailable(&dir.path().join("Podcasts")).await;
        assert!(reason.unwrap().contains("not a folder"));
    }

    #[tokio::test]
    async fn an_empty_media_dir_is_unavailable() {
        // An unmounted NFS share leaves its mount point as an empty folder.
        let dir = tempfile::tempdir().unwrap();
        let reason = media_dir_unavailable(dir.path()).await;
        assert!(reason.unwrap().contains("is empty"));
    }

    #[tokio::test]
    async fn a_media_dir_that_is_a_file_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Podcasts");
        std::fs::write(&file, b"").unwrap();
        let reason = media_dir_unavailable(&file).await;
        assert!(reason.unwrap().contains("not a folder"));
    }

    #[tokio::test]
    async fn a_media_dir_with_contents_is_available() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Show")).unwrap();
        assert_eq!(media_dir_unavailable(dir.path()).await, None);
    }

    const MEDIA: &str = "/srv/media/Podcasts";

    #[test]
    fn a_path_inside_the_media_dir_is_inside() {
        assert!(is_inside_media_dir(
            "/srv/media/Podcasts/Show/e.mp3",
            std::path::Path::new(MEDIA)
        ));
    }

    #[test]
    fn a_path_under_the_old_mount_is_outside() {
        assert!(!is_inside_media_dir(
            "/mnt/old-nas/Media/Podcasts/Show/e.mp3",
            std::path::Path::new(MEDIA)
        ));
    }

    #[test]
    fn a_sibling_folder_sharing_the_name_prefix_is_outside() {
        assert!(!is_inside_media_dir(
            "/srv/media/Podcasts2/Show/e.mp3",
            std::path::Path::new(MEDIA)
        ));
    }

    #[test]
    fn a_path_that_climbs_out_with_dot_dot_is_outside() {
        assert!(!is_inside_media_dir(
            "/srv/media/Podcasts/../Music/e.mp3",
            std::path::Path::new(MEDIA)
        ));
    }

    #[test]
    fn a_relative_path_is_outside() {
        assert!(!is_inside_media_dir(
            "Show/e.mp3",
            std::path::Path::new(MEDIA)
        ));
    }
}
