use anyhow::Context;
use interlude::common::{config::Config, db};
use sqlx::PgPool;
use std::fs;
use tokio::signal;
use tokio::time::{interval, Duration};
use tracing::{error, info};

use interlude::common::navidrome::ScanOutcome;
use interlude::worker_phases::{
    run_fatal, run_recoverable, run_recoverable_counted, scan_due, scan_still_owed,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Initialize logging
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    info!("podcast worker starting");

    // Load configuration
    dotenvy::dotenv().ok();
    let config = Config::from_env().context("failed to load config")?;

    // Create database pool
    let pool = db::connect(&config)
        .await
        .context("failed to connect to database")?;

    db::migrate(&pool)
        .await
        .context("failed to run migrations")?;

    info!("database connection established");

    // Create staging directory
    fs::create_dir_all(&config.podcast_config.staging_dir)
        .context("failed to create staging directory")?;

    info!(
        "staging directory: {}",
        config.podcast_config.staging_dir.display()
    );

    // Main worker loop
    // Tick every 5 minutes. Per-feed check_interval_minutes is enforced
    // by the SQL filter in check_feeds(); ticking more frequently is safe.
    let check_interval = Duration::from_secs(5 * 60);

    info!("starting worker loop (check_interval=5m)");

    let mut check_ticker = interval(check_interval);
    // A podcast scan Navidrome couldn't take yet (it was already scanning),
    // carried into the next cycle (#78). In memory only: after a restart the
    // 03:00 scheduled scan is the backstop.
    let mut scan_owed = false;

    loop {
        tokio::select! {
            _ = check_ticker.tick() => {
                info!("worker cycle starting");

                if let Err(e) = run_cycle(&pool, &config, &mut scan_owed).await {
                    error!("worker cycle aborted: {:#}", e);
                }

                info!("worker cycle completed");
            }
            _ = signal::ctrl_c() => {
                info!("received shutdown signal, exiting");
                break;
            }
        }
    }

    info!("podcast worker stopped");
    Ok(())
}

async fn run_cycle(pool: &PgPool, config: &Config, scan_owed: &mut bool) -> anyhow::Result<()> {
    // Fatal phases abort the cycle. Recoverable phases log the error and continue.
    // All current phases are recoverable — each is independent and the worker
    // retries on the next tick regardless.

    run_fatal("db_reachable", || async {
        sqlx::query("SELECT 1")
            .execute(pool)
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from)
    })
    .await?;

    run_recoverable("recover_stranded", || async {
        interlude::podcast_worker_reprocess::recover_stranded_episodes(pool).await
    })
    .await;

    run_recoverable("check_feeds", || async {
        interlude::podcast_worker_feed::check_feeds(pool, config).await
    })
    .await;

    run_recoverable("queue_stale", || async {
        interlude::podcast_worker_reprocess::queue_stale_episodes(pool).await
    })
    .await;

    run_recoverable("youtube_ids", || async {
        interlude::podcast_worker_youtube::match_pending_episodes(pool).await
    })
    .await;

    run_recoverable("download", || async {
        interlude::podcast_worker_download::download_episodes(pool, config).await
    })
    .await;

    run_recoverable("sponsorblock", || async {
        interlude::podcast_worker_sponsorblock::process_pending_sponsorblock(pool).await
    })
    .await;

    run_recoverable("process_staged", || async {
        interlude::podcast_worker_processing::process_staged_episodes(pool, config).await
    })
    .await;

    let reprocessed = run_recoverable_counted("reprocess", || async {
        interlude::podcast_worker_reprocess::reprocess_episodes(pool, config).await
    })
    .await;

    let moved = run_recoverable_counted("move_to_navidrome", || async {
        interlude::podcast_worker_navidrome::move_to_navidrome(pool, config).await
    })
    .await;

    let transcribed = run_recoverable_counted("transcribe", || async {
        interlude::podcast_worker_transcription::transcribe_episodes(pool, config).await
    })
    .await;

    // Does not itself change what Navidrome sees (only removes DB rows for
    // already-missing files), so its count is not folded into should_scan.
    run_recoverable("cleanup_stale", || async {
        interlude::podcast_worker_cleanup::remove_stale_completed_episodes(
            pool,
            &config.podcast_config.media_dir,
        )
        .await
        .map(|_| ())
    })
    .await;

    // Feeds being removed (#261): mark their episodes for the delete phase
    // below, and delete feeds that have none left.
    run_recoverable("feed_removals", || async {
        interlude::podcast_feed_removal::process_feed_removals(pool)
            .await
            .map(|_| ())
    })
    .await;

    // Web-requested deletions go first so renumbering sees the final set.
    let deleted_on_request = run_recoverable_counted("delete_requests", || async {
        interlude::podcast_worker_cleanup::process_delete_requests(pool, config).await
    })
    .await;

    let renumbered = run_recoverable_counted("renumber", || async {
        interlude::podcast_worker_renumbering::renumber_all_feeds(pool).await
    })
    .await;

    let cleaned = run_recoverable_counted("retention", || async {
        interlude::podcast_worker_cleanup::cleanup_old_episodes(pool, config).await
    })
    .await;

    // Sweeps leftover .tagupdate-*/.nfs* temp files and orphaned .lrc
    // sidecars. Not library-visible to Navidrome (none are audio files it
    // indexes), so its count is not folded into should_scan, same as
    // cleanup_stale above.
    run_recoverable("housekeeping_sweep", || async {
        interlude::podcast_worker_housekeeping::sweep_leftover_files(
            &config.podcast_config.media_dir,
        )
        .await
        .map(|_| ())
    })
    .await;

    // Single scan for the whole cycle, only if something library-visible
    // changed or an earlier scan is still owed.
    if scan_due(
        &[
            reprocessed,
            moved,
            transcribed,
            deleted_on_request,
            renumbered,
            cleaned,
        ],
        *scan_owed,
    ) {
        let t = std::time::Instant::now();
        let outcome = async {
            let client = interlude::common::navidrome::NavidromeClient::new(config)?;
            client
                .start_podcast_scan(config.navidrome_podcast_library_id)
                .await
        }
        .await;
        let ms = t.elapsed().as_millis();
        match &outcome {
            Ok(ScanOutcome::Started) => tracing::info!("[phase:navidrome_scan] ok ({}ms)", ms),
            Ok(ScanOutcome::Skipped) => {
                tracing::info!(
                    "[phase:navidrome_scan] skipped — no podcast library ID ({}ms)",
                    ms
                )
            }
            Ok(ScanOutcome::Deferred) => tracing::info!(
                "[phase:navidrome_scan] deferred — Navidrome is already scanning; \
                 will retry next cycle ({}ms)",
                ms
            ),
            Err(e) => tracing::error!(
                "[phase:navidrome_scan] failed (recoverable, {}ms), will retry next cycle: {:#}",
                ms,
                e
            ),
        }
        *scan_owed = scan_still_owed(&outcome);
    } else {
        tracing::info!("[phase:navidrome_scan] skipped — no library-visible changes this cycle");
    }

    // A scan only flags removed files as "missing"; Navidrome keeps those
    // records until they are purged. Runs every cycle, so it also clears
    // records flagged by the scan above on the following cycle.
    run_recoverable("navidrome_purge_missing", || async {
        interlude::podcast_pending_purge::run_purge_phase(pool, config).await
    })
    .await;

    Ok(())
}
