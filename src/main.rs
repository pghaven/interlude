// One copy of the shared code: `crate::common` paths in this binary's modules resolve to the library's.
use interlude::common;
// Library-only modules the `web` tree names as `crate::...`.
use interlude::{episode_hides, sessions, users};
mod podcast;
mod podcast_config;
mod podcast_download_models;
mod podcast_feed_cli;
mod podcast_feed_parser;
mod podcast_feed_removal;
// Worker-only items are unused in this binary; the lib crate has the live copy.
#[allow(dead_code)]
mod podcast_pending_purge;
mod podcast_worker_audio;
mod podcast_worker_cleanup;
mod podcast_worker_processing;
mod podcast_worker_sponsorblock;
mod podcast_worker_youtube;
mod web;

use interlude::PodcastMixAction;

use crate::common::navidrome::NavidromeClient;
use anyhow::Context;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "interlude")]
#[command(about = "Interlude: podcast management CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum PodcastConfigAction {
    /// List all podcast subscriptions
    List,

    /// Add a new podcast subscription
    Add {
        /// Friendly name for the podcast
        #[arg(long)]
        name: String,

        /// Navidrome album ID for the podcast
        #[arg(long)]
        album_id: String,

        /// Episode selection mode: "latest" or "all"
        #[arg(long, default_value = "latest")]
        mode: String,
    },

    /// Remove a podcast subscription by album ID
    Remove {
        /// Navidrome album ID to remove
        #[arg(long)]
        album_id: String,
    },

    /// Update a subscription's mode or sort order
    Update {
        /// Navidrome album ID to update
        #[arg(long)]
        album_id: String,

        /// New episode selection mode: "latest" or "all"
        #[arg(long)]
        mode: Option<String>,

        /// New sort order (integer)
        #[arg(long)]
        sort_order: Option<i32>,
    },

    /// Enable a podcast subscription
    Enable {
        /// Navidrome album ID to enable
        #[arg(long)]
        album_id: String,
    },

    /// Disable a podcast subscription
    Disable {
        /// Navidrome album ID to disable
        #[arg(long)]
        album_id: String,
    },

    /// Set a mixer configuration value
    Set {
        /// Configuration key: music-playlist-id, playlist-name, blend-ratio (M:P), lead-in
        #[arg(long)]
        key: String,

        /// Value to set
        #[arg(long)]
        value: String,
    },
}

#[derive(Subcommand, Debug)]
enum PodcastFeedAction {
    /// Subscribe to a podcast RSS feed
    Add {
        /// RSS feed URL
        #[arg(long)]
        rss_url: String,
        /// Playback speed multiplier (0.5–3.0). Default: no change.
        #[arg(long)]
        speed: Option<f32>,
        /// Enable silence removal
        #[arg(long, default_value_t = false)]
        silence_removal: bool,
        /// Enable transcription (synchronized lyrics generation via Whisper)
        #[arg(long, default_value_t = false)]
        transcription: bool,
        /// Max episodes to keep for this feed (overrides global setting)
        #[arg(long)]
        max_episodes: Option<i32>,
        /// Max age in days for this feed (overrides global setting)
        #[arg(long)]
        max_age_days: Option<i32>,
        /// Check interval in minutes (default: uses global PODCAST_CHECK_INTERVAL_MINUTES)
        #[arg(long)]
        check_interval: Option<i32>,
        /// Enable SponsorBlock commercial removal for this feed
        #[arg(long, default_value_t = false)]
        sponsorblock: bool,
        /// SponsorBlock categories to skip, comma-separated
        /// Valid values: sponsor, selfpromo, intro, outro, interaction, filler
        #[arg(long, value_delimiter = ',')]
        sponsorblock_categories: Option<Vec<String>>,
        /// YouTube channel URL for video ID matching (e.g. https://youtube.com/@ChannelName)
        #[arg(long)]
        youtube_channel_url: Option<String>,
    },

    /// List all subscribed podcast feeds
    List,

    /// Remove a feed subscription and delete its episodes from the NAS and
    /// Navidrome. Shows what would be deleted and exits unless --confirm is given.
    Remove {
        /// Feed ID to remove
        #[arg(long)]
        id: i32,
        /// Request the removal (the worker deletes the files)
        #[arg(long)]
        confirm: bool,
    },

    /// Show download manager status
    Status,

    /// Edit per-feed playback and retention settings
    Edit {
        #[arg(long)]
        id: i32,
        /// Set playback speed (0.5–3.0)
        #[arg(long)]
        speed: Option<f32>,
        /// Enable silence removal (true/false)
        #[arg(long)]
        silence_removal: Option<bool>,
        /// Enable or disable transcription for this feed
        #[arg(long)]
        transcription: Option<bool>,
        /// Clear playback speed (reset to no processing)
        #[arg(long, default_value_t = false)]
        clear_speed: bool,
        /// Max episodes override (omit to keep current)
        #[arg(long)]
        max_episodes: Option<i32>,
        /// Clear max episodes override (reset to global)
        #[arg(long, default_value_t = false)]
        clear_max_episodes: bool,
        /// Max age in days override (omit to keep current)
        #[arg(long)]
        max_age_days: Option<i32>,
        /// Clear max age override (reset to global)
        #[arg(long, default_value_t = false)]
        clear_max_age_days: bool,
        /// Check interval in minutes (omit to keep current)
        #[arg(long)]
        check_interval: Option<i32>,
        /// Enable SponsorBlock for this feed
        #[arg(long)]
        sponsorblock: Option<bool>,
        /// SponsorBlock categories to skip (comma-separated)
        #[arg(long, value_delimiter = ',')]
        sponsorblock_categories: Option<Vec<String>>,
        /// YouTube channel URL for video ID matching
        #[arg(long)]
        youtube_channel_url: Option<String>,
        /// Clear YouTube channel URL
        #[arg(long, default_value_t = false)]
        clear_youtube_channel_url: bool,
    },

    /// Enforce retention policies immediately (use --dry-run to preview)
    Cleanup {
        /// Only clean up a specific feed (omit for all feeds)
        #[arg(long)]
        feed_id: Option<i32>,
        /// Preview what would be deleted without making changes
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// Report files under PODCAST_MEDIA_DIR that no episode row references (read-only)
    Untracked,

    /// Queue completed episodes for reprocessing with current feed settings
    Reprocess {
        /// Feed ID — reprocess all completed episodes for this feed
        #[arg(long)]
        feed_id: Option<i32>,

        /// Single episode ID to reprocess
        #[arg(long)]
        episode_id: Option<i32>,

        /// Preview which episodes would be queued without making changes
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Manage podcast subscriptions
    #[command(name = "podcast-config")]
    PodcastConfig {
        #[command(subcommand)]
        action: PodcastConfigAction,
    },

    /// Manage podcast RSS feed subscriptions and downloads
    #[command(name = "podcast-feed")]
    PodcastFeed {
        #[command(subcommand)]
        action: PodcastFeedAction,
    },

    /// Manage named podcast mixes (blend settings, subscriptions per mix)
    #[command(name = "podcast-mix")]
    PodcastMix {
        #[command(subcommand)]
        action: PodcastMixAction,
    },

    /// Run the podcast mixer to build/update the blended playlist
    #[command(name = "podcast-update")]
    PodcastUpdate {
        /// Show what would be built without modifying Navidrome
        #[arg(long)]
        dry_run: bool,
        /// Mix name to run. Defaults to the default mix.
        #[arg(long)]
        mix: Option<String>,
    },

    /// Mark podcast episodes as played and remove from playlist
    #[command(name = "podcast-mark-played")]
    PodcastMarkPlayed {
        /// Comma-separated track IDs to mark as played
        #[arg(long, value_delimiter = ',')]
        track_ids: Vec<String>,
    },

    /// Purge every Navidrome "missing" record in the podcast library, including
    /// ones Interlude did not record (e.g. deleted before pending purges existed).
    /// Lists them and exits unless --confirm is given.
    #[command(name = "purge-missing")]
    PurgeMissing {
        /// Actually delete the records
        #[arg(long)]
        confirm: bool,
    },

    /// Apply the database migrations and exit (starts no service)
    Migrate,

    /// Start the web UI server
    Serve {
        /// Port to listen on
        #[arg(long, default_value_t = 3001)]
        port: u16,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Loads .env if present; user owns the .env file locally.
    let _ = dotenvy::dotenv();

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    let cfg = crate::common::config::Config::from_env()?;

    match cli.command {
        Command::PodcastMix { action } => {
            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;
            let nd = NavidromeClient::new(&cfg)?;
            let owner = interlude::users::ensure_owner(&pool, &nd, &cfg.navidrome_username).await?;
            interlude::podcast_mix_cli::handle(&pool, owner.id, action).await?;
        }
        Command::PodcastConfig { action } => {
            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;
            let nd = NavidromeClient::new(&cfg)?;
            let owner = interlude::users::ensure_owner(&pool, &nd, &cfg.navidrome_username).await?;

            match action {
                PodcastConfigAction::List => {
                    let subs = podcast_config::list_subscriptions(&pool, owner.id).await?;
                    if subs.is_empty() {
                        println!("No podcast subscriptions configured.");
                    } else {
                        println!(
                            "{:>4}  {:30}  {:36}  {:6}  {:>5}  {:7}",
                            "ID", "NAME", "ALBUM_ID", "MODE", "ORDER", "ENABLED"
                        );
                        println!("{}", "-".repeat(95));
                        for sub in subs {
                            let name = if sub.name.len() > 30 {
                                format!("{}...", &sub.name[..27])
                            } else {
                                sub.name.clone()
                            };
                            println!(
                                "{:>4}  {:30}  {:36}  {:6}  {:>5}  {:7}",
                                sub.id,
                                name,
                                sub.album_id,
                                sub.mode,
                                sub.sort_order,
                                if sub.enabled { "yes" } else { "no" }
                            );
                        }
                    }

                    // Also show current mixer config
                    let config = podcast_config::get_mixer_config(&pool, owner.id).await?;
                    println!("\nMixer Configuration:");
                    println!(
                        "  Music playlist ID: {}",
                        if config.music_playlist_id.is_empty() {
                            "(not set)"
                        } else {
                            &config.music_playlist_id
                        }
                    );
                    println!("  Podcast playlist name: {}", config.podcast_playlist_name);
                    println!(
                        "  Blend ratio: {}M:{}P",
                        config.blend_ratio_music, config.blend_ratio_podcast
                    );
                    println!("  Lead-in episodes: {}", config.blend_lead_in);
                }
                PodcastConfigAction::Add {
                    name,
                    album_id,
                    mode,
                } => {
                    if mode != "latest" && mode != "all" {
                        anyhow::bail!("Invalid mode '{}'. Must be 'latest' or 'all'.", mode);
                    }
                    let sub =
                        podcast_config::add_subscription(&pool, owner.id, &name, &album_id, &mode)
                            .await?;
                    println!("Added podcast subscription:");
                    println!("  ID: {}", sub.id);
                    println!("  Name: {}", sub.name);
                    println!("  Album ID: {}", sub.album_id);
                    println!("  Mode: {}", sub.mode);
                }
                PodcastConfigAction::Remove { album_id } => {
                    let removed =
                        podcast_config::remove_subscription(&pool, owner.id, &album_id).await?;
                    if removed {
                        println!("Removed podcast subscription for album {}", album_id);
                    } else {
                        println!("No subscription found for album {}", album_id);
                    }
                }
                PodcastConfigAction::Update {
                    album_id,
                    mode,
                    sort_order,
                } => {
                    if let Some(m) = &mode {
                        if m != "latest" && m != "all" {
                            anyhow::bail!("Invalid mode '{}'. Must be 'latest' or 'all'.", m);
                        }
                        let updated =
                            podcast_config::update_mode(&pool, owner.id, &album_id, m).await?;
                        if updated {
                            println!("Updated mode to '{}' for album {}", m, album_id);
                        } else {
                            println!("No subscription found for album {}", album_id);
                        }
                    }
                    if let Some(order) = sort_order {
                        let updated =
                            podcast_config::update_sort_order(&pool, owner.id, &album_id, order)
                                .await?;
                        if updated {
                            println!("Updated sort_order to {} for album {}", order, album_id);
                        } else {
                            println!("No subscription found for album {}", album_id);
                        }
                    }
                    if mode.is_none() && sort_order.is_none() {
                        println!("Nothing to update. Specify --mode and/or --sort-order.");
                    }
                }
                PodcastConfigAction::Enable { album_id } => {
                    let updated =
                        podcast_config::set_enabled(&pool, owner.id, &album_id, true).await?;
                    if updated {
                        println!("Enabled podcast subscription for album {}", album_id);
                    } else {
                        println!("No subscription found for album {}", album_id);
                    }
                }
                PodcastConfigAction::Disable { album_id } => {
                    let updated =
                        podcast_config::set_enabled(&pool, owner.id, &album_id, false).await?;
                    if updated {
                        println!("Disabled podcast subscription for album {}", album_id);
                    } else {
                        println!("No subscription found for album {}", album_id);
                    }
                }
                PodcastConfigAction::Set { key, value } => {
                    match key.as_str() {
                        "music-playlist-id" => {
                            podcast_config::set_mixer_config(
                                &pool,
                                owner.id,
                                "music_playlist_id",
                                &value,
                            )
                            .await?;
                            println!("Set music-playlist-id = {}", value);
                        }
                        "playlist-name" => {
                            podcast_config::set_mixer_config(
                                &pool,
                                owner.id,
                                "podcast_playlist_name",
                                &value,
                            )
                            .await?;
                            println!("Set playlist-name = {}", value);
                        }
                        "blend-ratio" => {
                            // Parse M:P format (e.g. "1:3")
                            let parts: Vec<&str> = value.split(':').collect();
                            if parts.len() != 2 {
                                anyhow::bail!("Invalid blend-ratio format. Use M:P (e.g. '1:3').");
                            }
                            let music: u32 =
                                parts[0].parse().context("Invalid music ratio number")?;
                            let podcast: u32 =
                                parts[1].parse().context("Invalid podcast ratio number")?;
                            anyhow::ensure!(
                                music >= 1,
                                "music ratio must be at least 1, got {}",
                                music
                            );
                            anyhow::ensure!(
                                podcast >= 1,
                                "podcast ratio must be at least 1, got {}",
                                podcast
                            );
                            podcast_config::set_mixer_config(
                                &pool,
                                owner.id,
                                "blend_ratio_music",
                                &music.to_string(),
                            )
                            .await?;
                            podcast_config::set_mixer_config(
                                &pool,
                                owner.id,
                                "blend_ratio_podcast",
                                &podcast.to_string(),
                            )
                            .await?;
                            println!("Set blend-ratio = {}M:{}P", music, podcast);
                        }
                        "lead-in" => {
                            let n: u32 = value
                                .parse()
                                .context("Invalid lead-in value (must be a positive integer)")?;
                            podcast_config::set_mixer_config(
                                &pool,
                                owner.id,
                                "blend_lead_in",
                                &n.to_string(),
                            )
                            .await?;
                            println!("Set lead-in = {}", n);
                        }
                        other => {
                            anyhow::bail!(
                                "Unknown config key '{}'. Valid keys: music-playlist-id, playlist-name, blend-ratio, lead-in",
                                other
                            );
                        }
                    }
                }
            }
        }
        Command::PodcastFeed { action } => {
            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;

            match action {
                PodcastFeedAction::Add {
                    rss_url,
                    speed,
                    silence_removal,
                    transcription,
                    max_episodes,
                    max_age_days,
                    check_interval,
                    sponsorblock,
                    sponsorblock_categories,
                    youtube_channel_url,
                } => {
                    podcast_feed_cli::handle_add(
                        &pool,
                        &cfg,
                        rss_url,
                        speed,
                        silence_removal,
                        transcription,
                        max_episodes,
                        max_age_days,
                        check_interval,
                        sponsorblock,
                        sponsorblock_categories,
                        youtube_channel_url,
                    )
                    .await?;
                }
                PodcastFeedAction::List => {
                    podcast_feed_cli::handle_list(&pool).await?;
                }
                PodcastFeedAction::Remove { id, confirm } => {
                    podcast_feed_cli::handle_remove(&pool, id, confirm).await?;
                }
                PodcastFeedAction::Status => {
                    podcast_feed_cli::handle_status(&pool).await?;
                }
                PodcastFeedAction::Edit {
                    id,
                    speed,
                    clear_speed,
                    silence_removal,
                    transcription,
                    max_episodes,
                    clear_max_episodes,
                    max_age_days,
                    clear_max_age_days,
                    check_interval,
                    sponsorblock,
                    sponsorblock_categories,
                    youtube_channel_url,
                    clear_youtube_channel_url,
                } => {
                    let resolved_speed: Option<Option<f32>> = if clear_speed {
                        Some(None)
                    } else {
                        speed.map(Some)
                    };
                    let resolved_max_eps: Option<Option<i32>> = if clear_max_episodes {
                        Some(None)
                    } else {
                        max_episodes.map(Some)
                    };
                    let resolved_max_age: Option<Option<i32>> = if clear_max_age_days {
                        Some(None)
                    } else {
                        max_age_days.map(Some)
                    };
                    let resolved_youtube_url: Option<Option<String>> = if clear_youtube_channel_url
                    {
                        Some(None)
                    } else {
                        youtube_channel_url.map(Some)
                    };
                    podcast_feed_cli::handle_edit(
                        &pool,
                        id,
                        resolved_speed,
                        silence_removal,
                        transcription,
                        resolved_max_eps,
                        resolved_max_age,
                        check_interval,
                        sponsorblock,
                        sponsorblock_categories,
                        resolved_youtube_url,
                    )
                    .await?;
                }
                PodcastFeedAction::Cleanup { feed_id, dry_run } => {
                    podcast_feed_cli::handle_cleanup(&pool, &cfg, feed_id, dry_run).await?;
                }
                PodcastFeedAction::Untracked => {
                    interlude::podcast_untracked::run(&pool, &cfg.podcast_config.media_dir).await?;
                }
                PodcastFeedAction::Reprocess {
                    feed_id,
                    episode_id,
                    dry_run,
                } => {
                    podcast_feed_cli::handle_reprocess(&pool, feed_id, episode_id, dry_run).await?;
                }
            }
        }
        Command::PodcastUpdate { dry_run, mix } => {
            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;
            let nd = NavidromeClient::new(&cfg)?;
            let owner = interlude::users::ensure_owner(&pool, &nd, &cfg.navidrome_username).await?;

            // Resolve the target mix (named or default)
            let podcast_mix = match mix {
                Some(ref name) => podcast_config::get_mix_by_name(&pool, owner.id, name)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("mix not found: '{}'", name))?,
                None => podcast_config::get_default_mix(&pool, owner.id).await?,
            };

            let result =
                podcast::update_podcast_playlist_for_mix(&nd, &pool, &podcast_mix, dry_run).await?;

            if dry_run {
                println!(
                    "Dry run - podcast playlist preview (mix: '{}'):",
                    podcast_mix.name
                );
                println!("  Playlist name: {}", result.playlist_name);
                println!("  Podcast episodes: {}", result.podcast_tracks);
                println!("  Music tracks: {}", result.music_tracks);
                println!("  Total blended: {}", result.total_tracks);
                println!(
                    "  Blend ratio: {}M:{}P",
                    podcast_mix.blend_ratio_music, podcast_mix.blend_ratio_podcast
                );
                println!("  Lead-in: {}", podcast_mix.blend_lead_in);
                for w in &result.warnings {
                    println!("  Warning: {}", w);
                }
            } else {
                println!("Podcast playlist updated (mix: '{}'):", podcast_mix.name);
                println!(
                    "  Playlist: {} ({})",
                    result.playlist_name, result.playlist_id
                );
                println!("  Podcast episodes: {}", result.podcast_tracks);
                println!("  Music tracks: {}", result.music_tracks);
                println!("  Total tracks: {}", result.total_tracks);
                for w in &result.warnings {
                    println!("  Warning: {}", w);
                }
            }
        }
        Command::PurgeMissing { confirm } => {
            use crate::common::navidrome::{PurgeMode, PurgeOutcome};
            let nd = NavidromeClient::new(&cfg)?;
            let mode = if confirm {
                PurgeMode::Live
            } else {
                PurgeMode::DryRun
            };
            let lib = &cfg.podcast_config.navidrome_library_path;
            match nd
                .purge_missing_files(lib, mode, cfg.podcast_config.missing_purge_max, None)
                .await?
            {
                PurgeOutcome::NothingMissing | PurgeOutcome::Disabled => {
                    println!("No missing records in library {lib}");
                }
                PurgeOutcome::WouldPurge(paths) => {
                    println!("{} missing record(s) in library {lib}:", paths.len());
                    for p in &paths {
                        println!("  {p}");
                    }
                    println!("Re-run with --confirm to delete them.");
                }
                PurgeOutcome::Refused { candidates, max } => {
                    println!(
                        "{candidates} records are missing, above the safety cap of {max}. \
                         If the NAS is mounted and this is expected, raise NAVIDROME_PURGE_MISSING_MAX."
                    );
                }
                PurgeOutcome::Purged(paths) => {
                    println!(
                        "Purged {} missing record(s) from library {lib}",
                        paths.len()
                    );
                }
            }
        }
        Command::PodcastMarkPlayed { track_ids } => {
            if track_ids.is_empty() {
                println!("No track IDs provided. Use --track-ids id1,id2,...");
                return Ok(());
            }

            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;
            let nd = NavidromeClient::new(&cfg)?;
            let owner = interlude::users::ensure_owner(&pool, &nd, &cfg.navidrome_username).await?;

            let removed = podcast::mark_episodes_played(&nd, &pool, owner.id, &track_ids).await?;
            println!("Marked {} track(s) as played", track_ids.len());
            println!("Removed {} track(s) from podcast playlist", removed);
        }
        Command::Migrate => {
            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;
            let versions: Vec<i64> =
                sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                    .fetch_all(&pool)
                    .await?;
            let versions: Vec<String> = versions.iter().map(i64::to_string).collect();
            println!("applied: {}", versions.join(", "));
        }
        Command::Serve { port } => {
            // First, so a missing key fails start-up before any side effect.
            let secret = web::parse_secret_key(std::env::var_os("INTERLUDE_SECRET_KEY"))?;
            let api_key = web::parse_api_key(std::env::var_os("INTERLUDE_API_KEY"))?;
            let pool = crate::common::db::connect(&cfg).await?;
            crate::common::db::migrate(&pool).await?;
            let nd = NavidromeClient::new(&cfg)?;
            let owner = interlude::users::ensure_owner(&pool, &nd, &cfg.navidrome_username).await?;

            let state = web::state::AppState::new(pool, cfg, secret, owner, api_key);
            let router = web::create_router(state);

            let addr = std::net::SocketAddr::from(([0, 0, 0, 0], port));
            println!("Starting web server at http://localhost:{}", port);

            let listener = tokio::net::TcpListener::bind(addr).await?;
            axum::serve(listener, router).await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrate_subcommand_parses() {
        assert!(Cli::try_parse_from(["interlude", "migrate"]).is_ok());
    }
}
