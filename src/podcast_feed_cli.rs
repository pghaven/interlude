use anyhow::{Context, Result};
use sqlx::PgPool;

use crate::common::config::Config;
use crate::podcast_download_models::{EpisodeMetadata, FeedMetadata, PodcastEpisode, PodcastFeed};
use crate::podcast_feed_parser;

fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}…", &s[..max_len.saturating_sub(1)])
    }
}

/// Shown when adding a feed whose earlier removal has not finished (#261).
pub const FEED_BEING_REMOVED: &str =
    "this feed is still being removed; add it again once the worker has finished (within about ten minutes)";

/// Bounds on a feed's settings, the same for the web and the CLI (#34): out-of-range
/// values as validation messages. `None` means "not set" and always passes.
pub fn feed_setting_errors(
    max_episodes: Option<i32>,
    max_age_days: Option<i32>,
    check_interval: Option<i32>,
) -> Vec<String> {
    let mut errs = Vec::new();
    if max_episodes.is_some_and(|n| !(1..=1000).contains(&n)) {
        errs.push("max_episodes_override: must be 1-1000".to_string());
    }
    if max_age_days.is_some_and(|n| !(1..=3650).contains(&n)) {
        errs.push("max_age_days_override: must be 1-3650".to_string());
    }
    if check_interval.is_some_and(|n| !(5..=10080).contains(&n)) {
        errs.push("check_interval_minutes: must be 5-10080".to_string());
    }
    errs
}

/// Add a new podcast feed subscription
#[allow(clippy::too_many_arguments)]
pub async fn handle_add(
    pool: &PgPool,
    config: &Config,
    rss_url: String,
    speed: Option<f32>,
    silence_removal: bool,
    transcription: bool,
    max_episodes: Option<i32>,
    max_age_days: Option<i32>,
    check_interval_minutes: Option<i32>,
    sponsorblock: bool,
    sponsorblock_categories: Option<Vec<String>>,
    youtube_channel_url: Option<String>,
) -> Result<()> {
    let errs = feed_setting_errors(max_episodes, max_age_days, check_interval_minutes);
    if !errs.is_empty() {
        anyhow::bail!("{}", errs.join("; "));
    }
    if let Some(s) = speed {
        crate::podcast_worker_audio::validate_speed(s).context("Invalid playback speed")?;
    }
    if crate::podcast_feed_removal::is_being_removed(pool, &rss_url).await? {
        anyhow::bail!("{FEED_BEING_REMOVED}");
    }

    // Fetch RSS feed with timeout; SafeClient refuses the home network (#33, #42).
    let client = crate::common::safe_fetch::SafeClient::new(config, |b| {
        b.timeout(std::time::Duration::from_secs(
            config.podcast_config.feed_fetch_timeout_seconds,
        ))
    })?;

    let response = client
        .get(&rss_url)?
        .send()
        .await
        .context("Failed to fetch RSS feed")?;

    let xml = response
        .text()
        .await
        .context("Failed to read RSS feed response")?;

    // Parse feed metadata
    let metadata: FeedMetadata =
        podcast_feed_parser::parse_feed_metadata(&xml).context("Failed to parse feed metadata")?;

    // Insert feed into database
    let feed_id: i32 = sqlx::query_scalar(
        r#"
        INSERT INTO podcast_feeds (
            rss_url,
            title,
            publisher,
            description,
            artwork_url,
            check_interval_minutes,
            playback_speed,
            silence_removal_enabled,
            transcription_enabled,
            max_episodes_override,
            max_age_days_override,
            sponsorblock_enabled,
            sponsorblock_categories,
            youtube_channel_url
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
        RETURNING id
        "#,
    )
    .bind(&rss_url)
    .bind(&metadata.title)
    .bind(&metadata.publisher)
    .bind(&metadata.description)
    .bind(&metadata.artwork_url)
    .bind(check_interval_minutes.unwrap_or(config.podcast_config.check_interval_minutes as i32))
    .bind(speed)
    .bind(silence_removal)
    .bind(transcription)
    .bind(max_episodes)
    .bind(max_age_days)
    .bind(sponsorblock)
    .bind(sponsorblock_categories.unwrap_or_else(|| vec!["sponsor".to_string()]))
    .bind(youtube_channel_url.as_deref())
    .fetch_one(pool)
    .await
    .context("Failed to insert podcast feed")?;

    // Parse episodes from feed
    let episodes: Vec<EpisodeMetadata> =
        podcast_feed_parser::parse_episodes(&xml).context("Failed to parse episodes")?;

    // Insert recent episodes (up to --max-episodes arg, else global default)
    let max_eps = max_episodes.unwrap_or(config.podcast_config.max_episodes_per_feed) as usize;
    let recent_episodes: Vec<&EpisodeMetadata> = episodes.iter().take(max_eps).collect();

    let mut inserted_count = 0;
    for episode in recent_episodes {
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
                status
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'pending')
            ON CONFLICT (feed_id, guid) DO NOTHING
            "#,
        )
        .bind(feed_id)
        .bind(&episode.guid)
        .bind(&episode.title)
        .bind(&episode.description)
        .bind(&episode.audio_url)
        .bind(episode.published_at)
        .bind(episode.duration_seconds)
        .bind(episode.artwork_url.as_deref())
        .execute(pool)
        .await?;

        if result.rows_affected() > 0 {
            inserted_count += 1;
        }
    }

    println!("Successfully added podcast feed:");
    println!("  ID: {}", feed_id);
    println!("  Title: {}", metadata.title);
    println!("  Publisher: {}", metadata.publisher);
    println!("  Episodes added: {}", inserted_count);

    Ok(())
}

/// Edit per-feed settings
#[allow(clippy::too_many_arguments)]
pub async fn handle_edit(
    pool: &PgPool,
    id: i32,
    speed: Option<Option<f32>>,
    silence_removal: Option<bool>,
    transcription: Option<bool>,
    max_episodes: Option<Option<i32>>,
    max_age_days: Option<Option<i32>>,
    check_interval: Option<i32>,
    sponsorblock: Option<bool>,
    sponsorblock_categories: Option<Vec<String>>,
    youtube_channel_url: Option<Option<String>>,
) -> Result<()> {
    let errs = feed_setting_errors(
        max_episodes.flatten(),
        max_age_days.flatten(),
        check_interval,
    );
    if !errs.is_empty() {
        anyhow::bail!("{}", errs.join("; "));
    }
    let feed: PodcastFeed = sqlx::query_as("SELECT * FROM podcast_feeds WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .with_context(|| format!("Feed #{} not found", id))?;

    if let Some(Some(s)) = speed {
        crate::podcast_worker_audio::validate_speed(s).context("Invalid playback speed")?;
    }

    let new_speed = speed.unwrap_or(feed.playback_speed);
    let new_silence = silence_removal.unwrap_or(feed.silence_removal_enabled);
    let new_transcription = transcription.unwrap_or(feed.transcription_enabled);
    let new_max_eps = max_episodes.unwrap_or(feed.max_episodes_override);
    let new_max_age = max_age_days.unwrap_or(feed.max_age_days_override);
    let new_check_interval = check_interval.unwrap_or(feed.check_interval_minutes);
    let new_sponsorblock = sponsorblock.unwrap_or(feed.sponsorblock_enabled);
    let new_sb_categories = sponsorblock_categories.unwrap_or(feed.sponsorblock_categories.clone());
    let new_youtube_url: Option<String> = match youtube_channel_url {
        Some(v) => v,
        None => feed.youtube_channel_url.clone(),
    };

    sqlx::query(
        r#"UPDATE podcast_feeds
           SET playback_speed = $1,
               silence_removal_enabled = $2,
               transcription_enabled = $3,
               max_episodes_override = $4,
               max_age_days_override = $5,
               check_interval_minutes = $6,
               sponsorblock_enabled = $7,
               sponsorblock_categories = $8,
               youtube_channel_url = $9,
               updated_at = NOW()
           WHERE id = $10"#,
    )
    .bind(new_speed)
    .bind(new_silence)
    .bind(new_transcription)
    .bind(new_max_eps)
    .bind(new_max_age)
    .bind(new_check_interval)
    .bind(new_sponsorblock)
    .bind(&new_sb_categories)
    .bind(new_youtube_url.as_deref())
    .bind(id)
    .execute(pool)
    .await?;

    // Compute new hash and auto-queue stale episodes
    let updated_feed: PodcastFeed = sqlx::query_as("SELECT * FROM podcast_feeds WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?;

    let new_hash = crate::podcast_worker_processing::compute_processing_hash(
        updated_feed.playback_speed,
        updated_feed.silence_removal_enabled,
        updated_feed.sponsorblock_enabled,
        &updated_feed.sponsorblock_categories,
    );

    let queued = sqlx::query(
        r#"UPDATE podcast_episodes
           SET status = 'reprocessing', updated_at = NOW()
           WHERE feed_id = $1
             AND status = 'completed'
             AND original_path IS NOT NULL
             AND processing_settings_hash IS NOT NULL
             AND processing_settings_hash != $2"#,
    )
    .bind(id)
    .bind(&new_hash)
    .execute(pool)
    .await?
    .rows_affected();

    if queued > 0 {
        println!(
            "{} episode(s) queued for reprocessing due to changed audio settings.",
            queued
        );
    }

    let no_original: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM podcast_episodes WHERE feed_id = $1 AND status = 'completed' AND original_path IS NULL",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    if no_original > 0 {
        println!(
            "  Note: {} completed episode(s) cannot be reprocessed (downloaded before PODCAST_ORIGINALS_DIR was configured).",
            no_original
        );
    }

    println!(
        "Updated feed #{}: {} (speed={}, silence={}, transcription={}, max_eps={:?}, max_age={:?}, check={}min, sponsorblock={}, sb_categories={:?}, youtube_url={:?})",
        id,
        feed.title.as_deref().unwrap_or(&feed.rss_url),
        new_speed.map_or("off".to_string(), |s| format!("{:.2}x", s)),
        new_silence,
        new_transcription,
        new_max_eps,
        new_max_age,
        new_check_interval,
        new_sponsorblock,
        new_sb_categories,
        new_youtube_url,
    );

    Ok(())
}

/// List all subscribed podcast feeds
pub async fn handle_list(pool: &PgPool) -> Result<()> {
    // Query all feeds
    let feeds: Vec<PodcastFeed> = sqlx::query_as("SELECT * FROM podcast_feeds ORDER BY id ASC")
        .fetch_all(pool)
        .await?;

    if feeds.is_empty() {
        println!("No podcast feeds subscribed.");
        return Ok(());
    }

    // Print header
    println!(
        "{:>4}  {:30}  {:20}  {:10}  {:19}  {:>6}  {:>6}  {:>15}  {:>5}  {:>7}",
        "ID",
        "TITLE",
        "PUBLISHER",
        "STATUS",
        "LAST CHECKED",
        "EPIS",
        "SPEED",
        "RETENTION",
        "TRANS",
        "CHECK"
    );
    println!("{}", "-".repeat(149));

    // For each feed, query episode counts
    for feed in feeds {
        let episode_counts: Vec<(String, i64)> = sqlx::query_as(
            r#"
            SELECT status, COUNT(*) as count
            FROM podcast_episodes
            WHERE feed_id = $1
            GROUP BY status
            "#,
        )
        .bind(feed.id)
        .fetch_all(pool)
        .await?;

        // Build episode count string (P/D/C/F = Pending/Downloading/Completed/Failed)
        let mut pending = 0i64;
        let mut downloading = 0i64;
        let mut completed = 0i64;
        let mut failed = 0i64;
        let mut reprocessing = 0i64;

        for (status, count) in episode_counts {
            match status.as_str() {
                "pending" => pending = count,
                "downloading" => downloading = count,
                "staged" => completed += count,
                "completed" => completed += count,
                "failed" => failed = count,
                "reprocessing" => reprocessing = count,
                _ => {}
            }
        }

        let episodes_str = if reprocessing > 0 {
            format!(
                "{}/{}/{}/{}/R:{}",
                pending, downloading, completed, failed, reprocessing
            )
        } else {
            format!("{}/{}/{}/{}", pending, downloading, completed, failed)
        };

        // Truncate title and publisher if too long
        let title = truncate(feed.title.as_deref().unwrap_or("(no title)"), 30);
        let publisher = truncate(feed.publisher.as_deref().unwrap_or("(unknown)"), 20);

        // Determine status
        let status = if feed.last_error.is_some() {
            "ERROR"
        } else if feed.last_checked_at.is_some() {
            "OK"
        } else {
            "NEW"
        };

        // Format last checked
        let last_checked = feed
            .last_checked_at
            .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_else(|| "never".to_string());

        let speed_str = feed
            .playback_speed
            .map_or("—".to_string(), |s| format!("{:.2}x", s));

        let retention_str = match (feed.max_episodes_override, feed.max_age_days_override) {
            (None, None) => "← global".to_string(),
            (Some(e), None) => format!("{}ep / global", e),
            (None, Some(d)) => format!("global / {}d", d),
            (Some(e), Some(d)) => format!("{}ep / {}d", e, d),
        };

        let trans_str = if feed.transcription_enabled {
            "yes"
        } else {
            "-"
        };
        let check_str = format!("{}min", feed.check_interval_minutes);

        println!(
            "{:>4}  {:30}  {:20}  {:10}  {:19}  {:>6}  {:>6}  {:>15}  {:>5}  {:>7}",
            feed.id,
            title,
            publisher,
            status,
            last_checked,
            episodes_str,
            speed_str,
            retention_str,
            trans_str,
            check_str
        );
    }

    Ok(())
}

/// Remove a podcast feed subscription (#261). Without `confirm` it only says
/// what would be deleted. With it, it asks the worker to delete the feed's
/// episodes (files, transcripts, Navidrome records) and then the feed; this
/// process never touches the NAS itself.
pub async fn handle_remove(pool: &PgPool, id: i32, confirm: bool) -> Result<()> {
    let Some(preview) = crate::podcast_feed_removal::removal_preview(pool, id).await? else {
        println!("Feed ID {} not found.", id);
        return Ok(());
    };
    let title = preview.title.as_deref().unwrap_or("(no title)");

    if !confirm {
        println!("Removing feed {} ({}) would delete:", id, title);
        println!(
            "  {} episode(s), {} with a file on the NAS, and their transcripts and Navidrome records",
            preview.episodes, preview.files
        );
        println!("This can't be undone. Re-run with --confirm to remove it.");
        return Ok(());
    }

    match crate::podcast_feed_removal::request_removal(pool, id).await? {
        None => println!("Feed ID {} not found.", id),
        Some(summary) => {
            println!("Removal requested for feed {} ({}).", id, title);
            println!(
                "The worker deletes its {} episode(s) within the next two cycles, then the feed.",
                summary.episodes
            );
        }
    }
    Ok(())
}

/// Bytes held by staged and completed episodes, or `None` when there are none.
/// SUM of a BIGINT is NUMERIC in Postgres, hence the cast back for an i64.
pub async fn stored_bytes(pool: &PgPool) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        r#"
        SELECT SUM(file_size_bytes)::BIGINT
        FROM podcast_episodes
        WHERE status IN ('staged', 'completed')
        "#,
    )
    .fetch_one(pool)
    .await
}

/// Show download manager status
pub async fn handle_status(pool: &PgPool) -> Result<()> {
    // Query feed count
    let feed_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM podcast_feeds")
        .fetch_one(pool)
        .await?;

    // Query episode counts by status
    let episode_counts: Vec<(String, i64)> = sqlx::query_as(
        r#"
        SELECT status, COUNT(*) as count
        FROM podcast_episodes
        GROUP BY status
        ORDER BY status
        "#,
    )
    .fetch_all(pool)
    .await?;

    let disk_usage = stored_bytes(pool).await?;

    // Query recent errors (last 5)
    let recent_errors: Vec<PodcastEpisode> = sqlx::query_as(
        r#"
        SELECT *
        FROM podcast_episodes
        WHERE status = 'failed' AND error_message IS NOT NULL
        ORDER BY created_at DESC
        LIMIT 5
        "#,
    )
    .fetch_all(pool)
    .await?;

    // Print status report
    println!("Podcast Download Manager Status");
    println!("{}", "=".repeat(50));
    println!();

    println!("Feeds:");
    println!("  Total subscriptions: {}", feed_count);
    println!();

    println!("Episodes:");
    let mut total_episodes = 0i64;
    for (status, count) in &episode_counts {
        println!("  {}: {}", status, count);
        total_episodes += count;
    }
    println!("  Total: {}", total_episodes);
    println!();

    println!("Storage:");
    let disk_usage_mb = disk_usage.unwrap_or(0) as f64 / 1_048_576.0;
    println!("  Downloaded: {:.2} MB", disk_usage_mb);
    println!();

    if !recent_errors.is_empty() {
        println!("Recent Errors (last 5):");
        for (i, episode) in recent_errors.iter().enumerate() {
            println!(
                "  {}. {} - {}",
                i + 1,
                episode.title.as_deref().unwrap_or("(no title)"),
                episode.error_message.as_deref().unwrap_or("unknown error")
            );
        }
    } else {
        println!("Recent Errors: None");
    }

    Ok(())
}

pub async fn handle_cleanup(
    pool: &PgPool,
    config: &Config,
    feed_id: Option<i32>,
    dry_run: bool,
) -> Result<()> {
    use chrono::{Duration, Utc};

    let feed_ids: Vec<i32> = if let Some(id) = feed_id {
        vec![id]
    } else {
        sqlx::query_scalar("SELECT id FROM podcast_feeds ORDER BY id")
            .fetch_all(pool)
            .await
            .context("failed to fetch feed IDs")?
    };

    if feed_ids.is_empty() {
        println!("No feeds found.");
        return Ok(());
    }

    let mode = if dry_run { "[DRY RUN] " } else { "" };
    let mut total = 0usize;

    for fid in feed_ids {
        let feed_title: Option<String> =
            sqlx::query_scalar("SELECT title FROM podcast_feeds WHERE id = $1")
                .bind(fid)
                .fetch_optional(pool)
                .await
                .unwrap_or(None);

        // Resolve per-feed overrides (same logic as podcast_worker_cleanup)
        let row = sqlx::query(
            "SELECT max_episodes_override, max_age_days_override FROM podcast_feeds WHERE id = $1",
        )
        .bind(fid)
        .fetch_optional(pool)
        .await
        .context("failed to fetch feed overrides")?;

        let max_episodes = row
            .as_ref()
            .and_then(|r| {
                sqlx::Row::try_get::<Option<i32>, _>(r, "max_episodes_override")
                    .ok()
                    .flatten()
            })
            .unwrap_or(config.podcast_config.max_episodes_per_feed);

        let max_age_days = row
            .as_ref()
            .and_then(|r| {
                sqlx::Row::try_get::<Option<i32>, _>(r, "max_age_days_override")
                    .ok()
                    .flatten()
            })
            .unwrap_or(config.podcast_config.max_age_days);

        let cutoff_date = Utc::now() - Duration::days(max_age_days as i64);

        let episodes: Vec<PodcastEpisode> = sqlx::query_as::<_, PodcastEpisode>(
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
        .bind(fid)
        .bind(max_episodes)
        .bind(cutoff_date)
        .fetch_all(pool)
        .await
        .context("failed to query episodes for cleanup preview")?;

        if episodes.is_empty() {
            println!(
                "Feed {} '{}': OK (within retention limits)",
                fid,
                feed_title.as_deref().unwrap_or("unknown")
            );
            continue;
        }

        println!(
            "Feed {} '{}': {} episode(s) to delete",
            fid,
            feed_title.as_deref().unwrap_or("unknown"),
            episodes.len()
        );

        for ep in &episodes {
            let published = ep
                .published_at
                .map(|d: chrono::DateTime<Utc>| d.format("%Y-%m-%d").to_string())
                .unwrap_or_else(|| "unknown date".into());
            println!(
                "  {}[id={}] {} ({})",
                mode,
                ep.id,
                ep.title.as_deref().unwrap_or("untitled"),
                published
            );

            if !dry_run {
                match crate::podcast_worker_cleanup::delete_episode(
                    pool,
                    &config.podcast_config.media_dir,
                    ep,
                )
                .await
                {
                    Ok(_) => {
                        println!("    -> deleted");
                        total += 1;
                    }
                    Err(e) => {
                        eprintln!("    -> ERROR: {:#}", e);
                    }
                }
            } else {
                total += 1;
            }
        }
    }

    if dry_run {
        println!(
            "\n{} episode(s) would be deleted (dry run — no changes made)",
            total
        );
    } else {
        println!("\nDeleted {} episode(s).", total);
    }

    Ok(())
}

/// The episodes `podcast-feed reprocess` queues: completed episodes of the feed (or
/// the one episode), newest first (undated last), with or without a kept original (one without is
/// re-tagged only, #50).
pub async fn reprocess_candidates(
    pool: &sqlx::PgPool,
    feed_id: Option<i32>,
    episode_id: Option<i32>,
) -> anyhow::Result<Vec<crate::podcast_download_models::PodcastEpisode>> {
    Ok(sqlx::query_as(
        "SELECT * FROM podcast_episodes
         WHERE status = 'completed'
           AND (feed_id = $1 OR $1 IS NULL) AND (id = $2 OR $2 IS NULL)
         ORDER BY published_at DESC NULLS LAST, id DESC",
    )
    .bind(feed_id)
    .bind(episode_id)
    .fetch_all(pool)
    .await?)
}

/// Handle `podcast-feed reprocess`: queue completed episodes of a feed, or one
/// episode, for the worker (`--dry-run` lists them).
pub async fn handle_reprocess(
    pool: &sqlx::PgPool,
    feed_id: Option<i32>,
    episode_id: Option<i32>,
    dry_run: bool,
) -> anyhow::Result<()> {
    use anyhow::bail;

    match (feed_id, episode_id) {
        (Some(_), Some(_)) => bail!("provide --feed-id or --episode-id, not both"),
        (None, None) => bail!("provide --feed-id or --episode-id"),
        _ => {}
    }

    let episodes = reprocess_candidates(pool, feed_id, episode_id).await?;

    if episodes.is_empty() {
        println!("No completed episodes found.");
        return Ok(());
    }

    if dry_run {
        println!(
            "[DRY RUN] Would queue {} episode(s) for reprocessing:",
            episodes.len()
        );
        for ep in &episodes {
            println!(
                "  id={} | {}{}",
                ep.id,
                ep.title.as_deref().unwrap_or("untitled"),
                if ep.original_path.is_none() {
                    " (tags only)"
                } else {
                    ""
                }
            );
        }
        return Ok(());
    }

    // Queue episodes
    for ep in &episodes {
        sqlx::query(
            "UPDATE podcast_episodes SET status = 'reprocessing', updated_at = NOW() WHERE id = $1",
        )
        .bind(ep.id)
        .execute(pool)
        .await?;
    }

    println!(
        "Queued {} episode(s) for reprocessing. Worker will process on next cycle.",
        episodes.len()
    );
    Ok(())
}

#[cfg(test)]
mod bounds_tests {
    use super::feed_setting_errors;

    #[test]
    fn feed_setting_errors_bounds() {
        for ok in [
            (Some(1), Some(1), Some(5)),
            (Some(1000), Some(3650), Some(10080)),
            (None, None, None),
        ] {
            assert!(feed_setting_errors(ok.0, ok.1, ok.2).is_empty(), "{ok:?}");
        }
        for bad in [0, -1, 1001] {
            assert_eq!(
                feed_setting_errors(Some(bad), None, None),
                vec!["max_episodes_override: must be 1-1000".to_string()]
            );
        }
        for bad in [0, 3651] {
            assert_eq!(
                feed_setting_errors(None, Some(bad), None),
                vec!["max_age_days_override: must be 1-3650".to_string()]
            );
        }
        for bad in [4, 10081] {
            assert_eq!(
                feed_setting_errors(None, None, Some(bad)),
                vec!["check_interval_minutes: must be 5-10080".to_string()]
            );
        }
        assert_eq!(feed_setting_errors(Some(-1), Some(0), Some(1)).len(), 3);
    }
}
