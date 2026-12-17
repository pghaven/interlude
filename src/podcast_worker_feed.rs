#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tracing::{debug, error, info, warn};

use crate::common::config::Config;
use crate::podcast_download_models::{EpisodeMetadata, PodcastFeed};
use crate::podcast_feed_parser;
use crate::podcast_worker_cleanup::RetentionPolicy;

/// Feeds due for a refresh, least recently checked first. A feed being
/// removed (#261) is never due.
pub async fn feeds_due(pool: &PgPool) -> Result<Vec<PodcastFeed>> {
    sqlx::query_as::<_, PodcastFeed>(
        r#"
        SELECT *
        FROM podcast_feeds
        WHERE remove_requested_at IS NULL
          AND (last_checked_at IS NULL
               OR last_checked_at + (check_interval_minutes || ' minutes')::interval < NOW())
        ORDER BY last_checked_at NULLS FIRST
        "#,
    )
    .fetch_all(pool)
    .await
    .context("Failed to query feeds due for checking")
}

/// Check all feeds that are due for refresh
pub async fn check_feeds(pool: &PgPool, config: &Config) -> Result<()> {
    let feeds = feeds_due(pool).await?;

    if feeds.is_empty() {
        debug!("No feeds due for checking");
        return Ok(());
    }

    info!("Checking {} feed(s)", feeds.len());

    let mut total_new = 0usize;
    let mut total_skipped = 0usize;

    for feed in feeds {
        match check_single_feed(pool, config, &feed).await {
            Ok((new_count, skipped_expired)) => {
                info!(
                    "Feed '{}' (id={}) checked successfully: {} new episode(s)",
                    feed.title.as_deref().unwrap_or("Unknown"),
                    feed.id,
                    new_count
                );
                total_new += new_count;
                total_skipped += skipped_expired;
            }
            Err(e) => {
                error!(
                    "Failed to check feed '{}' (id={}): {:#}",
                    feed.title.as_deref().unwrap_or("Unknown"),
                    feed.id,
                    e
                );

                // Update retry_count and last_error
                let retry_count = feed.retry_count + 1;
                let error_message = format!("{:#}", e);

                if let Err(update_err) = sqlx::query(
                    r#"
                    UPDATE podcast_feeds
                    SET retry_count = $1,
                        last_error = $2,
                        updated_at = NOW()
                    WHERE id = $3
                    "#,
                )
                .bind(retry_count)
                .bind(&error_message)
                .bind(feed.id)
                .execute(pool)
                .await
                {
                    error!(
                        "Failed to update error state for feed {}: {:#}",
                        feed.id, update_err
                    );
                }
            }
        }
    }

    if let Some(summary) = check_feeds_summary(total_new, total_skipped) {
        info!("{}", summary);
    }

    Ok(())
}

/// One-line, cycle-level summary of what `check_feeds` did, logged at INFO.
/// Returns `None` when nothing was skipped, so a normal cycle adds no noise.
///
/// The per-feed skip count from `episodes_to_ingest` previously only reached
/// `debug!`, which never surfaces at the worker's default INFO level (see
/// issue #57) — the only evidence the #48 age filter was doing anything was
/// the *absence* of re-ingested episodes, indistinguishable from ingestion
/// silently failing.
fn check_feeds_summary(total_new: usize, total_skipped: usize) -> Option<String> {
    if total_skipped == 0 {
        return None;
    }
    Some(format!(
        "check_feeds: {} new episode(s), {} skipped (older than retention window)",
        total_new, total_skipped
    ))
}

/// Check a single feed for new episodes.
/// Returns (new_count, skipped_expired), so the caller can aggregate a
/// cycle-level summary across all feeds — see `check_feeds_summary`.
async fn check_single_feed(
    pool: &PgPool,
    config: &Config,
    feed: &PodcastFeed,
) -> Result<(usize, usize)> {
    debug!("Fetching RSS feed from: {}", feed.rss_url);

    // Fetch RSS feed XML with timeout; SafeClient refuses the home network (#33, #42).
    let client = crate::common::safe_fetch::SafeClient::new(config, |b| {
        b.timeout(std::time::Duration::from_secs(
            config.podcast_config.feed_fetch_timeout_seconds,
        ))
        .user_agent(&config.http_user_agent)
    })
    .context("Failed to build HTTP client")?;

    let response = client
        .get(&feed.rss_url)?
        .send()
        .await
        .context("Failed to fetch RSS feed")?;

    if !response.status().is_success() {
        anyhow::bail!("HTTP error: {}", response.status());
    }

    let xml = response
        .text()
        .await
        .context("Failed to read RSS feed body")?;

    // Parse episodes
    let episodes = podcast_feed_parser::parse_episodes(&xml).context("Failed to parse RSS feed")?;

    debug!("Parsed {} episode(s) from feed", episodes.len());

    // Insert new episodes: the most recent N (per-feed override or global
    // config), minus anything the retention phase would delete on sight.
    let policy = RetentionPolicy::for_feed(pool, config, feed.id).await?;
    let (episodes, skipped_expired) = episodes_to_ingest(&episodes, &policy, Utc::now());

    if skipped_expired > 0 {
        debug!(
            "Skipped {} episode(s) from feed {} older than the {}-day retention window",
            skipped_expired, feed.id, policy.max_age_days
        );
    }

    let mut new_count = 0;
    for episode in episodes {
        match insert_episode(pool, feed.id, episode, feed.sponsorblock_enabled).await {
            Ok(true) => {
                new_count += 1;
                debug!("New episode: {} (guid={})", episode.title, episode.guid);
            }
            Ok(false) => {
                // Episode already exists
            }
            Err(e) => {
                warn!(
                    "Failed to insert episode '{}' (guid={}): {:#}",
                    episode.title, episode.guid, e
                );
            }
        }
    }

    // Update feed metadata if available (optional enhancement)
    if let Ok(feed_metadata) = podcast_feed_parser::parse_feed_metadata(&xml) {
        let _ = sqlx::query(
            r#"
            UPDATE podcast_feeds
            SET title = COALESCE($1, title),
                publisher = COALESCE($2, publisher),
                description = COALESCE($3, description),
                artwork_url = COALESCE($4, artwork_url)
            WHERE id = $5
            "#,
        )
        .bind(&feed_metadata.title)
        .bind(&feed_metadata.publisher)
        .bind(feed_metadata.description.as_deref())
        .bind(feed_metadata.artwork_url.as_deref())
        .bind(feed.id)
        .execute(pool)
        .await;
    }

    // Update feed's last_checked_at and clear retry_count/last_error
    sqlx::query(
        r#"
        UPDATE podcast_feeds
        SET last_checked_at = NOW(),
            retry_count = 0,
            last_error = NULL,
            updated_at = NOW()
        WHERE id = $1
        "#,
    )
    .bind(feed.id)
    .execute(pool)
    .await
    .context("Failed to update feed check timestamp")?;

    Ok((new_count, skipped_expired))
}

/// Decide which parsed RSS items to ingest for a feed.
///
/// Two stages, in this order:
///
/// 1. Take the first `policy.max_episodes` items in RSS **document** order.
///    This is the pre-existing behaviour and is deliberately unchanged — the
///    window is applied before the age filter so that dropping an expired item
///    does not pull a deeper item forward into the window.
/// 2. Drop anything retention would immediately delete by age, using
///    `RetentionPolicy::is_expired_by_age` — the same expression the retention
///    phase binds to `pe.published_at < $3`.
///
/// Returns the items to insert plus the number skipped as expired, so the
/// caller can log the two separately.
///
/// Issue #48: without stage 2, an item older than the feed's age limit was
/// ingested, downloaded, tagged, moved to the NAS, transcribed and renumbered,
/// then deleted by the retention phase at the end of the same worker cycle —
/// and ingested again on the next feed check, indefinitely.
fn episodes_to_ingest<'a>(
    episodes: &'a [EpisodeMetadata],
    policy: &RetentionPolicy,
    now: DateTime<Utc>,
) -> (Vec<&'a EpisodeMetadata>, usize) {
    let mut to_ingest = Vec::new();
    let mut skipped_expired = 0usize;

    for episode in episodes.iter().take(policy.max_episodes.max(0) as usize) {
        if policy.is_expired_by_age(episode.published_at, now) {
            skipped_expired += 1;
        } else {
            to_ingest.push(episode);
        }
    }

    (to_ingest, skipped_expired)
}

/// Insert a new episode into the database
/// Returns true if inserted, false if already exists
async fn insert_episode(
    pool: &PgPool,
    feed_id: i32,
    ep: &EpisodeMetadata,
    sponsorblock_enabled: bool,
) -> Result<bool> {
    let youtube_id = extract_youtube_id(&ep.audio_url)
        .or_else(|| ep.description.as_deref().and_then(extract_youtube_id));

    let sb_status: Option<&str> = if sponsorblock_enabled {
        Some("pending")
    } else {
        None
    };

    // The WHERE NOT EXISTS clause is the tombstone backstop (issue #48): once
    // remove_stale_completed_episodes() has deleted a row, ON CONFLICT has
    // nothing left to conflict with, so the tombstone is what remembers that
    // this item was already seen.
    let result = sqlx::query(
        r#"
        INSERT INTO podcast_episodes (
            feed_id,
            guid,
            title,
            description,
            audio_url,
            published_at,
            duration_seconds,
            artwork_url,
            status,
            youtube_video_id,
            sponsorblock_status
        )
        SELECT $1, $2, $3, $4, $5, $6, $7, $8, 'pending', $9, $10
        WHERE NOT EXISTS (
            SELECT 1 FROM podcast_episode_tombstones t
            WHERE t.feed_id = $1 AND t.guid = $2
        )
        ON CONFLICT (feed_id, guid) DO NOTHING
        "#,
    )
    .bind(feed_id)
    .bind(&ep.guid)
    .bind(&ep.title)
    .bind(ep.description.as_deref())
    .bind(&ep.audio_url)
    .bind(ep.published_at)
    .bind(ep.duration_seconds)
    .bind(ep.artwork_url.as_deref())
    .bind(youtube_id.as_deref())
    .bind(sb_status)
    .execute(pool)
    .await
    .context("Failed to insert episode")?;

    Ok(result.rows_affected() > 0)
}

/// Extract a YouTube video ID from any text containing a YouTube URL.
/// Handles youtube.com/watch?v=ID, youtu.be/ID, youtube.com/embed/ID.
pub fn extract_youtube_id(text: &str) -> Option<String> {
    // Pattern: youtube.com/watch?v=ID or youtube.com/watch?...&v=ID
    if let Some(pos) = text.find("youtube.com/watch") {
        let after = &text[pos..];
        if let Some(v_pos) = after.find("v=") {
            let id_start = v_pos + 2;
            let id_str = &after[id_start..];
            let id: String = id_str
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if id.len() >= 8 {
                return Some(id);
            }
        }
    }
    // Pattern: youtu.be/ID
    if let Some(pos) = text.find("youtu.be/") {
        let id_start = pos + 9;
        let id_str = &text[id_start..];
        let id: String = id_str
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() >= 8 {
            return Some(id);
        }
    }
    // Pattern: youtube.com/embed/ID
    if let Some(pos) = text.find("youtube.com/embed/") {
        let id_start = pos + 18;
        let id_str = &text[id_start..];
        let id: String = id_str
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if id.len() >= 8 {
            return Some(id);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(y: i32, m: u32, d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, 0, 0).unwrap()
    }

    fn item(guid: &str, published_at: Option<DateTime<Utc>>) -> EpisodeMetadata {
        EpisodeMetadata {
            guid: guid.to_string(),
            title: format!("episode {}", guid),
            description: None,
            audio_url: format!("https://example.invalid/{}.mp3", guid),
            published_at,
            duration_seconds: None,
            artwork_url: None,
        }
    }

    /// Issue #48, the loop itself. Feed 3 ("The 7") keeps 3 episodes / 3 days.
    /// The 2026-09-24 item was deleted by retention at 16:01Z on 2026-09-27 and
    /// re-ingested on the next feed check, because ingestion applied no age
    /// filter — 9 download/delete cycles for this one item.
    ///
    /// Once cleanup has deleted it there is no row left to conflict with, so
    /// `ON CONFLICT (feed_id, guid) DO NOTHING` cannot stop the re-insert.
    /// Ingestion must therefore reject the item on age, before it is inserted.
    #[test]
    fn expired_item_is_not_re_ingested_after_cleanup_deletes_it() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 3,
            max_age_days: 3,
        };

        let feed_items = vec![
            item("fresh", Some(at(2026, 9, 25, 0))),
            item("expired", Some(at(2026, 9, 24, 0))),
        ];

        let (to_ingest, skipped) = episodes_to_ingest(&feed_items, &policy, now);

        let guids: Vec<&str> = to_ingest.iter().map(|e| e.guid.as_str()).collect();
        assert_eq!(
            guids,
            vec!["fresh"],
            "the expired item must not be ingested"
        );
        assert_eq!(skipped, 1);
    }

    /// The episode window is applied in document order *before* the age filter,
    /// so dropping an expired item must not pull a deeper item into the window.
    /// Without this ordering, filtering would change which episodes a feed gets
    /// rather than only removing the ones retention rejects.
    #[test]
    fn age_filter_does_not_pull_deeper_items_into_the_window() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 2,
            max_age_days: 3,
        };

        let feed_items = vec![
            item("first", Some(at(2026, 9, 26, 0))),
            item("second-expired", Some(at(2026, 9, 20, 0))),
            item("third", Some(at(2026, 9, 27, 0))),
        ];

        let (to_ingest, skipped) = episodes_to_ingest(&feed_items, &policy, now);

        let guids: Vec<&str> = to_ingest.iter().map(|e| e.guid.as_str()).collect();
        assert_eq!(
            guids,
            vec!["first"],
            "third is outside the window and stays out"
        );
        assert_eq!(skipped, 1);
    }

    /// Feeds 20 and 29 from the issue: an entire back catalogue older than the
    /// window. These retained nothing at all yet were ingested every cycle.
    #[test]
    fn feed_whose_whole_catalogue_is_expired_ingests_nothing() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 10,
            max_age_days: 30,
        };

        let feed_items = vec![
            item("nov-2024-a", Some(at(2024, 11, 22, 0))),
            item("nov-2024-b", Some(at(2024, 11, 23, 0))),
        ];

        let (to_ingest, skipped) = episodes_to_ingest(&feed_items, &policy, now);

        assert!(to_ingest.is_empty());
        assert_eq!(skipped, 2);
    }

    /// An item with no pubDate is never age-deleted by retention, so ingestion
    /// must not filter it out either.
    #[test]
    fn item_without_published_at_is_still_ingested() {
        let now = at(2026, 9, 27, 16);
        let policy = RetentionPolicy {
            max_episodes: 10,
            max_age_days: 30,
        };

        let feed_items = vec![item("no-pubdate", None)];

        let (to_ingest, skipped) = episodes_to_ingest(&feed_items, &policy, now);

        assert_eq!(to_ingest.len(), 1);
        assert_eq!(skipped, 0);
    }

    #[test]
    fn test_extract_youtube_id_watch_url() {
        assert_eq!(
            extract_youtube_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
    }

    #[test]
    fn test_extract_youtube_id_short_url() {
        assert_eq!(
            extract_youtube_id("https://youtu.be/dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
    }

    #[test]
    fn test_extract_youtube_id_embed_url() {
        assert_eq!(
            extract_youtube_id("https://www.youtube.com/embed/dQw4w9WgXcQ"),
            Some("dQw4w9WgXcQ".to_string())
        );
    }

    #[test]
    fn test_extract_youtube_id_in_html_text() {
        let text = r#"<p>Watch on <a href="https://youtu.be/abc123XYZ89">YouTube</a></p>"#;
        assert_eq!(extract_youtube_id(text), Some("abc123XYZ89".to_string()));
    }

    #[test]
    fn test_extract_youtube_id_no_url() {
        assert_eq!(extract_youtube_id("No YouTube link here"), None);
    }

    #[test]
    fn test_extract_youtube_id_watch_with_extra_params() {
        assert_eq!(
            extract_youtube_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s"),
            Some("dQw4w9WgXcQ".to_string())
        );
    }

    /// Issue #57. The per-feed skip count only ever reached `debug!`, which
    /// never surfaces at the worker's default INFO level, so the age filter
    /// from #48/PR #50 was invisible in production. A cycle with nothing
    /// skipped must stay quiet — this is the "don't add noise" half.
    #[test]
    fn check_feeds_summary_is_none_when_nothing_skipped() {
        assert_eq!(check_feeds_summary(3, 0), None);
        assert_eq!(check_feeds_summary(0, 0), None);
    }

    /// The other half: any nonzero skip count across the cycle must produce
    /// a line at INFO with the count, so "filter working" and "ingestion
    /// broken" are distinguishable from the log alone.
    #[test]
    fn check_feeds_summary_reports_skipped_count() {
        let msg = check_feeds_summary(0, 7).expect("nonzero skip count must produce a line");
        assert!(
            msg.contains('7'),
            "summary must include the skip count: {}",
            msg
        );
    }

    #[test]
    fn check_feeds_summary_reports_new_count_alongside_skipped() {
        let msg = check_feeds_summary(2, 7).expect("nonzero skip count must produce a line");
        assert!(
            msg.contains('2') && msg.contains('7'),
            "summary must include both the new and skipped counts: {}",
            msg
        );
    }
}
