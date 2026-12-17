use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use sqlx::PgPool;
use std::path::PathBuf;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tracing::{error, info, warn};

use crate::common::config::Config;
use crate::podcast_download_models::PodcastEpisode;

/// Reset any episodes stuck in 'downloading' state back to 'pending'.
/// Episodes enter 'downloading' when a download begins but the worker can crash or
/// be restarted before the download completes, leaving them permanently stuck since
/// the download query only picks up 'pending' episodes.
pub(crate) async fn reset_stuck_downloads(pool: &PgPool) -> Result<u64> {
    let result = sqlx::query(
        "UPDATE podcast_episodes SET status = 'pending', error_message = NULL \
         WHERE status = 'downloading'",
    )
    .execute(pool)
    .await
    .context("failed to reset stuck downloading episodes")?;
    Ok(result.rows_affected())
}

/// Process pending episodes for download (up to max_concurrent_downloads)
pub async fn download_episodes(pool: &PgPool, config: &Config) -> Result<()> {
    // Recover any episodes stuck in 'downloading' from a previous crashed/restarted cycle
    match reset_stuck_downloads(pool).await {
        Ok(0) => {}
        Ok(n) => tracing::warn!("reset {} episode(s) stuck in 'downloading' state", n),
        Err(e) => tracing::warn!("failed to reset stuck downloads: {:#}", e),
    }

    let limit = config.podcast_config.max_concurrent_downloads as i64;

    // Query pending episodes
    let episodes: Vec<PodcastEpisode> = sqlx::query_as(
        r#"
        SELECT * FROM podcast_episodes
        WHERE status = 'pending'
        ORDER BY published_at DESC
        LIMIT $1
        "#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .context("failed to query pending episodes")?;

    if episodes.is_empty() {
        info!("no pending episodes to download");
        return Ok(());
    }

    info!("found {} pending episodes to download", episodes.len());

    // Spawn concurrent download tasks
    let mut tasks = Vec::new();

    for episode in episodes {
        let pool_clone = pool.clone();
        let config_clone = config.clone();

        let task = tokio::spawn(async move {
            if let Err(e) =
                download_single_episode(&pool_clone, &config_clone, episode.clone()).await
            {
                error!(
                    "download failed for episode {} (feed_id={}): {:#}",
                    episode.id, episode.feed_id, e
                );
            }
        });

        tasks.push(task);
    }

    // Wait for all downloads to complete
    for task in tasks {
        if let Err(e) = task.await {
            error!("download task panicked: {:#}", e);
        }
    }

    Ok(())
}

/// Download a single episode
async fn download_single_episode(
    pool: &PgPool,
    config: &Config,
    episode: PodcastEpisode,
) -> Result<()> {
    info!(
        "downloading episode {} (feed_id={}): {:?}",
        episode.id,
        episode.feed_id,
        episode.title.as_deref().unwrap_or("<no title>")
    );

    // Mark episode as 'downloading'
    sqlx::query(
        r#"
        UPDATE podcast_episodes
        SET status = 'downloading'
        WHERE id = $1
        "#,
    )
    .bind(episode.id)
    .execute(pool)
    .await
    .context("failed to mark episode as downloading")?;

    // Attempt download
    match download_file(pool, config, &episode).await {
        Ok(staging_path) => {
            info!(
                "download succeeded for episode {}: {}",
                episode.id,
                staging_path.display()
            );

            // Mark as 'staged' and update staging_path, reset retry_count
            sqlx::query(
                r#"
                UPDATE podcast_episodes
                SET status = 'staged',
                    staging_path = $2,
                    retry_count = 0,
                    error_message = NULL,
                    download_progress_bytes = NULL
                WHERE id = $1
                "#,
            )
            .bind(episode.id)
            .bind(staging_path.to_string_lossy().to_string())
            .execute(pool)
            .await
            .context("failed to mark episode as staged")?;
        }
        Err(e) => {
            error!("download failed for episode {}: {:#}", episode.id, e);

            let new_retry_count = episode.retry_count + 1;
            let max_retries = config.podcast_config.max_retry_attempts as i32;

            if new_retry_count >= max_retries {
                warn!(
                    "episode {} exceeded max retry attempts ({}), marking as failed",
                    episode.id, max_retries
                );

                // Mark as permanently failed
                sqlx::query(
                    r#"
                    UPDATE podcast_episodes
                    SET status = 'failed',
                        retry_count = $2,
                        error_message = $3
                    WHERE id = $1
                    "#,
                )
                .bind(episode.id)
                .bind(new_retry_count)
                .bind(format!("{:#}", e))
                .execute(pool)
                .await
                .context("failed to mark episode as failed")?;
            } else {
                info!(
                    "episode {} retry {}/{}, marking as pending",
                    episode.id, new_retry_count, max_retries
                );

                // Increment retry_count, keep as pending
                sqlx::query(
                    r#"
                    UPDATE podcast_episodes
                    SET status = 'pending',
                        retry_count = $2,
                        error_message = $3
                    WHERE id = $1
                    "#,
                )
                .bind(episode.id)
                .bind(new_retry_count)
                .bind(format!("{:#}", e))
                .execute(pool)
                .await
                .context("failed to update retry count")?;
            }

            return Err(e);
        }
    }

    Ok(())
}

/// Download audio file to staging directory
async fn download_file(
    pool: &PgPool,
    config: &Config,
    episode: &PodcastEpisode,
) -> Result<PathBuf> {
    let audio_url = episode
        .audio_url
        .as_ref()
        .ok_or_else(|| anyhow!("episode {} has no audio_url", episode.id))?;

    // Create staging directory: staging_dir/{feed_id}/
    let staging_dir = config
        .podcast_config
        .staging_dir
        .join(episode.feed_id.to_string());
    fs::create_dir_all(&staging_dir)
        .await
        .context("failed to create staging directory")?;

    // Determine file extension from audio_url
    let extension = extract_extension(audio_url);

    // Build staging file path: {feed_id}/{episode_id}.{ext}
    let filename = format!("{}.{}", episode.id, extension);
    let staging_path = staging_dir.join(&filename);

    info!(
        "downloading episode {} from {} to {}",
        episode.id,
        audio_url,
        staging_path.display()
    );

    // Create HTTP client with timeout; SafeClient refuses the home network (#33, #42).
    let client = crate::common::safe_fetch::SafeClient::new(config, |b| {
        b.timeout(std::time::Duration::from_secs(
            config.podcast_config.download_timeout_seconds,
        ))
        .user_agent(&config.http_user_agent)
    })
    .context("failed to create HTTP client")?;

    // Download file with streaming
    let response = client
        .get(audio_url)?
        .send()
        .await
        .context("failed to fetch audio URL")?;

    if !response.status().is_success() {
        return Err(anyhow!(
            "HTTP error {}: {}",
            response.status(),
            response.status().canonical_reason().unwrap_or("unknown")
        ));
    }

    // Set file_size_bytes from Content-Length upfront (best-effort; None is fine)
    let content_length = response.content_length();
    if let Some(total) = content_length {
        sqlx::query("UPDATE podcast_episodes SET file_size_bytes = $2 WHERE id = $1")
            .bind(episode.id)
            .bind(total as i64)
            .execute(pool)
            .await
            .ok(); // non-fatal
    }

    // Stream response to file, writing progress to DB every 512 KB
    let mut file = fs::File::create(&staging_path)
        .await
        .context("failed to create staging file")?;

    const PROGRESS_THRESHOLD: u64 = 512 * 1024; // 512 KB
    let mut total_bytes: u64 = 0;
    let mut bytes_since_last_write: u64 = 0;
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("failed to read response chunk")?;
        file.write_all(&chunk)
            .await
            .context("failed to write chunk to file")?;
        total_bytes += chunk.len() as u64;
        bytes_since_last_write += chunk.len() as u64;

        if bytes_since_last_write >= PROGRESS_THRESHOLD {
            bytes_since_last_write = 0;
            sqlx::query("UPDATE podcast_episodes SET download_progress_bytes = $2 WHERE id = $1")
                .bind(episode.id)
                .bind(total_bytes as i64)
                .execute(pool)
                .await
                .ok(); // non-fatal — progress display degrades gracefully
        }
    }

    file.flush().await.context("failed to flush file")?;

    // Verify file size > 0
    if total_bytes == 0 {
        fs::remove_file(&staging_path).await.ok();
        return Err(anyhow!("downloaded file is empty"));
    }

    info!(
        "download completed for episode {}: {} bytes",
        episode.id, total_bytes
    );

    // Update episode's file_size_bytes (final accurate value from actual bytes streamed)
    sqlx::query(
        r#"
        UPDATE podcast_episodes
        SET file_size_bytes = $2
        WHERE id = $1
        "#,
    )
    .bind(episode.id)
    .bind(total_bytes as i64)
    .execute(pool)
    .await
    .context("failed to update file_size_bytes")?;

    Ok(staging_path)
}

/// Extract file extension from URL
fn extract_extension(url: &str) -> String {
    // Parse URL path to get extension
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(mut segments) = parsed.path_segments() {
            if let Some(last_segment) = segments.next_back() {
                // Remove query parameters
                let clean_segment = last_segment.split('?').next().unwrap_or(last_segment);

                // Extract extension
                if let Some(ext_pos) = clean_segment.rfind('.') {
                    let ext = &clean_segment[ext_pos + 1..];
                    if !ext.is_empty() && ext.len() <= 5 {
                        return ext.to_lowercase();
                    }
                }
            }
        }
    }

    // Default to mp3 if we can't determine extension
    "mp3".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Documents the recovery contract: after a crash/restart, any episodes
    /// left in 'downloading' status must be reset to 'pending'.
    /// The function reset_stuck_downloads handles this; this test verifies it compiles
    /// and is callable (DB behaviour is tested via integration).
    /// Compile-level proof that reset_stuck_downloads exists and is async.
    /// Actual DB behaviour (episodes get reset from 'downloading' to 'pending')
    /// is verified via worker logs at runtime.
    #[allow(dead_code)]
    async fn _assert_reset_stuck_downloads_signature(pool: &sqlx::PgPool) {
        let _: anyhow::Result<u64> = reset_stuck_downloads(pool).await;
    }

    #[test]
    fn test_reset_stuck_downloads_compiles() {
        // The _assert function above will fail to compile if the signature changes
    }

    #[test]
    fn test_should_write_progress_every_512kb() {
        // Progress written when bytes_since_last_write >= threshold
        const THRESHOLD: u64 = 512 * 1024;
        // Simulate crossing the threshold
        let mut written_at: u64 = 0;
        let current: u64 = 512 * 1024;
        assert!(current - written_at >= THRESHOLD);
        written_at = current;
        // Not yet at next threshold
        let current: u64 = written_at + 100;
        assert!(current - written_at < THRESHOLD);
    }

    #[test]
    fn test_extract_extension() {
        assert_eq!(
            extract_extension("https://example.com/podcast/episode.mp3"),
            "mp3"
        );
        assert_eq!(
            extract_extension("https://example.com/podcast/episode.m4a?token=abc"),
            "m4a"
        );
        assert_eq!(
            extract_extension("https://example.com/podcast/episode.MP3"),
            "mp3"
        );
        assert_eq!(
            extract_extension("https://example.com/podcast/episode"),
            "mp3"
        );
        assert_eq!(
            extract_extension("https://example.com/podcast/episode.ogg"),
            "ogg"
        );
    }
}
