#![allow(dead_code)] // Worker-only module used by interlude-worker binary

use anyhow::{Context, Result};
use sqlx::PgPool;
use tracing::{error, info, warn};

use crate::common::config::Config;
use crate::podcast_download_models::{PodcastEpisode, PodcastFeed};
use crate::podcast_worker_processing::compute_processing_hash;

/// At the start of each cycle, reset any episodes that were left in `reprocessing`
/// status for more than 30 minutes (e.g., due to a worker crash mid-cycle).
/// They will be re-evaluated by queue_stale_episodes on the same cycle.
pub async fn recover_stranded_episodes(pool: &PgPool) -> Result<()> {
    let rows = sqlx::query(
        r#"
        UPDATE podcast_episodes
        SET status = 'completed', updated_at = NOW()
        WHERE status = 'reprocessing'
          AND updated_at < NOW() - INTERVAL '30 minutes'
        "#,
    )
    .execute(pool)
    .await
    .context("failed to recover stranded reprocessing episodes")?;

    let n = rows.rows_affected();
    if n > 0 {
        info!(
            "recovered {} stranded reprocessing episodes (reset to completed)",
            n
        );
    }
    Ok(())
}

/// For each feed, compute the current processing hash from its audio settings.
/// Mark completed episodes whose stored hash differs as 'reprocessing'.
pub async fn queue_stale_episodes(pool: &PgPool) -> Result<()> {
    let feeds: Vec<PodcastFeed> = sqlx::query_as("SELECT * FROM podcast_feeds ORDER BY id")
        .fetch_all(pool)
        .await
        .context("failed to fetch feeds for stale episode detection")?;

    let mut total_queued: u64 = 0;

    for feed in feeds {
        let current_hash = compute_processing_hash(
            feed.playback_speed,
            feed.silence_removal_enabled,
            feed.sponsorblock_enabled,
            &feed.sponsorblock_categories,
        );

        let rows = sqlx::query(
            r#"
            UPDATE podcast_episodes
            SET status = 'reprocessing', updated_at = NOW()
            WHERE feed_id = $1
              AND status = 'completed'
              AND original_path IS NOT NULL
              AND processing_settings_hash IS NOT NULL
              AND processing_settings_hash != $2
            "#,
        )
        .bind(feed.id)
        .bind(&current_hash)
        .execute(pool)
        .await
        .context("failed to queue stale episodes for feed")?;

        let n = rows.rows_affected();
        if n > 0 {
            info!(
                feed_id = feed.id,
                feed_title = feed.title.as_deref().unwrap_or("untitled"),
                queued = n,
                "queued episodes for reprocessing (settings changed)"
            );
            total_queued += n;
        }
    }

    if total_queued > 0 {
        info!(
            "total episodes queued for reprocessing this cycle: {}",
            total_queued
        );
    }
    Ok(())
}

/// Process all episodes in 'reprocessing' status:
/// copy original back to staging, run the full audio pipeline, overwrite final_path.
/// Returns the count of successfully reprocessed episodes.
pub async fn reprocess_episodes(pool: &PgPool, config: &Config) -> Result<usize> {
    let episodes: Vec<PodcastEpisode> =
        sqlx::query_as("SELECT * FROM podcast_episodes WHERE status = 'reprocessing' ORDER BY id")
            .fetch_all(pool)
            .await
            .context("failed to query reprocessing episodes")?;

    if episodes.is_empty() {
        return Ok(0);
    }

    info!("reprocessing {} episodes", episodes.len());
    let mut reprocessed = 0usize;

    for episode in episodes {
        match reprocess_single(pool, config, &episode).await {
            // Its branch already warned; not a success, not counted (#48).
            Ok(Reprocessed::LeftAsItWas) => {}
            Ok(Reprocessed::Done) => {
                reprocessed += 1;
                info!(
                    episode_id = episode.id,
                    title = episode.title.as_deref().unwrap_or("untitled"),
                    "episode reprocessed successfully"
                );
            }
            Err(e) => {
                error!(
                    episode_id = episode.id,
                    title = episode.title.as_deref().unwrap_or("untitled"),
                    error = %e,
                    "episode reprocessing failed"
                );
                // Set to failed; original_path remains set for future retry
                let _ = sqlx::query(
                    "UPDATE podcast_episodes SET status = 'failed', error_message = $1, updated_at = NOW() WHERE id = $2",
                )
                .bind(format!("reprocessing failed: {:#}", e))
                .bind(episode.id)
                .execute(pool)
                .await;
            }
        }
    }

    Ok(reprocessed)
}

/// What `reprocess_single` did with an episode (#48): only `Done` is counted,
/// logged as a success and fed to the Navidrome scan decision.
#[derive(Debug, PartialEq)]
enum Reprocessed {
    Done,
    /// Nothing changed (a failed re-tag, a missing original); the branch warned.
    LeftAsItWas,
}

async fn reprocess_single(
    pool: &PgPool,
    config: &Config,
    episode: &PodcastEpisode,
) -> Result<Reprocessed> {
    // Step 1: Verify original_path exists on disk
    let original_path = match &episode.original_path {
        Some(p) => p.clone(),
        None => {
            // No kept original: re-tag the library file only (#50). A failure leaves
            // the file as it was and the episode completed, never `failed`, which
            // would take a library episode out of renumbering, cleanup and the mixer.
            let Err(e) = retag_without_original(pool, config, episode).await else {
                return Ok(Reprocessed::Done);
            };
            warn!(
                episode_id = episode.id,
                error = format!("{e:#}"),
                "re-tagging an episode without an original failed; left as it was"
            );
            // A failed reset leaves it in `reprocessing` (recover_stranded_episodes
            // returns it to `completed` after 30 minutes), never `failed` (#48).
            if let Err(e) = sqlx::query(
                "UPDATE podcast_episodes SET status = 'completed', updated_at = NOW() WHERE id = $1",
            )
            .bind(episode.id)
            .execute(pool)
            .await
            {
                warn!(
                    episode_id = episode.id,
                    error = %e,
                    "could not reset the episode to completed; the stranded-episode sweep will"
                );
            }
            return Ok(Reprocessed::LeftAsItWas);
        }
    };

    if !tokio::fs::try_exists(&original_path).await.unwrap_or(false) {
        warn!(
            episode_id = episode.id,
            path = %original_path,
            "original file missing — clearing original_path and resetting to completed"
        );
        sqlx::query(
            "UPDATE podcast_episodes SET status = 'completed', original_path = NULL, updated_at = NOW() WHERE id = $1",
        )
        .bind(episode.id)
        .execute(pool)
        .await?;
        return Ok(Reprocessed::LeftAsItWas);
    }

    // Step 2: Prepare staging path, write to DB first (crash-safe), then copy
    let ext = std::path::Path::new(&original_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp3");
    let staging_dir = config
        .podcast_config
        .staging_dir
        .join(episode.feed_id.to_string());
    tokio::fs::create_dir_all(&staging_dir)
        .await
        .context("failed to create staging dir for reprocessing")?;
    let staging_path = staging_dir.join(format!("{}.{}", episode.id, ext));
    let staging_path_str = staging_path.to_string_lossy().to_string();

    // Write staging_path to DB before copying — if process crashes after copy but before
    // this write, next cycle will overwrite with a fresh copy (idempotent).
    sqlx::query("UPDATE podcast_episodes SET staging_path = $1, updated_at = NOW() WHERE id = $2")
        .bind(&staging_path_str)
        .bind(episode.id)
        .execute(pool)
        .await
        .context("failed to update staging_path before reprocess copy")?;

    tokio::fs::copy(&original_path, &staging_path)
        .await
        .context("failed to copy original to staging for reprocessing")?;

    // Step 3: Run the audio pipeline on the fresh copy of the original.
    // Order must match process_single_episode: speed/silence first, then SponsorBlock.
    // Do NOT call process_single_episode here — it would re-run audio processing
    // on a file we already processed in this block (double-processing).

    // Fetch current feed audio settings
    #[derive(sqlx::FromRow)]
    struct FeedAudioSettings {
        playback_speed: Option<f32>,
        silence_removal_enabled: bool,
        sponsorblock_enabled: bool,
        sponsorblock_categories: Vec<String>,
    }
    let feed_audio: FeedAudioSettings = sqlx::query_as(
        "SELECT playback_speed, silence_removal_enabled, sponsorblock_enabled, sponsorblock_categories FROM podcast_feeds WHERE id = $1",
    )
    .bind(episode.feed_id)
    .fetch_one(pool)
    .await
    .context("failed to fetch feed audio settings for reprocessing")?;

    // Step 3a: Speed/silence (runs first)
    if feed_audio.playback_speed.is_some() || feed_audio.silence_removal_enabled {
        match crate::podcast_worker_audio::process_audio(
            &staging_path_str,
            feed_audio.playback_speed,
            feed_audio.silence_removal_enabled,
        )
        .await
        {
            Ok(()) => info!(
                episode_id = episode.id,
                "audio speed/silence processing complete"
            ),
            Err(e) => {
                warn!(episode_id = episode.id, error = %e, "audio processing failed, continuing with original")
            }
        }
    }

    // Step 3b: SponsorBlock cuts (runs after speed/silence)
    if feed_audio.sponsorblock_enabled {
        match crate::podcast_worker_processing::apply_sponsorblock_cuts_for_episode(
            pool,
            &staging_path_str,
            episode.id,
        )
        .await
        {
            Ok(()) => {}
            Err(e) => warn!(episode_id = episode.id, error = %e, "SponsorBlock cuts failed"),
        }
    }

    // Steps 3c+3d: Artwork + metadata tags only (no audio processing)
    if let Err(e) =
        crate::podcast_worker_processing::embed_metadata(pool, config, episode, &staging_path_str)
            .await
    {
        warn!(episode_id = episode.id, error = %e, "metadata embedding failed during reprocessing");
    }

    // Step 4: Publish over final_path (a temp file beside it, then rename), never an
    // in-place copy onto the library file: a truncating write on the NFS mount has
    // left files zero-filled (#50).
    let final_path = episode
        .final_path
        .as_ref()
        .context("reprocessing episode has no final_path")?;

    crate::podcast_worker_renumbering::publish_file_atomically(&staging_path_str, final_path)
        .with_context(|| format!("failed to publish over final_path: {}", final_path))?;
    tokio::fs::remove_file(&staging_path)
        .await
        .with_context(|| {
            format!(
                "failed to remove staging file after reprocess: {}",
                staging_path.display()
            )
        })?;

    // Step 5: Store new hash, reset transcript (audio changed), and mark completed.
    // transcript_status is reset to NULL so transcribe_episodes re-transcribes with
    // the new audio. The stale .lrc sidecar is deleted here (best-effort).
    let new_hash = compute_processing_hash(
        feed_audio.playback_speed,
        feed_audio.silence_removal_enabled,
        feed_audio.sponsorblock_enabled,
        &feed_audio.sponsorblock_categories,
    );

    // Delete stale .lrc sidecar file so re-transcription starts clean
    if let Some(fp) = &episode.final_path {
        let lrc_path = std::path::Path::new(fp).with_extension("lrc");
        if lrc_path.exists() {
            if let Err(e) = tokio::fs::remove_file(&lrc_path).await {
                warn!(episode_id = episode.id, path = %lrc_path.display(), error = %e, "failed to delete stale .lrc sidecar");
            } else {
                info!(episode_id = episode.id, path = %lrc_path.display(), "deleted stale .lrc sidecar for re-transcription");
            }
        }
    }

    sqlx::query(
        r#"UPDATE podcast_episodes
           SET status = 'completed',
               processing_settings_hash = $1,
               staging_path = NULL,
               error_message = NULL,
               transcript_status = NULL,
               transcript_error = NULL,
               updated_at = NOW()
           WHERE id = $2"#,
    )
    .bind(&new_hash)
    .bind(episode.id)
    .execute(pool)
    .await
    .context("failed to mark episode as completed after reprocessing")?;

    Ok(Reprocessed::Done)
}

/// Re-embed the tags of an episode that has no kept original (#50): copy the library
/// file to a local temp file, embed title, artist, album and cover as at download,
/// and publish the copy over the library file (never an in-place write). The audio is
/// unchanged, so the settings hash, the transcript and its `.lrc` sidecar stay as
/// they are; the path is unchanged, so Navidrome keeps the song's id.
async fn retag_without_original(
    pool: &PgPool,
    config: &Config,
    episode: &PodcastEpisode,
) -> Result<()> {
    let final_path = episode
        .final_path
        .as_deref()
        .context("episode has no final_path")?;
    let ext = std::path::Path::new(final_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mp3");
    let tmp = tempfile::Builder::new()
        .suffix(&format!(".{ext}"))
        .tempfile()
        .context("failed to create temp file for re-tagging")?;
    let tmp_path = tmp.path().to_string_lossy().into_owned();

    crate::podcast_worker_renumbering::copy_file_verified(final_path, &tmp_path)
        .context("failed to copy the library file to a local temp file")?;
    crate::podcast_worker_processing::embed_metadata(pool, config, episode, &tmp_path)
        .await
        .context("failed to embed metadata")?;
    crate::podcast_worker_renumbering::publish_file_atomically(&tmp_path, final_path)
        .context("failed to publish the re-tagged file")?;

    sqlx::query(
        "UPDATE podcast_episodes SET status = 'completed', error_message = NULL, updated_at = NOW() WHERE id = $1",
    )
    .bind(episode.id)
    .execute(pool)
    .await
    .context("failed to mark episode completed after re-tagging")?;
    Ok(())
}
