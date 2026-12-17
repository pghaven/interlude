// All fields in these structs are populated by sqlx FromRow deserialization
// and may not be directly read in Rust code.
#![allow(dead_code)]

use chrono::{DateTime, Utc};
use sqlx::FromRow;

/// Database model for podcast feed subscriptions
#[derive(Debug, Clone, FromRow)]
pub struct PodcastFeed {
    pub id: i32,
    pub rss_url: String,
    pub title: Option<String>,
    pub publisher: Option<String>,
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    pub check_interval_minutes: i32,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub retry_count: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub max_episodes_override: Option<i32>,
    pub max_age_days_override: Option<i32>,
    pub playback_speed: Option<f32>,
    pub silence_removal_enabled: bool,
    pub transcription_enabled: bool,
    pub youtube_channel_url: Option<String>,
    pub sponsorblock_enabled: bool,
    pub sponsorblock_categories: Vec<String>,
    pub remove_requested_at: Option<DateTime<Utc>>,
}

/// Database model for podcast episodes
#[derive(Debug, Clone, FromRow)]
pub struct PodcastEpisode {
    pub id: i32,
    pub feed_id: i32,
    pub guid: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub audio_url: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub downloaded_at: Option<DateTime<Utc>>,
    pub duration_seconds: Option<i32>,
    pub file_size_bytes: Option<i64>,
    pub status: String,
    pub staging_path: Option<String>,
    pub final_path: Option<String>,
    pub navidrome_track_id: Option<String>,
    pub retry_count: i32,
    pub error_message: Option<String>,
    pub artwork_url: Option<String>, // NEW: per-episode artwork
    pub transcript_status: Option<String>,
    pub transcript_error: Option<String>,
    pub youtube_video_id: Option<String>,
    pub sponsorblock_status: Option<String>,
    pub sponsorblock_segments: Option<serde_json::Value>,
    pub original_path: Option<String>,
    pub processing_settings_hash: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// RSS feed metadata (parsed from feed)
#[derive(Debug, Clone)]
pub struct FeedMetadata {
    pub title: String,
    pub publisher: String,
    pub description: Option<String>,
    pub artwork_url: Option<String>,
}

/// Episode metadata (parsed from RSS item)
#[derive(Debug, Clone)]
pub struct EpisodeMetadata {
    pub guid: String,
    pub title: String,
    pub description: Option<String>,
    pub audio_url: String,
    pub published_at: Option<DateTime<Utc>>,
    pub duration_seconds: Option<i32>,
    pub artwork_url: Option<String>, // NEW: per-episode artwork from RSS
}
