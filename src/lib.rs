pub mod common;
#[cfg(test)]
mod db_tests;
pub mod episode_hides;
#[cfg(test)]
mod no_music_tables;
pub mod podcast;
pub mod podcast_config;
pub mod podcast_download_models;
pub mod podcast_feed_cli;
pub mod podcast_feed_parser;
pub mod podcast_feed_removal;
pub mod podcast_mix_cli;
pub mod podcast_pending_purge;
pub mod podcast_untracked;
pub mod podcast_worker_audio;
pub mod podcast_worker_cleanup;
pub mod podcast_worker_download;
pub mod podcast_worker_feed;
pub mod podcast_worker_housekeeping;
pub mod podcast_worker_navidrome;
pub mod podcast_worker_processing;
pub mod podcast_worker_renumbering;
pub mod podcast_worker_reprocess;
pub mod podcast_worker_sponsorblock;
pub mod podcast_worker_transcription;
pub mod podcast_worker_youtube;
pub mod sessions;
pub mod users;
pub mod web;
pub mod worker_phases;

use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub enum PodcastMixAction {
    /// List all mixes
    List,

    /// Create a new mix
    Create {
        /// Mix name
        #[arg(long)]
        name: String,
        /// Source music playlist ID
        #[arg(long, default_value = "")]
        music_playlist_id: String,
        /// Output playlist name in Navidrome
        #[arg(long, default_value = "Podcasts - Daily Drive")]
        playlist_name: String,
        /// Blend ratio as M:P (e.g., 1:3 = 1 music track per 3 podcast episodes)
        #[arg(long, default_value = "1:3")]
        blend_ratio: String,
        /// Number of podcast episodes before cycling begins
        #[arg(long, default_value_t = 4)]
        lead_in: i32,
    },

    /// Delete a mix (not allowed on the default mix)
    Delete {
        #[arg(long)]
        name: String,
    },

    /// Update a mix setting
    Set {
        #[arg(long)]
        name: String,
        /// Key: playlist-name, music-playlist-id, blend-ratio (M:P), lead-in
        #[arg(long)]
        key: String,
        #[arg(long)]
        value: String,
    },

    /// Set a mix as the default
    #[command(name = "set-default")]
    SetDefault {
        #[arg(long)]
        name: String,
    },

    /// Add a global subscription to a mix
    #[command(name = "add-podcast")]
    AddPodcast {
        #[arg(long)]
        mix: String,
        /// Subscription ID from `podcast-config list`
        #[arg(long)]
        subscription_id: i32,
        /// Section for this subscription: headline, roundrobin, or discovery. Default: headline.
        #[arg(long, default_value = "headline")]
        section: String,
    },

    /// Remove a subscription from a mix
    #[command(name = "remove-podcast")]
    RemovePodcast {
        #[arg(long)]
        mix: String,
        #[arg(long)]
        subscription_id: i32,
    },

    /// Enable a subscription within a mix
    #[command(name = "enable-podcast")]
    EnablePodcast {
        #[arg(long)]
        mix: String,
        #[arg(long)]
        subscription_id: i32,
    },

    /// Disable a subscription within a mix
    #[command(name = "disable-podcast")]
    DisablePodcast {
        #[arg(long)]
        mix: String,
        #[arg(long)]
        subscription_id: i32,
    },

    /// Reorder subscriptions within a mix
    Reorder {
        #[arg(long)]
        mix: String,
        /// Comma-separated subscription IDs in desired order
        #[arg(long)]
        order: String,
    },
}

#[cfg(test)]
mod tests {
    #[test]
    fn database_tests_follow_the_rules() {
        crate::common::test_db::check_db_test_source("db_tests.rs", include_str!("db_tests.rs"));
    }
}
