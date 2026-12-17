#![allow(dead_code)] // Worker-only module — used by interlude-worker binary only, not interlude binary
use anyhow::{bail, Context, Result};

const SILENCE_FILTER: &str = "silenceremove=stop_periods=-1:stop_duration=0.5:stop_threshold=-50dB";

const SPEED_EPSILON: f32 = 0.001;

pub fn validate_speed(speed: f32) -> Result<f32> {
    if !(0.5..=3.0).contains(&speed) {
        bail!(
            "Playback speed must be between 0.5x and 3.0x, got {:.2}x",
            speed
        );
    }
    Ok(speed)
}

fn build_atempo_filters(speed: f32) -> Vec<String> {
    let mut filters = Vec::new();
    let mut remaining = speed;
    while remaining > 2.0 + SPEED_EPSILON {
        filters.push("atempo=2.00".to_string());
        remaining /= 2.0;
    }
    filters.push(format!("atempo={:.2}", remaining));
    filters
}

pub fn build_filter_chain(speed: Option<f32>, silence_removal: bool) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    if silence_removal {
        parts.push(SILENCE_FILTER.to_string());
    }

    if let Some(s) = speed {
        if (s - 1.0).abs() > SPEED_EPSILON {
            parts.extend(build_atempo_filters(s));
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join(","))
    }
}

fn temp_output_path(staged_path: &str) -> String {
    if let Some(dot_pos) = staged_path.rfind('.') {
        let (base, ext) = staged_path.split_at(dot_pos);
        format!("{}.processing{}", base, ext)
    } else {
        format!("{}.processing.mp3", staged_path)
    }
}

pub async fn process_audio(
    staged_path: &str,
    speed: Option<f32>,
    silence_removal: bool,
) -> Result<()> {
    let filter_chain = match build_filter_chain(speed, silence_removal) {
        None => return Ok(()), // Nothing to do
        Some(chain) => chain,
    };

    let output_path = temp_output_path(staged_path);

    let output = tokio::process::Command::new("ffmpeg")
        .args([
            "-i",
            staged_path,
            "-filter:a",
            &filter_chain,
            "-y",
            &output_path,
        ])
        .output()
        .await
        .context("Failed to spawn ffmpeg — is it installed?")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = tokio::fs::remove_file(&output_path).await;
        bail!(
            "ffmpeg exited with error: {}",
            stderr.lines().last().unwrap_or("unknown")
        );
    }

    // Both paths are in the same staging dir — same filesystem, rename is safe
    tokio::fs::rename(&output_path, staged_path)
        .await
        .context("Failed to replace staged file with processed version")?;

    Ok(())
}

/// Build an FFmpeg -filter_complex string to cut out sponsor segments.
/// `segments` is a list of (start_sec, end_sec) time ranges to REMOVE.
/// Returns `Some((filter_complex_string, num_kept_segments))` or `None` if no segments.
/// The filter keeps all audio EXCEPT the specified cut ranges.
pub fn build_sponsorblock_filter_complex(segments: &[(f64, f64)]) -> Option<(String, usize)> {
    if segments.is_empty() {
        return None;
    }

    // Sort cuts by start time
    let mut sorted = segments.to_vec();
    sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // Build kept time ranges: gaps between cuts
    let mut kept: Vec<(f64, Option<f64>)> = Vec::new(); // (start, end_or_none_for_open)
    let mut pos = 0.0f64;

    for (cut_start, cut_end) in &sorted {
        if *cut_start > pos + 0.001 {
            kept.push((pos, Some(*cut_start)));
        }
        if *cut_end > pos {
            pos = *cut_end;
        }
    }
    // Final segment from last cut to end of file
    kept.push((pos, None));

    let n = kept.len();
    if n == 0 {
        return None;
    }

    let mut parts: Vec<String> = Vec::new();

    for (i, (start, end)) in kept.iter().enumerate() {
        let trim = match end {
            Some(e) => format!(
                "[0:a]atrim={start}:{end},asetpts=PTS-STARTPTS[s{i}]",
                start = start,
                end = e,
                i = i
            ),
            None => format!(
                "[0:a]atrim=start={start},asetpts=PTS-STARTPTS[s{i}]",
                start = start,
                i = i
            ),
        };
        parts.push(trim);
    }

    // Concat all kept segments into a single output stream
    let inputs: String = (0..n)
        .map(|i| format!("[s{}]", i))
        .collect::<Vec<_>>()
        .join("");
    parts.push(format!("{}concat=n={}:v=0:a=1[outa]", inputs, n));

    Some((parts.join(";"), n))
}

/// Apply SponsorBlock segment cuts to a staged audio file in-place.
/// `segments` is a list of (start_sec, end_sec) time ranges to REMOVE.
/// Returns Ok(()) if no segments (nothing to do) or if cuts were applied successfully.
pub async fn apply_sponsorblock_cuts(staged_path: &str, segments: &[(f64, f64)]) -> Result<()> {
    let (filter, _n) = match build_sponsorblock_filter_complex(segments) {
        None => return Ok(()),
        Some(f) => f,
    };

    let output_path = temp_output_path(staged_path);

    let output = tokio::process::Command::new("ffmpeg")
        .args([
            "-i",
            staged_path,
            "-filter_complex",
            &filter,
            "-map",
            "[outa]",
            "-y",
            &output_path,
        ])
        .output()
        .await
        .context("Failed to spawn ffmpeg for SponsorBlock cuts")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = tokio::fs::remove_file(&output_path).await;
        bail!(
            "ffmpeg SponsorBlock cut failed: {}",
            stderr.lines().last().unwrap_or("unknown error")
        );
    }

    tokio::fs::rename(&output_path, staged_path)
        .await
        .context("Failed to replace staged file after SponsorBlock cuts")?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_speed_valid_range() {
        assert!(validate_speed(0.5).is_ok());
        assert!(validate_speed(1.0).is_ok());
        assert!(validate_speed(1.5).is_ok());
        assert!(validate_speed(2.0).is_ok());
        assert!(validate_speed(3.0).is_ok());
    }

    #[test]
    fn test_validate_speed_out_of_range() {
        assert!(validate_speed(0.4).is_err());
        assert!(validate_speed(3.1).is_err());
        assert!(validate_speed(0.0).is_err());
        assert!(validate_speed(-1.0).is_err());
    }

    #[test]
    fn test_filter_chain_none_no_silence() {
        assert_eq!(build_filter_chain(None, false), None);
    }

    #[test]
    fn test_filter_chain_speed_1_0_no_silence() {
        assert_eq!(build_filter_chain(Some(1.0), false), None);
    }

    #[test]
    fn test_filter_chain_speed_only() {
        assert_eq!(
            build_filter_chain(Some(1.5), false),
            Some("atempo=1.50".to_string())
        );
    }

    #[test]
    fn test_filter_chain_silence_only() {
        assert_eq!(
            build_filter_chain(None, true),
            Some(SILENCE_FILTER.to_string())
        );
    }

    #[test]
    fn test_filter_chain_speed_and_silence() {
        assert_eq!(
            build_filter_chain(Some(1.5), true),
            Some(format!("{},atempo=1.50", SILENCE_FILTER))
        );
    }

    #[test]
    fn test_filter_chain_high_speed_chained() {
        assert_eq!(
            build_filter_chain(Some(2.5), false),
            Some("atempo=2.00,atempo=1.25".to_string())
        );
    }

    #[test]
    fn test_filter_chain_max_speed_chained() {
        assert_eq!(
            build_filter_chain(Some(3.0), false),
            Some("atempo=2.00,atempo=1.50".to_string())
        );
    }

    #[test]
    fn test_filter_chain_slow_speed() {
        assert_eq!(
            build_filter_chain(Some(0.75), false),
            Some("atempo=0.75".to_string())
        );
    }

    #[test]
    fn test_temp_output_path_preserves_mp3_extension() {
        assert_eq!(
            temp_output_path("/tmp/podcast-staging/9/236018.mp3"),
            "/tmp/podcast-staging/9/236018.processing.mp3"
        );
    }

    #[test]
    fn test_temp_output_path_preserves_m4a_extension() {
        assert_eq!(
            temp_output_path("/tmp/podcast-staging/9/236018.m4a"),
            "/tmp/podcast-staging/9/236018.processing.m4a"
        );
    }

    #[test]
    fn test_temp_output_path_no_extension_defaults_to_mp3() {
        assert_eq!(
            temp_output_path("/tmp/podcast-staging/9/236018"),
            "/tmp/podcast-staging/9/236018.processing.mp3"
        );
    }

    #[test]
    fn test_build_sponsorblock_filter_single_segment_middle() {
        // Cut segment [12.3, 45.6] — keeps [0, 12.3) and [45.6, end)
        let segs = vec![(12.3f64, 45.6f64)];
        let result = build_sponsorblock_filter_complex(&segs);
        assert!(result.is_some());
        let (filter, n) = result.unwrap();
        assert_eq!(n, 2); // two kept segments
        assert!(
            filter.contains("atrim=0:12.3") || filter.contains("atrim=0.0:12.3"),
            "filter: {}",
            filter
        );
        assert!(filter.contains("atrim=start=45.6"), "filter: {}", filter);
    }

    #[test]
    fn test_build_sponsorblock_filter_two_segments() {
        // Cut [10, 30] and [60, 80] — keeps [0,10), [30,60), [80,end)
        let segs = vec![(10.0f64, 30.0f64), (60.0f64, 80.0f64)];
        let result = build_sponsorblock_filter_complex(&segs);
        assert!(result.is_some());
        let (filter, n) = result.unwrap();
        assert_eq!(n, 3); // three kept segments
        assert!(
            filter.contains("atrim=0:10") || filter.contains("atrim=0.0:10.0"),
            "filter: {}",
            filter
        );
        assert!(filter.contains("atrim=30"), "filter: {}", filter);
        assert!(filter.contains("atrim=start=80"), "filter: {}", filter);
    }

    #[test]
    fn test_build_sponsorblock_filter_empty_segments() {
        let result = build_sponsorblock_filter_complex(&[]);
        assert!(result.is_none());
    }
}
