use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rss::Channel;

use crate::podcast_download_models::{EpisodeMetadata, FeedMetadata};

/// Parse RSS feed XML and extract feed metadata
pub fn parse_feed_metadata(xml: &str) -> Result<FeedMetadata> {
    let channel = Channel::read_from(xml.as_bytes()).context("Failed to parse RSS feed")?;

    // Extract publisher from itunes:author extension or managing_editor
    let publisher = channel
        .itunes_ext()
        .and_then(|ext| ext.author.clone())
        .or_else(|| channel.managing_editor().map(String::from))
        .unwrap_or_else(|| "Unknown Publisher".to_string());

    // Extract artwork from itunes:image
    let artwork_url = channel.itunes_ext().and_then(|ext| ext.image.clone());

    Ok(FeedMetadata {
        title: channel.title().to_string(),
        publisher,
        description: Some(channel.description().to_string()),
        artwork_url,
    })
}

/// Parse RSS feed XML and extract all episodes
pub fn parse_episodes(xml: &str) -> Result<Vec<EpisodeMetadata>> {
    let channel = Channel::read_from(xml.as_bytes()).context("Failed to parse RSS feed")?;

    let mut episodes = Vec::new();

    for item in channel.items() {
        // Only include items with guid and enclosure (audio URL)
        let guid = match item.guid() {
            Some(g) => g.value().to_string(),
            None => continue, // Skip items without guid
        };

        let audio_url = match item.enclosure() {
            Some(enc) => enc.url().to_string(),
            None => continue, // Skip items without enclosure
        };

        let title = item.title().unwrap_or("Untitled Episode").to_string();

        let description = item.description().map(String::from);

        // Parse pubDate
        let published_at = item.pub_date().and_then(parse_rfc2822_date);

        // Parse duration from itunes:duration (supports HH:MM:SS, MM:SS, or seconds)
        let duration_seconds = item
            .itunes_ext()
            .and_then(|ext| ext.duration.as_ref())
            .and_then(|dur| parse_duration(dur));

        // Extract per-episode artwork from <itunes:image> or <media:thumbnail>
        let artwork_url = item
            .itunes_ext()
            .and_then(|ext| ext.image.clone())
            .or_else(|| {
                item.extensions()
                    .get("media")
                    .and_then(|m| m.get("thumbnail"))
                    .and_then(|items| items.first())
                    .and_then(|e| e.attrs().get("url"))
                    .map(String::from)
            });

        episodes.push(EpisodeMetadata {
            guid,
            title,
            description,
            audio_url,
            published_at,
            duration_seconds,
            artwork_url,
        });
    }

    Ok(episodes)
}

/// Parse RFC2822 date format (used in RSS pubDate)
fn parse_rfc2822_date(date_str: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(date_str)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

/// Parse duration from itunes:duration field
/// Supports formats: HH:MM:SS, MM:SS, or just seconds
fn parse_duration(duration_str: &str) -> Option<i32> {
    let parts: Vec<&str> = duration_str.split(':').collect();

    match parts.len() {
        // Just seconds: "3600"
        1 => duration_str.parse::<i32>().ok(),
        // MM:SS: "60:30"
        2 => {
            let minutes = parts[0].parse::<i32>().ok()?;
            let seconds = parts[1].parse::<i32>().ok()?;
            Some(minutes * 60 + seconds)
        }
        // HH:MM:SS: "1:30:45"
        3 => {
            let hours = parts[0].parse::<i32>().ok()?;
            let minutes = parts[1].parse::<i32>().ok()?;
            let seconds = parts[2].parse::<i32>().ok()?;
            Some(hours * 3600 + minutes * 60 + seconds)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Datelike;

    const SAMPLE_RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
    <channel>
        <title>Test Podcast</title>
        <description>A test podcast feed</description>
        <managingEditor>editor@example.com (Managing Editor)</managingEditor>
        <itunes:author>Test Publisher</itunes:author>
        <itunes:image href="https://example.com/artwork.jpg"/>

        <item>
            <guid>ep-001</guid>
            <title>Episode 1</title>
            <description>First episode</description>
            <enclosure url="https://example.com/ep1.mp3" type="audio/mpeg" length="12345678"/>
            <pubDate>Mon, 15 Jan 2024 12:00:00 GMT</pubDate>
            <itunes:duration>45:30</itunes:duration>
        </item>

        <item>
            <guid>ep-002</guid>
            <title>Episode 2</title>
            <description>Second episode with HH:MM:SS duration</description>
            <enclosure url="https://example.com/ep2.mp3" type="audio/mpeg" length="23456789"/>
            <pubDate>Mon, 22 Jan 2024 12:00:00 GMT</pubDate>
            <itunes:duration>1:15:45</itunes:duration>
        </item>

        <item>
            <guid>ep-003</guid>
            <title>Episode 3</title>
            <description>Third episode with seconds-only duration</description>
            <enclosure url="https://example.com/ep3.mp3" type="audio/mpeg" length="34567890"/>
            <pubDate>Mon, 29 Jan 2024 12:00:00 GMT</pubDate>
            <itunes:duration>3600</itunes:duration>
        </item>

        <item>
            <title>Episode without GUID</title>
            <description>This should be skipped</description>
            <enclosure url="https://example.com/ep-no-guid.mp3" type="audio/mpeg" length="12345"/>
            <pubDate>Mon, 05 Feb 2024 12:00:00 GMT</pubDate>
        </item>

        <item>
            <guid>ep-005</guid>
            <title>Episode without enclosure</title>
            <description>This should also be skipped</description>
            <pubDate>Mon, 12 Feb 2024 12:00:00 GMT</pubDate>
        </item>
    </channel>
</rss>"#;

    #[test]
    fn test_parse_feed_metadata() {
        let metadata = parse_feed_metadata(SAMPLE_RSS).expect("Failed to parse feed metadata");

        assert_eq!(metadata.title, "Test Podcast");
        assert_eq!(metadata.publisher, "Test Publisher");
        assert_eq!(
            metadata.description,
            Some("A test podcast feed".to_string())
        );
        assert_eq!(
            metadata.artwork_url,
            Some("https://example.com/artwork.jpg".to_string())
        );
    }

    #[test]
    fn test_parse_feed_metadata_fallback_publisher() {
        // Feed without itunes:author should fall back to managingEditor
        let rss_without_itunes = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
    <channel>
        <title>Minimal Podcast</title>
        <description>A minimal feed</description>
        <managingEditor>editor@example.com (Editor Name)</managingEditor>
    </channel>
</rss>"#;

        let metadata = parse_feed_metadata(rss_without_itunes).expect("Failed to parse feed");
        assert_eq!(metadata.publisher, "editor@example.com (Editor Name)");
    }

    #[test]
    fn test_parse_episodes() {
        let episodes = parse_episodes(SAMPLE_RSS).expect("Failed to parse episodes");

        // Should only get 3 episodes (ones with both guid and enclosure)
        assert_eq!(episodes.len(), 3);

        // Check first episode (MM:SS duration)
        assert_eq!(episodes[0].guid, "ep-001");
        assert_eq!(episodes[0].title, "Episode 1");
        assert_eq!(episodes[0].description, Some("First episode".to_string()));
        assert_eq!(episodes[0].audio_url, "https://example.com/ep1.mp3");
        assert_eq!(episodes[0].duration_seconds, Some(45 * 60 + 30)); // 2730 seconds
        assert!(episodes[0].published_at.is_some());

        // Check second episode (HH:MM:SS duration)
        assert_eq!(episodes[1].guid, "ep-002");
        assert_eq!(episodes[1].duration_seconds, Some(3600 + 15 * 60 + 45)); // 4545 seconds

        // Check third episode (seconds-only duration)
        assert_eq!(episodes[2].guid, "ep-003");
        assert_eq!(episodes[2].duration_seconds, Some(3600));
    }

    #[test]
    fn test_parse_duration_formats() {
        // MM:SS format
        assert_eq!(parse_duration("45:30"), Some(2730));

        // HH:MM:SS format
        assert_eq!(parse_duration("1:15:45"), Some(4545));

        // Seconds only
        assert_eq!(parse_duration("3600"), Some(3600));

        // Edge cases
        assert_eq!(parse_duration("0:00"), Some(0));
        assert_eq!(parse_duration("0:0:0"), Some(0));

        // Invalid formats
        assert_eq!(parse_duration("invalid"), None);
        assert_eq!(parse_duration("1:2:3:4"), None);
        assert_eq!(parse_duration(""), None);
    }

    #[test]
    fn test_parse_rfc2822_date() {
        let date = parse_rfc2822_date("Mon, 15 Jan 2024 12:00:00 GMT");
        assert!(date.is_some());

        let date = date.unwrap();
        assert_eq!(date.year(), 2024);
        assert_eq!(date.month(), 1);
        assert_eq!(date.day(), 15);

        // Invalid date should return None
        assert!(parse_rfc2822_date("invalid date").is_none());
    }

    #[test]
    fn test_episode_filtering() {
        // Episodes without guid or enclosure should be filtered out
        let episodes = parse_episodes(SAMPLE_RSS).expect("Failed to parse episodes");

        // Verify ep-004 (no guid) and ep-005 (no enclosure) are not included
        assert!(!episodes.iter().any(|e| e.title.contains("without GUID")));
        assert!(!episodes
            .iter()
            .any(|e| e.title.contains("without enclosure")));
    }

    #[test]
    fn test_parse_episode_artwork_itunes() {
        let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
    <channel>
        <title>Art Podcast</title>
        <description>Test</description>
        <item>
            <guid>art-ep-001</guid>
            <title>Art Episode</title>
            <enclosure url="https://example.com/ep.mp3" type="audio/mpeg" length="1000"/>
            <itunes:image href="https://example.com/episode-art.jpg"/>
        </item>
    </channel>
</rss>"#;

        let episodes = parse_episodes(rss).expect("failed to parse");
        assert_eq!(episodes.len(), 1);
        assert_eq!(
            episodes[0].artwork_url,
            Some("https://example.com/episode-art.jpg".to_string())
        );
    }

    #[test]
    fn test_parse_episode_artwork_absent() {
        // The existing SAMPLE_RSS has no per-episode artwork
        let episodes = parse_episodes(SAMPLE_RSS).expect("failed to parse");
        assert!(episodes.iter().all(|e| e.artwork_url.is_none()));
    }
}
