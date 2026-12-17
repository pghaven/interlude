#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
//! SponsorBlock API client for querying podcast ad skip segments.
//! Queries sponsor.ajay.app/api/skipSegments per YouTube video ID.
//! Results are cached in podcast_episodes.sponsorblock_segments.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tracing::{debug, info, warn};

const SPONSORBLOCK_API: &str = "https://sponsor.ajay.app/api/skipSegments";

/// A single skip segment returned by the SponsorBlock API.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Segment {
    /// [start_seconds, end_seconds]
    pub segment: [f64; 2],
    pub category: String,
    #[serde(rename = "UUID")]
    pub uuid: String,
}

impl Segment {
    pub fn start(&self) -> f64 {
        self.segment[0]
    }
    pub fn end(&self) -> f64 {
        self.segment[1]
    }
}

/// Filter segments to only those whose category is in the allowed list.
pub fn filter_segments_by_category(segments: &[Segment], categories: &[String]) -> Vec<Segment> {
    segments
        .iter()
        .filter(|s| categories.contains(&s.category))
        .cloned()
        .collect()
}

/// Result of a SponsorBlock API lookup.
pub enum LookupResult {
    /// Segments found and filtered by category (may be empty if none matched categories).
    Found(Vec<Segment>),
    /// YouTube video exists but SponsorBlock has no community data (HTTP 404).
    NotFound,
    /// Network or parse error — caller should retry next cycle.
    NetworkError(anyhow::Error),
}

/// Query the SponsorBlock API for skip segments for a YouTube video.
pub async fn lookup_segments(video_id: &str, categories: &[String]) -> LookupResult {
    if categories.is_empty() {
        return LookupResult::Found(vec![]);
    }

    let cats_json = match serde_json::to_string(categories) {
        Ok(j) => j,
        Err(e) => return LookupResult::NetworkError(e.into()),
    };

    let url = format!(
        "{}?videoID={}&categories={}",
        SPONSORBLOCK_API, video_id, cats_json
    );
    debug!("SponsorBlock query: {}", url);

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .user_agent("interlude/0.1")
        .build()
    {
        Ok(c) => c,
        Err(e) => return LookupResult::NetworkError(e.into()),
    };

    match client.get(&url).send().await {
        Ok(resp) if resp.status().as_u16() == 404 => LookupResult::NotFound,
        Ok(resp) if resp.status().is_success() => match resp.json::<Vec<Segment>>().await {
            Ok(segs) => {
                let filtered = filter_segments_by_category(&segs, categories);
                LookupResult::Found(filtered)
            }
            Err(e) => LookupResult::NetworkError(e.into()),
        },
        Ok(resp) => {
            LookupResult::NetworkError(anyhow::anyhow!("SponsorBlock returned {}", resp.status()))
        }
        Err(e) => LookupResult::NetworkError(e.into()),
    }
}

/// Query SponsorBlock for all staged episodes with a youtube_video_id and cache results.
pub async fn process_pending_sponsorblock(pool: &PgPool) -> Result<()> {
    #[derive(sqlx::FromRow)]
    struct EpRow {
        id: i32,
        youtube_video_id: Option<String>,
        title: Option<String>,
        feed_id: i32,
    }

    #[derive(sqlx::FromRow)]
    struct FeedSbSettings {
        sponsorblock_categories: Vec<String>,
    }

    let episodes: Vec<EpRow> = sqlx::query_as(
        r#"SELECT id, youtube_video_id, title, feed_id
           FROM podcast_episodes
           WHERE status = 'staged'
             AND sponsorblock_status = 'pending'
             AND youtube_video_id IS NOT NULL
             AND feed_id IN (
               SELECT id FROM podcast_feeds WHERE sponsorblock_enabled = true
             )"#,
    )
    .fetch_all(pool)
    .await
    .context("Failed to query staged episodes for SponsorBlock lookup")?;

    if episodes.is_empty() {
        return Ok(());
    }

    info!(
        "SponsorBlock lookup for {} staged episode(s)",
        episodes.len()
    );

    for ep in episodes {
        let video_id = match &ep.youtube_video_id {
            Some(id) => id.clone(),
            None => continue,
        };

        let settings: FeedSbSettings =
            sqlx::query_as("SELECT sponsorblock_categories FROM podcast_feeds WHERE id = $1")
                .bind(ep.feed_id)
                .fetch_one(pool)
                .await
                .context("Failed to fetch feed SponsorBlock categories")?;

        match lookup_segments(&video_id, &settings.sponsorblock_categories).await {
            LookupResult::Found(segs) => {
                let segments_json =
                    serde_json::to_value(&segs).unwrap_or(serde_json::Value::Array(vec![]));
                sqlx::query(
                    r#"UPDATE podcast_episodes
                       SET sponsorblock_status = 'found',
                           sponsorblock_segments = $1
                       WHERE id = $2"#,
                )
                .bind(&segments_json)
                .bind(ep.id)
                .execute(pool)
                .await
                .context("Failed to update sponsorblock segments")?;
                info!(
                    episode_id = ep.id,
                    segments = segs.len(),
                    "SponsorBlock: {} segment(s) found for '{}'",
                    segs.len(),
                    ep.title.as_deref().unwrap_or("untitled")
                );
            }
            LookupResult::NotFound => {
                sqlx::query(
                    "UPDATE podcast_episodes SET sponsorblock_status = 'not_found' WHERE id = $1",
                )
                .bind(ep.id)
                .execute(pool)
                .await
                .context("Failed to update sponsorblock status to not_found")?;
                debug!(
                    episode_id = ep.id,
                    "SponsorBlock: no data for video {}", video_id
                );
            }
            LookupResult::NetworkError(e) => {
                // Leave status as 'pending' — will retry next worker cycle
                warn!(
                    episode_id = ep.id,
                    "SponsorBlock network error for video {}: {:#}", video_id, e
                );
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_seg(start: f64, end: f64, category: &str) -> Segment {
        Segment {
            segment: [start, end],
            category: category.to_string(),
            uuid: "test-uuid".to_string(),
        }
    }

    #[test]
    fn test_filter_segments_keeps_matching_category() {
        let segs = vec![
            make_seg(0.0, 30.0, "sponsor"),
            make_seg(100.0, 110.0, "intro"),
            make_seg(200.0, 215.0, "selfpromo"),
        ];
        let cats = vec!["sponsor".to_string(), "selfpromo".to_string()];
        let filtered = filter_segments_by_category(&segs, &cats);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].category, "sponsor");
        assert_eq!(filtered[1].category, "selfpromo");
    }

    #[test]
    fn test_filter_segments_empty_categories() {
        let segs = vec![make_seg(0.0, 30.0, "sponsor")];
        let filtered = filter_segments_by_category(&segs, &[]);
        assert!(filtered.is_empty());
    }

    #[test]
    fn test_filter_segments_no_match() {
        let segs = vec![make_seg(0.0, 30.0, "intro")];
        let cats = vec!["sponsor".to_string()];
        let filtered = filter_segments_by_category(&segs, &cats);
        assert!(filtered.is_empty());
    }

    #[test]
    fn test_segment_start_end() {
        let seg = make_seg(12.5, 45.3, "sponsor");
        assert!((seg.start() - 12.5).abs() < 0.001);
        assert!((seg.end() - 45.3).abs() < 0.001);
    }
}
