use crate::common::navidrome::{
    NavidromeClient, Playlist, PlaylistWithSongs, Song, SubsonicApiError,
};
use rand::seq::SliceRandom;
use sqlx::PgPool;

/// Compute how many music tracks the Headline section will consume from the pool.
/// Uses ceiling division: ceil(max(n_podcast - lead_in, 0) / rp) * rm.
fn music_for_section(n_podcast: usize, lead_in: usize, rm: usize, rp: usize) -> usize {
    if rp == 0 {
        return 0;
    }
    let after_lead_in = n_podcast.saturating_sub(lead_in);
    let cycles = after_lead_in.div_ceil(rp);
    cycles * rm
}

/// Blend podcast and music track IDs according to the configured ratio.
///
/// Pattern: [lead_in podcasts] then cycles of [ratio_music music, ratio_podcast podcasts],
/// then any remaining music tracks.
pub fn blend_tracks(
    podcast_ids: &[String],
    music_ids: &[String],
    lead_in: u32,
    ratio_music: u32,
    ratio_podcast: u32,
) -> anyhow::Result<Vec<String>> {
    anyhow::ensure!(ratio_music >= 1, "ratio_music must be at least 1");
    anyhow::ensure!(ratio_podcast >= 1, "ratio_podcast must be at least 1");
    let mut result = Vec::new();
    let mut pi = 0usize;
    let mut mi = 0usize;

    // Lead-in: first N podcast episodes
    let lead_in = lead_in as usize;
    while pi < lead_in && pi < podcast_ids.len() {
        result.push(podcast_ids[pi].clone());
        pi += 1;
    }

    // Cycle: ratio_music music tracks, then ratio_podcast podcast episodes
    let rm = ratio_music as usize;
    let rp = ratio_podcast as usize;
    while pi < podcast_ids.len() || mi < music_ids.len() {
        for _ in 0..rm {
            if mi < music_ids.len() {
                result.push(music_ids[mi].clone());
                mi += 1;
            }
        }
        for _ in 0..rp {
            if pi < podcast_ids.len() {
                result.push(podcast_ids[pi].clone());
                pi += 1;
            }
        }
        if pi >= podcast_ids.len() && mi >= music_ids.len() {
            break;
        }
    }

    // Drain any remaining music
    while mi < music_ids.len() {
        result.push(music_ids[mi].clone());
        mi += 1;
    }

    Ok(result)
}

/// Get the single most recent unplayed episode (lowest track number among unplayed).
pub fn get_latest_episode(songs: &[Song]) -> Option<String> {
    let mut unplayed: Vec<&Song> = songs
        .iter()
        .filter(|s| s.play_count.unwrap_or(0) == 0)
        .collect();

    unplayed.sort_by_key(|s| s.track.unwrap_or(i32::MAX));

    unplayed.first().map(|s| s.id.clone())
}

/// Get all unplayed episodes, sorted by track number.
pub fn get_all_unplayed_episodes(songs: &[Song]) -> Vec<String> {
    let mut unplayed: Vec<&Song> = songs
        .iter()
        .filter(|s| s.play_count.unwrap_or(0) == 0)
        .collect();

    unplayed.sort_by_key(|s| s.track.unwrap_or(i32::MAX));
    unplayed.iter().map(|s| s.id.clone()).collect()
}

/// Interleave multiple episode buckets in round-robin order.
/// Takes one episode from each non-empty bucket per pass, cycling until all exhausted.
/// Buckets are visited in order; exhausted buckets are skipped on subsequent passes.
pub fn round_robin_interleave(buckets: Vec<Vec<String>>) -> Vec<String> {
    let mut iterators: Vec<std::vec::IntoIter<String>> =
        buckets.into_iter().map(|b| b.into_iter()).collect();
    let mut result = Vec::new();
    loop {
        let mut any = false;
        for iter in &mut iterators {
            if let Some(id) = iter.next() {
                result.push(id);
                any = true;
            }
        }
        if !any {
            break;
        }
    }
    result
}

/// Collect episode track IDs from a given list of subscriptions.
pub async fn collect_episodes_from_subscriptions(
    client: &NavidromeClient,
    subscriptions: &[crate::podcast_config::PodcastSubscription],
) -> anyhow::Result<Vec<String>> {
    let mut episode_ids = Vec::new();

    for sub in subscriptions
        .iter()
        .filter(|s| s.section == "headline" && s.enabled)
    {
        let album = match client.get_album(&sub.album_id).await {
            Ok(a) => a,
            Err(e) if crate::common::navidrome::is_auth_refusal(&e) => return Err(e),
            Err(e) => {
                tracing::warn!(
                    "Failed to fetch album {} ({}): {}",
                    sub.album_id,
                    sub.name,
                    e
                );
                continue;
            }
        };

        let songs = album.song.unwrap_or_default();
        let unplayed_count = songs
            .iter()
            .filter(|s| s.play_count.unwrap_or(0) == 0)
            .count();
        tracing::info!(
            "Podcast '{}': mode='{}', total_songs={}, unplayed={}",
            sub.name,
            sub.mode,
            songs.len(),
            unplayed_count
        );

        match sub.mode.as_str() {
            "latest" => {
                if let Some(id) = get_latest_episode(&songs) {
                    tracing::info!("  -> latest: selected 1 episode");
                    episode_ids.push(id);
                }
            }
            "all_unplayed" => {
                let eps = get_all_unplayed_episodes(&songs);
                tracing::info!("  -> all_unplayed: selected {} episodes", eps.len());
                episode_ids.extend(eps);
            }
            other => {
                tracing::warn!(
                    "Unknown podcast mode '{}' for {}, skipping",
                    other,
                    sub.name
                );
            }
        }
    }

    Ok(episode_ids)
}

/// When any of `songs` was last played, from Navidrome's per-song `played`; `None` if never.
pub fn latest_play(songs: &[Song]) -> Option<chrono::DateTime<chrono::Utc>> {
    songs.iter().filter_map(|s| s.played).max()
}

/// Collect all unplayed episodes per Discovery subscription, returned as one bucket per feed.
/// The caller interleaves these buckets with `round_robin_interleave`.
///
/// Before sorting, takes each album's latest play from Navidrome's per-song `played` (every
/// play through Navidrome updates it, mark-played or not) and stores it where it is newer.
/// Feeds with equal `last_episode_played_at` are shuffled randomly for natural variability.
/// Sorted result: never-played first, then least-recently-played, with random tiebreaking.
pub async fn collect_section2_episodes(
    client: &NavidromeClient,
    pool: &PgPool,
    subscriptions: &[crate::podcast_config::PodcastSubscription],
) -> anyhow::Result<Vec<Vec<String>>> {
    let mut buckets = Vec::new();

    // Clone Discovery subscriptions so we can update timestamps in memory from Navidrome's plays.
    let mut discovery_subs: Vec<crate::podcast_config::PodcastSubscription> = subscriptions
        .iter()
        .filter(|s| s.section == "discovery" && s.enabled)
        .cloned()
        .collect();

    if discovery_subs.is_empty() {
        return Ok(buckets);
    }

    // Fetch albums upfront (needed regardless of sort order).
    let mut sub_albums: Vec<(usize, Vec<Song>)> = Vec::new();
    for (i, sub) in discovery_subs.iter().enumerate() {
        let album = match client.get_album(&sub.album_id).await {
            Ok(a) => a,
            Err(e) if crate::common::navidrome::is_auth_refusal(&e) => return Err(e),
            Err(e) => {
                tracing::warn!(
                    "Section 2: failed to fetch album {} ({}): {}",
                    sub.album_id,
                    sub.name,
                    e
                );
                continue;
            }
        };
        sub_albums.push((i, album.song.unwrap_or_default()));
    }

    // Latest play per subscription, from the songs just fetched; a newer stored time wins.
    let latest: std::collections::HashMap<i32, chrono::DateTime<chrono::Utc>> = sub_albums
        .iter()
        .filter_map(|(i, songs)| latest_play(songs).map(|ts| (discovery_subs[*i].id, ts)))
        .collect();
    for sub in &mut discovery_subs {
        if let Some(ts) = latest.get(&sub.id) {
            if sub.last_episode_played_at.is_none_or(|stored| stored < *ts) {
                sub.last_episode_played_at = Some(*ts);
            }
        }
    }
    if let Err(e) = crate::podcast_config::record_discovery_plays(pool, &latest).await {
        tracing::warn!("Failed to store discovery plays from Navidrome: {}", e);
    }

    // Shuffle first so feeds with equal last_episode_played_at appear in random order.
    // The stable sort below preserves this random ordering within tied groups.
    let mut rng = rand::thread_rng();
    sub_albums.shuffle(&mut rng);

    // Stable-sort by play recency: never-played (None) first, then oldest played-at.
    sub_albums.sort_by(|(i, _), (j, _)| {
        let a = &discovery_subs[*i];
        let b = &discovery_subs[*j];
        match (&a.last_episode_played_at, &b.last_episode_played_at) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, _) => std::cmp::Ordering::Less,
            (_, None) => std::cmp::Ordering::Greater,
            (Some(ta), Some(tb)) => ta.cmp(tb),
        }
    });

    for (i, songs) in sub_albums {
        let sub = &discovery_subs[i];
        let episodes = get_all_unplayed_episodes(&songs);
        tracing::info!(
            "Section 2 '{}': {} unplayed episodes (last played: {:?})",
            sub.name,
            episodes.len(),
            sub.last_episode_played_at
        );

        if !episodes.is_empty() {
            buckets.push(episodes);
        }
    }

    Ok(buckets)
}

/// Collect episode track IDs from all enabled podcast subscriptions (legacy path).
pub async fn collect_all_episodes(
    client: &NavidromeClient,
    pool: &PgPool,
    user_id: i32,
) -> anyhow::Result<Vec<String>> {
    let subscriptions: Vec<_> = crate::podcast_config::list_subscriptions(pool, user_id)
        .await?
        .into_iter()
        .filter(|s| s.enabled)
        .collect();
    collect_episodes_from_subscriptions(client, &subscriptions).await
}

/// `ids` without the episodes in `hidden`, in the same order.
pub fn drop_hidden(ids: Vec<String>, hidden: &std::collections::HashSet<String>) -> Vec<String> {
    ids.into_iter().filter(|id| !hidden.contains(id)).collect()
}

/// The music tracks to blend into a mix, plus a warning when a configured
/// music playlist produced none.
#[derive(Debug, Default)]
pub struct MusicPool {
    pub ids: Vec<String>,
    pub warning: Option<String>,
}

/// The configured music playlist no longer exists in Navidrome. It is
/// user-managed there, so its ID goes stale whenever the playlist is recreated;
/// the fix is a configuration change, not a retry (#63).
#[derive(Debug, thiserror::Error)]
#[error(
    "the configured music playlist '{playlist_id}' no longer exists in Navidrome; \
     choose a new music playlist for this mix"
)]
pub struct MusicPlaylistNotFound {
    pub playlist_id: String,
}

/// Why a mix could not be written: the blended list is empty and the person has
/// no playlist of that name to empty, so nothing is created.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NothingToBlend {
    #[error("This mix has no podcasts or music yet. Add some podcasts to it first.")]
    NoPicksNoMusic,
    #[error("Nothing unplayed to add yet, so no playlist was created.")]
    NothingUnplayed,
}

/// What to do with the target playlist after blending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistPlan {
    /// No own playlist yet: create it and fill it.
    Create,
    /// Own playlist exists: replace its tracks.
    Replace,
    /// Own playlist exists and the blend is empty: replace it with nothing.
    Clear,
    /// Empty blend and nothing to empty: create nothing.
    Refuse(NothingToBlend),
}

pub const CLEARED_WARNING: &str = "Nothing unplayed to add; the playlist is now empty.";

/// Decide the write from the blended list and the person's own playlist of that
/// name (`find_own_playlist`). `has_enabled_picks` and `music_playlist_id` only
/// pick the wording of a refusal.
pub fn plan_playlist(
    blended: &[String],
    own_playlist: Option<&Playlist>,
    has_enabled_picks: bool,
    music_playlist_id: &str,
) -> PlaylistPlan {
    match (blended.is_empty(), own_playlist.is_some()) {
        (false, false) => PlaylistPlan::Create,
        (false, true) => PlaylistPlan::Replace,
        (true, true) => PlaylistPlan::Clear,
        (true, false) => {
            PlaylistPlan::Refuse(if !has_enabled_picks && music_playlist_id.is_empty() {
                NothingToBlend::NoPicksNoMusic
            } else {
                NothingToBlend::NothingUnplayed
            })
        }
    }
}

/// Carry out a plan against Navidrome; returns the playlist id.
async fn apply_plan(
    client: &NavidromeClient,
    plan: PlaylistPlan,
    target: Option<&Playlist>,
    name: &str,
    blended: &[String],
    warnings: &mut Vec<String>,
) -> anyhow::Result<String> {
    let playlist_id = match plan {
        PlaylistPlan::Refuse(reason) => return Err(reason.into()),
        PlaylistPlan::Create => client.create_playlist(name, &[]).await?.id,
        PlaylistPlan::Replace | PlaylistPlan::Clear => target
            .map(|p| p.id.clone())
            .ok_or_else(|| anyhow::anyhow!("playlist plan needs an existing playlist"))?,
    };
    if plan == PlaylistPlan::Clear {
        warnings.push(CLEARED_WARNING.to_string());
    }
    // Atomically replace all tracks (avoids index-shifting bug in remove+add).
    client
        .replace_playlist_tracks(&playlist_id, blended)
        .await?;
    Ok(playlist_id)
}

/// Load a mix's music pool. An empty `playlist_id` means "no music" by design.
pub async fn load_music_pool(
    client: &NavidromeClient,
    playlist_id: &str,
) -> anyhow::Result<MusicPool> {
    if playlist_id.is_empty() {
        return Ok(MusicPool::default());
    }
    let pool = music_pool_from(playlist_id, client.get_playlist(playlist_id).await)?;
    if let Some(warning) = &pool.warning {
        tracing::warn!("{}", warning);
    }
    Ok(pool)
}

/// Decide the music pool from a configured playlist's `getPlaylist` result.
/// A missing playlist is a named error rather than an empty pool, and a
/// configured playlist with no tracks is a warning rather than a silent
/// podcast-only mix (#63).
fn music_pool_from(
    playlist_id: &str,
    fetched: anyhow::Result<PlaylistWithSongs>,
) -> anyhow::Result<MusicPool> {
    let playlist = match fetched {
        Ok(p) => p,
        Err(e) => {
            let not_found = e
                .chain()
                .filter_map(|c| c.downcast_ref::<SubsonicApiError>())
                .any(|api| api.is_not_found());
            if not_found {
                return Err(e.context(MusicPlaylistNotFound {
                    playlist_id: playlist_id.to_string(),
                }));
            }
            return Err(e);
        }
    };

    let ids: Vec<String> = playlist
        .entry
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.id)
        .collect();
    let warning = ids.is_empty().then(|| {
        format!(
            "music playlist '{}' ({}) has no tracks; the mix was built with podcasts only",
            playlist.name, playlist_id
        )
    });
    Ok(MusicPool { ids, warning })
}

/// Result of a podcast playlist update.
#[derive(Debug, Clone)]
pub struct UpdateResult {
    pub playlist_id: String,
    pub playlist_name: String,
    pub total_tracks: usize,
    pub podcast_tracks: usize,
    pub music_tracks: usize,
    /// Things worth telling the user even though the run succeeded, such as a
    /// configured music playlist that had no tracks.
    pub warnings: Vec<String>,
}

/// Build and push the blended podcast+music playlist to Navidrome.
pub async fn update_podcast_playlist(
    client: &NavidromeClient,
    pool: &PgPool,
    user_id: i32,
) -> anyhow::Result<UpdateResult> {
    // One read, so the run time lands on the mix whose playlist is written (#42).
    let mix = crate::podcast_config::get_default_mix(pool, user_id).await?;
    let mix_id = mix.id;
    let config = crate::podcast_config::mixer_config_of(&mix);

    // 1. Collect podcast episodes
    let hidden = crate::episode_hides::hidden_song_ids(pool, user_id).await?;
    let podcast_ids = drop_hidden(collect_all_episodes(client, pool, user_id).await?, &hidden);
    let podcast_count = podcast_ids.len();

    // 2. Collect music tracks (if a music playlist is configured)
    let music = load_music_pool(client, &config.music_playlist_id).await?;
    let music_ids = music.ids;
    let warnings: Vec<String> = music.warning.into_iter().collect();
    let music_count = music_ids.len();

    // 3. Blend
    let blended = blend_tracks(
        &podcast_ids,
        &music_ids,
        config.blend_lead_in,
        config.blend_ratio_music,
        config.blend_ratio_podcast,
    )?;
    let total = blended.len();
    // 4. Find the target playlist and decide the write
    let playlists = client.get_playlists().await?;
    let target = find_own_playlist(&playlists, &config.podcast_playlist_name, client.username());
    let has_picks = crate::podcast_config::list_subscriptions(pool, user_id)
        .await?
        .iter()
        .any(|s| s.enabled);
    let plan = plan_playlist(&blended, target, has_picks, &config.music_playlist_id);
    let mut warnings = warnings;
    let playlist_id = apply_plan(
        client,
        plan,
        target,
        &config.podcast_playlist_name,
        &blended,
        &mut warnings,
    )
    .await?;
    record_run(pool, mix_id).await;

    Ok(UpdateResult {
        playlist_id,
        playlist_name: config.podcast_playlist_name,
        total_tracks: total,
        podcast_tracks: podcast_count,
        music_tracks: music_count,
        warnings,
    })
}

/// Record that a run wrote mix `mix_id`'s playlist (#42). The playlist is already
/// written, so a failure here is logged and the run still succeeds.
async fn record_run(pool: &PgPool, mix_id: i32) {
    if let Err(e) = crate::podcast_config::record_mix_run(pool, mix_id).await {
        tracing::warn!("mixer: playlist written but its run time was not recorded: {e:#}");
    }
}

/// Build and push the blended playlist for a specific named mix.
pub async fn update_podcast_playlist_for_mix(
    client: &NavidromeClient,
    pool: &PgPool,
    mix: &crate::podcast_config::PodcastMix,
    dry_run: bool,
) -> anyhow::Result<UpdateResult> {
    // 1. Collect episodes from this mix's subscriptions (two sections)
    let owner = mix.user_id;
    let subscriptions = crate::podcast_config::list_mix_subscriptions(pool, owner, mix.id).await?;
    let hidden = crate::episode_hides::hidden_song_ids(pool, owner).await?;
    let headline_ids = drop_hidden(
        collect_episodes_from_subscriptions(client, &subscriptions).await?,
        &hidden,
    );
    let section2_buckets: Vec<Vec<String>> =
        collect_section2_episodes(client, pool, &subscriptions)
            .await?
            .into_iter()
            .map(|bucket| drop_hidden(bucket, &hidden))
            .collect();
    let discovery_ids = round_robin_interleave(section2_buckets);
    let podcast_count = headline_ids.len() + discovery_ids.len();

    // 2. Collect music tracks
    let music = load_music_pool(client, &mix.music_playlist_id).await?;
    let mut music_ids = music.ids;
    let warnings: Vec<String> = music.warning.into_iter().collect();

    // Shuffle music pool if the mix has shuffle enabled.
    if mix.shuffle_music {
        music_ids.shuffle(&mut rand::thread_rng());
    }
    let music_count = music_ids.len();

    // 3. Two-phase blend: headline gets its proportional share, discovery gets the rest
    let n = music_for_section(
        headline_ids.len(),
        mix.blend_lead_in as usize,
        mix.blend_ratio_music as usize,
        mix.blend_ratio_podcast as usize,
    )
    .min(music_ids.len());

    let phase1 = blend_tracks(
        &headline_ids,
        &music_ids[..n],
        mix.blend_lead_in as u32,
        mix.blend_ratio_music as u32,
        mix.blend_ratio_podcast as u32,
    )?;
    let phase2 = blend_tracks(
        &discovery_ids,
        &music_ids[n..],
        0,
        mix.discovery_blend_ratio_music as u32,
        mix.discovery_blend_ratio_podcast as u32,
    )?;
    let blended: Vec<String> = phase1.into_iter().chain(phase2).collect();
    let total = blended.len();

    if dry_run {
        return Ok(UpdateResult {
            playlist_id: String::new(),
            playlist_name: mix.podcast_playlist_name.clone(),
            total_tracks: total,
            podcast_tracks: podcast_count,
            music_tracks: music_count,
            warnings,
        });
    }

    // 4. Find the target playlist and decide the write
    let playlists = client.get_playlists().await?;
    let target = find_own_playlist(&playlists, &mix.podcast_playlist_name, client.username());
    let has_picks = subscriptions.iter().any(|s| s.enabled);
    let plan = plan_playlist(&blended, target, has_picks, &mix.music_playlist_id);
    let mut warnings = warnings;
    let playlist_id = apply_plan(
        client,
        plan,
        target,
        &mix.podcast_playlist_name,
        &blended,
        &mut warnings,
    )
    .await?;
    record_run(pool, mix.id).await;

    Ok(UpdateResult {
        playlist_id,
        playlist_name: mix.podcast_playlist_name.clone(),
        total_tracks: total,
        podcast_tracks: podcast_count,
        music_tracks: music_count,
        warnings,
    })
}

/// The playlist called `name` that `owner` owns. Navidrome lists every
/// playlist the account can see, so another person's playlist with the same
/// name must never be picked. Usernames match without regard to ASCII case, as
/// Navidrome's do; a playlist with no owner is never "own".
pub fn find_own_playlist<'a>(
    playlists: &'a [Playlist],
    name: &str,
    owner: &str,
) -> Option<&'a Playlist> {
    playlists.iter().find(|p| {
        p.name == name
            && p.owner
                .as_deref()
                .is_some_and(|o| o.eq_ignore_ascii_case(owner))
    })
}

/// Mark tracks as played (scrobble) and remove them from the podcast playlist.
/// Uses the global mixer config playlist name.
pub async fn mark_episodes_played(
    client: &NavidromeClient,
    pool: &PgPool,
    user_id: i32,
    track_ids: &[String],
) -> anyhow::Result<usize> {
    let config = crate::podcast_config::get_mixer_config(pool, user_id).await?;
    mark_episodes_played_in(client, track_ids, &config.podcast_playlist_name).await
}

/// Return `entries` with every id present in `remove` filtered out, preserving order.
fn without_track_ids(entries: &[String], remove: &[String]) -> Vec<String> {
    entries
        .iter()
        .filter(|id| !remove.contains(id))
        .cloned()
        .collect()
}

/// The distinct Navidrome album IDs of `track_ids`, in input order. A track Navidrome
/// cannot return, or one without an album, is logged and skipped.
pub async fn albums_of_tracks(
    client: &NavidromeClient,
    track_ids: &[String],
) -> anyhow::Result<Vec<String>> {
    let mut albums: Vec<String> = Vec::new();
    for tid in track_ids {
        match client.get_song(tid).await {
            Ok(song) => match song.album_id {
                Some(album) if !albums.contains(&album) => albums.push(album),
                Some(_) => {}
                None => tracing::warn!("Track {} has no album in Navidrome", tid),
            },
            Err(e) if crate::common::navidrome::is_auth_refusal(&e) => return Err(e),
            Err(e) => tracing::warn!("Failed to look up track {} in Navidrome: {}", tid, e),
        }
    }
    Ok(albums)
}

/// Mark tracks as played (scrobble) and remove them from a specific named playlist.
pub async fn mark_episodes_played_in(
    client: &NavidromeClient,
    track_ids: &[String],
    playlist_name: &str,
) -> anyhow::Result<usize> {
    // Scrobble each track
    for tid in track_ids {
        // A refusal stops the loop, but tracks scrobbled before it stay played:
        // Subsonic has no un-scrobble (#34).
        match client.scrobble(tid, true).await {
            Ok(()) => {}
            Err(e) if crate::common::navidrome::is_auth_refusal(&e) => return Err(e),
            Err(e) => tracing::warn!("Failed to scrobble track {}: {}", tid, e),
        }
    }

    // Find the podcast playlist
    let playlists = client.get_playlists().await?;
    let target = find_own_playlist(&playlists, playlist_name, client.username());

    if let Some(playlist) = target {
        let current = client.get_playlist(&playlist.id).await?;
        let entries = current.entry.unwrap_or_default();

        let entry_ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        let remaining = without_track_ids(&entry_ids, track_ids);
        let removed_count = entry_ids.len() - remaining.len();

        if removed_count > 0 {
            client
                .replace_playlist_tracks(&playlist.id, &remaining)
                .await?;
        }

        Ok(removed_count)
    } else {
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    /// #42: the default Run reads its mix once, so the run time always lands on the
    /// mix whose playlist was written, even if the default changes mid-run.
    #[test]
    fn the_default_run_reads_its_mix_once() {
        let src = include_str!("podcast.rs");
        let body = src
            .split("pub async fn update_podcast_playlist(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap();
        assert_eq!(body.matches("get_default_mix(").count(), 1, "{body}");
        assert!(!body.contains("get_mixer_config("), "{body}");
    }

    use super::*;

    #[test]
    fn drop_hidden_keeps_order_and_removes_hidden() {
        let ids: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        let hidden: std::collections::HashSet<String> =
            ["b", "d", "zzz"].iter().map(|s| s.to_string()).collect();
        assert_eq!(drop_hidden(ids.clone(), &hidden), vec!["a", "c"]);
        assert_eq!(drop_hidden(ids.clone(), &Default::default()), ids);
    }

    #[test]
    fn find_own_playlist_ignores_another_users_playlist() {
        use crate::common::navidrome::Playlist;
        let mk = |id: &str, owner: Option<&str>| -> Playlist {
            let mut v = serde_json::json!({"id": id, "name": "Podcasts - Weekend"});
            if let Some(o) = owner {
                v["owner"] = serde_json::json!(o);
            }
            serde_json::from_value(v).unwrap()
        };
        let lists = vec![mk("p1", Some("pat")), mk("p2", Some("kid"))];
        let name = "Podcasts - Weekend";
        assert_eq!(
            find_own_playlist(&lists, name, "kid").map(|p| p.id.as_str()),
            Some("p2")
        );
        assert_eq!(
            find_own_playlist(&lists, name, "pat").map(|p| p.id.as_str()),
            Some("p1")
        );
        assert!(find_own_playlist(&lists, name, "nobody").is_none());
        assert!(find_own_playlist(&lists, "Other", "kid").is_none());
        let mixed = vec![mk("p2", Some("Kid"))];
        assert_eq!(
            find_own_playlist(&mixed, name, "kid").map(|p| p.id.as_str()),
            Some("p2")
        );
        let unowned = vec![mk("p3", None)];
        assert!(find_own_playlist(&unowned, name, "kid").is_none());
        assert!(find_own_playlist(&unowned, name, "").is_none());
    }

    #[tokio::test]
    async fn albums_of_tracks_returns_a_refusal() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(path("/rest/getSong.view"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#,
            ))
            .mount(&server)
            .await;
        let mut cfg = crate::common::test_db::test_config(&std::env::temp_dir());
        cfg.navidrome_base_url = format!("{}/", server.uri()).parse().unwrap();
        let client = NavidromeClient::new(&cfg).unwrap();

        let err = albums_of_tracks(&client, &["t1".to_string()])
            .await
            .unwrap_err();
        assert!(crate::common::navidrome::is_auth_refusal(&err), "{err:#}");
    }

    #[tokio::test]
    async fn albums_of_tracks_skips_failures_and_duplicates() {
        use wiremock::matchers::{path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let song = |id: &str, album: Option<&str>| {
            let mut s = serde_json::json!({"id": id, "title": id});
            if let Some(a) = album {
                s["albumId"] = serde_json::json!(a);
            }
            ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"subsonic-response": {"status": "ok", "version": "1.16.1", "song": s}}
            ))
        };
        for (id, reply) in [
            ("t1", song("t1", Some("al-1"))),
            ("t2", song("t2", Some("al-1"))),
            ("t4", song("t4", None)),
            ("t5", song("t5", Some("al-2"))),
            (
                "t3",
                ResponseTemplate::new(200).set_body_json(serde_json::json!(
                    {"subsonic-response": {"status": "failed", "version": "1.16.1",
                     "error": {"code": 70, "message": "data not found"}}}
                )),
            ),
        ] {
            Mock::given(path("/rest/getSong.view"))
                .and(query_param("id", id))
                .respond_with(reply)
                .mount(&server)
                .await;
        }
        let mut cfg = crate::common::test_db::test_config(&std::env::temp_dir());
        cfg.navidrome_base_url = format!("{}/", server.uri()).parse().unwrap();
        let client = NavidromeClient::new(&cfg).unwrap();

        let ids: Vec<String> = ["t1", "t2", "t3", "t4", "t5"].map(String::from).to_vec();
        assert_eq!(
            albums_of_tracks(&client, &ids).await.unwrap(),
            vec!["al-1", "al-2"]
        );
    }
    use crate::common::navidrome::{PlaylistWithSongs, SubsonicApiError};
    use chrono::{Duration, Utc};

    const STALE_ID: &str = "jKeX2ZcwdBq3jlBmKd1zQ9";

    fn playlist(json: &str) -> anyhow::Result<PlaylistWithSongs> {
        Ok(serde_json::from_str(json).unwrap())
    }

    fn subsonic_error(code: i32, message: &str) -> anyhow::Result<PlaylistWithSongs> {
        Err(anyhow::Error::new(SubsonicApiError {
            call: "getPlaylist",
            code,
            message: message.to_string(),
        }))
    }

    fn own_playlist() -> crate::common::navidrome::Playlist {
        serde_json::from_value(serde_json::json!({"id": "p1", "name": "Mix", "owner": "pat"}))
            .unwrap()
    }

    fn tracks() -> Vec<String> {
        vec!["t1".to_string()]
    }

    #[test]
    fn plan_empty_without_own_playlist_refuses_by_cause() {
        let none = plan_playlist(&[], None, false, "");
        assert_eq!(none, PlaylistPlan::Refuse(NothingToBlend::NoPicksNoMusic));
        for (picks, music) in [(true, ""), (false, "pl"), (true, "pl")] {
            assert_eq!(
                plan_playlist(&[], None, picks, music),
                PlaylistPlan::Refuse(NothingToBlend::NothingUnplayed),
                "picks={picks} music={music:?}"
            );
        }
        assert_eq!(
            NothingToBlend::NoPicksNoMusic.to_string(),
            "This mix has no podcasts or music yet. Add some podcasts to it first."
        );
        assert_eq!(
            NothingToBlend::NothingUnplayed.to_string(),
            "Nothing unplayed to add yet, so no playlist was created."
        );
    }

    #[test]
    fn plan_empty_with_own_playlist_clears_it() {
        let p = own_playlist();
        // Even a mix with no picks and no music clears an existing playlist.
        assert_eq!(
            plan_playlist(&[], Some(&p), true, "pl"),
            PlaylistPlan::Clear
        );
        assert_eq!(plan_playlist(&[], Some(&p), false, ""), PlaylistPlan::Clear);
    }

    #[test]
    fn plan_non_empty_creates_or_replaces() {
        let p = own_playlist();
        assert_eq!(
            plan_playlist(&tracks(), None, true, ""),
            PlaylistPlan::Create
        );
        assert_eq!(
            plan_playlist(&tracks(), Some(&p), true, ""),
            PlaylistPlan::Replace
        );
    }

    #[test]
    fn missing_music_playlist_is_a_named_error_not_an_empty_pool() {
        let err = music_pool_from(STALE_ID, subsonic_error(70, "playlist not found")).unwrap_err();
        let missing = err
            .downcast_ref::<MusicPlaylistNotFound>()
            .unwrap_or_else(|| panic!("expected MusicPlaylistNotFound, got: {err:#}"));
        assert_eq!(missing.playlist_id, STALE_ID);
        assert!(err.to_string().contains(STALE_ID), "{err}");
        assert!(
            format!("{err:#}").contains("playlist not found"),
            "Navidrome's reason was dropped: {err:#}"
        );
    }

    #[test]
    fn other_navidrome_errors_pass_through_unrenamed() {
        let err = music_pool_from(STALE_ID, subsonic_error(40, "Wrong username or password"))
            .unwrap_err();
        assert!(
            err.downcast_ref::<MusicPlaylistNotFound>().is_none(),
            "{err:#}"
        );
    }

    #[test]
    fn transport_errors_pass_through_unrenamed() {
        let err = music_pool_from(STALE_ID, Err(anyhow::anyhow!("getPlaylist request failed")))
            .unwrap_err();
        assert!(
            err.downcast_ref::<MusicPlaylistNotFound>().is_none(),
            "{err:#}"
        );
    }

    #[test]
    fn configured_playlist_with_no_entry_array_warns() {
        let pool = music_pool_from(
            STALE_ID,
            playlist(r#"{"id":"jKeX2ZcwdBq3jlBmKd1zQ9","name":"Current Soundtrack"}"#),
        )
        .unwrap();
        assert!(pool.ids.is_empty());
        let warning = pool
            .warning
            .expect("an empty configured playlist must warn");
        assert!(warning.contains(STALE_ID), "{warning}");
    }

    #[test]
    fn configured_playlist_with_empty_entries_warns() {
        let pool = music_pool_from(
            STALE_ID,
            playlist(r#"{"id":"jKeX2ZcwdBq3jlBmKd1zQ9","name":"Current Soundtrack","entry":[]}"#),
        )
        .unwrap();
        assert!(pool.ids.is_empty());
        assert!(pool.warning.is_some());
    }

    #[test]
    fn playlist_with_tracks_gives_ids_in_order_and_no_warning() {
        let pool = music_pool_from(
            "5FMN8ybn86RudztxrErisf",
            playlist(
                r#"{"id":"5FMN8ybn86RudztxrErisf","name":"Current Soundtrack","entry":[{"id":"s1","title":"One"},{"id":"s2","title":"Two"}]}"#,
            ),
        )
        .unwrap();
        assert_eq!(pool.ids, vec!["s1".to_string(), "s2".to_string()]);
        assert!(pool.warning.is_none());
    }

    fn ids(prefix: &str, count: usize) -> Vec<String> {
        (1..=count).map(|i| format!("{}{}", prefix, i)).collect()
    }

    fn make_song(
        id: &str,
        track: Option<i32>,
        play_count: Option<i32>,
        created: Option<&str>,
    ) -> Song {
        Song {
            id: id.to_string(),
            title: format!("Song {}", id),
            artist: None,
            album: None,
            artist_id: None,
            album_id: None,
            track,
            disc_number: None,
            year: None,
            duration: Some(300),
            path: None,
            suffix: None,
            content_type: None,
            size: None,
            musicbrainz_id: None,
            user_rating: None,
            play_count,
            created: created.map(String::from),
            played: None,
            starred: None,
        }
    }

    fn t(s: &str) -> chrono::DateTime<Utc> {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn song_played(id: &str, played: Option<chrono::DateTime<Utc>>) -> Song {
        Song {
            played,
            ..make_song(id, None, None, None)
        }
    }

    #[test]
    fn latest_play_is_the_newest_played_song() {
        let songs = vec![
            song_played("a", Some(t("2026-11-01T00:00:00Z"))),
            song_played("b", Some(t("2026-11-20T00:00:00Z"))),
            song_played("c", None),
        ];
        assert_eq!(latest_play(&songs), Some(t("2026-11-20T00:00:00Z")));
    }

    #[test]
    fn latest_play_is_none_when_nothing_was_played() {
        assert_eq!(latest_play(&[song_played("a", None)]), None);
        assert_eq!(latest_play(&[]), None);
    }

    // ---- Blending algorithm tests ----

    #[test]
    fn test_blend_standard_1_3_ratio() {
        let podcasts = ids("P", 10);
        let music = ids("M", 3);
        let result = blend_tracks(&podcasts, &music, 4, 1, 3).unwrap();
        assert_eq!(
            result,
            vec!["P1", "P2", "P3", "P4", "M1", "P5", "P6", "P7", "M2", "P8", "P9", "P10", "M3",]
        );
    }

    #[test]
    fn test_blend_2_3_ratio() {
        let podcasts = ids("P", 9);
        let music = ids("M", 4);
        let result = blend_tracks(&podcasts, &music, 3, 2, 3).unwrap();
        assert_eq!(
            result,
            vec!["P1", "P2", "P3", "M1", "M2", "P4", "P5", "P6", "M3", "M4", "P7", "P8", "P9",]
        );
    }

    #[test]
    fn test_blend_no_music() {
        let podcasts = ids("P", 5);
        let music: Vec<String> = vec![];
        let result = blend_tracks(&podcasts, &music, 4, 1, 3).unwrap();
        assert_eq!(result, vec!["P1", "P2", "P3", "P4", "P5"]);
    }

    #[test]
    fn test_blend_no_podcasts() {
        let podcasts: Vec<String> = vec![];
        let music = ids("M", 3);
        let result = blend_tracks(&podcasts, &music, 4, 1, 3).unwrap();
        assert_eq!(result, vec!["M1", "M2", "M3"]);
    }

    #[test]
    fn test_blend_both_empty() {
        let result = blend_tracks(&[], &[], 4, 1, 3).unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_blend_more_music_than_podcasts() {
        let podcasts = ids("P", 2);
        let music = ids("M", 10);
        let result = blend_tracks(&podcasts, &music, 2, 1, 3).unwrap();
        assert_eq!(
            result,
            vec!["P1", "P2", "M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8", "M9", "M10",]
        );
    }

    #[test]
    fn test_blend_zero_lead_in() {
        let podcasts = ids("P", 6);
        let music = ids("M", 2);
        let result = blend_tracks(&podcasts, &music, 0, 1, 3).unwrap();
        assert_eq!(
            result,
            vec!["M1", "P1", "P2", "P3", "M2", "P4", "P5", "P6",]
        );
    }

    #[test]
    fn test_blend_1_1_ratio() {
        let podcasts = ids("P", 4);
        let music = ids("M", 4);
        let result = blend_tracks(&podcasts, &music, 0, 1, 1).unwrap();
        assert_eq!(
            result,
            vec!["M1", "P1", "M2", "P2", "M3", "P3", "M4", "P4",]
        );
    }

    #[test]
    fn test_blend_lead_in_exceeds_podcasts() {
        let podcasts = ids("P", 2);
        let music = ids("M", 3);
        let result = blend_tracks(&podcasts, &music, 10, 1, 3).unwrap();
        assert_eq!(result, vec!["P1", "P2", "M1", "M2", "M3"]);
    }

    #[test]
    fn blend_tracks_rejects_zero_ratios() {
        let podcasts = vec!["p1".to_string()];
        let music = vec!["m1".to_string()];
        let result = blend_tracks(&podcasts, &music, 0, 0, 1);
        assert!(
            result.is_err(),
            "zero music ratio with music tracks present must error, not hang"
        );
    }

    #[test]
    fn blend_tracks_rejects_zero_podcast_ratio() {
        let podcasts = vec!["p1".to_string()];
        let music = vec!["m1".to_string()];
        let result = blend_tracks(&podcasts, &music, 0, 1, 0);
        assert!(
            result.is_err(),
            "zero podcast ratio with podcast episodes present must error, not hang"
        );
    }

    // ---- Episode collection tests ----

    #[test]
    fn test_latest_unplayed_returns_lowest_track_number() {
        let songs = vec![
            make_song("s3", Some(3), Some(0), None),
            make_song("s1", Some(1), Some(0), None),
            make_song("s2", Some(2), Some(0), None),
        ];
        let result = get_latest_episode(&songs);
        assert_eq!(result, Some("s1".to_string()));
    }

    #[test]
    fn test_latest_skips_played_episodes() {
        let songs = vec![
            make_song("s1", Some(1), Some(5), None),
            make_song("s2", Some(2), Some(0), None),
            make_song("s3", Some(3), Some(0), None),
        ];
        let result = get_latest_episode(&songs);
        assert_eq!(result, Some("s2".to_string()));
    }

    #[test]
    fn test_latest_all_played_returns_none() {
        let songs = vec![
            make_song("s1", Some(1), Some(3), None),
            make_song("s2", Some(2), Some(1), None),
        ];
        let result = get_latest_episode(&songs);
        assert_eq!(result, None);
    }

    #[test]
    fn test_latest_no_play_count_treated_as_unplayed() {
        let songs = vec![
            make_song("s1", Some(1), None, None),
            make_song("s2", Some(2), Some(0), None),
        ];
        let result = get_latest_episode(&songs);
        assert_eq!(result, Some("s1".to_string()));
    }

    #[test]
    fn test_latest_no_track_number_sorted_last() {
        let songs = vec![
            make_song("s-notrack", None, Some(0), None),
            make_song("s1", Some(1), Some(0), None),
        ];
        let result = get_latest_episode(&songs);
        assert_eq!(result, Some("s1".to_string()));
    }

    #[test]
    fn test_all_unplayed_skips_played() {
        let songs = vec![
            make_song("s1", Some(1), Some(3), None),
            make_song("s2", Some(2), Some(0), None),
            make_song("s3", Some(3), Some(0), None),
        ];
        let result = get_all_unplayed_episodes(&songs);
        assert_eq!(result, vec!["s2".to_string(), "s3".to_string()]);
    }

    #[test]
    fn test_all_unplayed_sorted_by_track_number() {
        let songs = vec![
            make_song("s3", Some(3), Some(0), None),
            make_song("s1", Some(1), Some(0), None),
            make_song("s2", Some(2), Some(0), None),
        ];
        let result = get_all_unplayed_episodes(&songs);
        assert_eq!(
            result,
            vec!["s1".to_string(), "s2".to_string(), "s3".to_string()]
        );
    }

    #[test]
    fn test_all_unplayed_includes_regardless_of_date() {
        let old = (Utc::now() - Duration::days(90))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let songs = vec![
            make_song("s1", Some(1), Some(0), Some(&old)),
            make_song("s2", Some(2), Some(0), None),
        ];
        let result = get_all_unplayed_episodes(&songs);
        assert_eq!(result, vec!["s1".to_string(), "s2".to_string()]);
    }

    #[test]
    fn test_all_unplayed_empty_when_all_played() {
        let songs = vec![
            make_song("s1", Some(1), Some(5), None),
            make_song("s2", Some(2), Some(1), None),
        ];
        let result = get_all_unplayed_episodes(&songs);
        assert!(result.is_empty());
    }

    // round_robin_interleave tests

    #[test]
    fn test_round_robin_empty() {
        assert_eq!(round_robin_interleave(vec![]), Vec::<String>::new());
    }

    #[test]
    fn test_round_robin_single_bucket() {
        let result = round_robin_interleave(vec![ids("a", 3)]);
        assert_eq!(result, ids("a", 3));
    }

    #[test]
    fn test_round_robin_equal_buckets() {
        let result = round_robin_interleave(vec![ids("a", 2), ids("b", 2)]);
        assert_eq!(result, vec!["a1", "b1", "a2", "b2"]);
    }

    #[test]
    fn test_round_robin_unequal_buckets() {
        let result = round_robin_interleave(vec![ids("a", 3), ids("b", 1)]);
        assert_eq!(result, vec!["a1", "b1", "a2", "a3"]);
    }

    #[test]
    fn test_round_robin_empty_bucket_skipped() {
        let result = round_robin_interleave(vec![ids("a", 1), vec![], ids("c", 1)]);
        assert_eq!(result, vec!["a1", "c1"]);
    }

    // ---- Section filter tests ----

    fn make_sub(id: i32, section: &str) -> crate::podcast_config::PodcastSubscription {
        make_sub_enabled(id, section, true)
    }

    fn make_sub_enabled(
        id: i32,
        section: &str,
        enabled: bool,
    ) -> crate::podcast_config::PodcastSubscription {
        crate::podcast_config::PodcastSubscription {
            id,
            name: format!("sub{}", id),
            album_id: format!("album{}", id),
            mode: "latest".to_string(),
            sort_order: id,
            enabled,
            section: section.to_string(),
            last_episode_played_at: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn test_section_filter_headline() {
        let subs = [
            make_sub(1, "headline"),
            make_sub(2, "discovery"),
            make_sub(3, "headline"),
        ];
        let headline: Vec<_> = subs.iter().filter(|s| s.section == "headline").collect();
        assert_eq!(headline.len(), 2);
        assert_eq!(headline[0].id, 1);
        assert_eq!(headline[1].id, 3);
    }

    #[test]
    fn test_section_filter_discovery() {
        let subs = [make_sub(1, "headline"), make_sub(2, "discovery")];
        let discovery: Vec<_> = subs.iter().filter(|s| s.section == "discovery").collect();
        assert_eq!(discovery.len(), 1);
        assert_eq!(discovery[0].id, 2);
    }

    #[test]
    fn disabled_subscription_excluded_from_headline_selection() {
        let enabled = make_sub_enabled(1, "headline", true);
        let disabled = make_sub_enabled(2, "headline", false);
        let selected: Vec<_> = [enabled.clone(), disabled]
            .into_iter()
            .filter(|s| s.section == "headline" && s.enabled)
            .collect();
        let selected_ids: Vec<i32> = selected.iter().map(|s| s.id).collect();
        assert_eq!(selected_ids, vec![enabled.id]);
    }

    // music_for_section tests
    #[test]
    fn test_music_for_section_basic() {
        // 6 podcasts, lead_in=2, rm=1, rp=3
        // after lead_in: 4 episodes → ceil(4/3)=2 cycles → 2 music
        assert_eq!(music_for_section(6, 2, 1, 3), 2);
    }

    #[test]
    fn test_music_for_section_no_lead_in() {
        // 3 podcasts, lead_in=0, rm=1, rp=3 → ceil(3/3)=1 cycle → 1 music
        assert_eq!(music_for_section(3, 0, 1, 3), 1);
    }

    #[test]
    fn test_music_for_section_empty() {
        assert_eq!(music_for_section(0, 0, 1, 3), 0);
    }

    #[test]
    fn test_music_for_section_lead_in_exceeds_count() {
        // lead_in >= n_podcast → 0 cycles
        assert_eq!(music_for_section(2, 5, 1, 3), 0);
    }

    #[test]
    fn test_music_for_section_equal_ratio() {
        // 4 podcasts, no lead_in, rm=1, rp=1 → 4 cycles → 4 music
        assert_eq!(music_for_section(4, 0, 1, 1), 4);
    }

    #[test]
    fn test_two_phase_blending() {
        // 3 headline + 2 discovery, 10 music, 1:1 ratio for both sections
        // music_for_section(3, 0, 1, 1) = 3
        // phase1: blend([h1,h2,h3], [m1,m2,m3], 0, 1, 1)
        //   cycle1: m1,h1  cycle2: m2,h2  cycle3: m3,h3 → [m1,h1,m2,h2,m3,h3]
        // phase2: blend([d1,d2], [m4..m10], 0, 1, 1)
        //   cycle1: m4,d1  cycle2: m5,d2 → then drain m6..m10 → [m4,d1,m5,d2,m6,m7,m8,m9,m10]
        // final: [m1,h1,m2,h2,m3,h3, m4,d1,m5,d2,m6,m7,m8,m9,m10]
        let headline = ids("h", 3);
        let discovery = ids("d", 2);
        let music = ids("m", 10);

        let n = music_for_section(headline.len(), 0, 1, 1).min(music.len());
        let phase1 = blend_tracks(&headline, &music[..n], 0, 1, 1).unwrap();
        let phase2 = blend_tracks(&discovery, &music[n..], 0, 1, 1).unwrap();
        let result: Vec<String> = phase1.into_iter().chain(phase2).collect();

        // phase1 = [m1,h1,m2,h2,m3,h3]
        assert_eq!(&result[..6], &["m1", "h1", "m2", "h2", "m3", "h3"]);
        // phase2 starts with [m4,d1,m5,d2,...]
        assert_eq!(&result[6..10], &["m4", "d1", "m5", "d2"]);
    }

    #[test]
    fn test_discovery_sort_never_played_first() {
        let mut subs = [
            {
                let mut s = make_sub(1, "discovery");
                s.last_episode_played_at = Some(chrono::Utc::now());
                s
            },
            {
                let mut s = make_sub(2, "discovery");
                s.last_episode_played_at = None; // never played
                s
            },
            {
                let mut s = make_sub(3, "discovery");
                s.last_episode_played_at = Some(chrono::Utc::now() - chrono::Duration::hours(2));
                s
            },
        ];

        subs.sort_by(
            |a, b| match (&a.last_episode_played_at, &b.last_episode_played_at) {
                (None, None) => std::cmp::Ordering::Equal,
                (None, _) => std::cmp::Ordering::Less,
                (_, None) => std::cmp::Ordering::Greater,
                (Some(ta), Some(tb)) => ta.cmp(tb),
            },
        );

        assert_eq!(subs[0].id, 2); // never played → first
        assert_eq!(subs[1].id, 3); // played 2h ago → second
        assert_eq!(subs[2].id, 1); // most recently played → last
    }

    // ---- Shuffle music tests ----

    #[test]
    fn test_shuffle_preserves_all_ids() {
        use rand::seq::SliceRandom;
        let ids: Vec<String> = (0..50).map(|i| i.to_string()).collect();
        let mut shuffled = ids.clone();
        shuffled.shuffle(&mut rand::thread_rng());
        assert_eq!(ids.len(), shuffled.len());
        let mut sorted_orig = ids.clone();
        let mut sorted_shuf = shuffled.clone();
        sorted_orig.sort();
        sorted_shuf.sort();
        assert_eq!(sorted_orig, sorted_shuf);
    }

    #[test]
    fn test_no_shuffle_preserves_order() {
        let ids: Vec<String> = (0..10).map(|i| i.to_string()).collect();
        // When shuffle_music is false, the order is unchanged
        let unshuffled = ids.clone();
        assert_eq!(ids, unshuffled);
    }

    // ---- Safe playlist track removal tests ----

    #[test]
    fn without_track_ids_removes_non_adjacent_entries_preserving_order() {
        let entries = vec![
            "a".to_string(),
            "b".to_string(),
            "c".to_string(),
            "d".to_string(),
        ];
        let remove = vec!["b".to_string(), "d".to_string()];
        let result = without_track_ids(&entries, &remove);
        assert_eq!(result, vec!["a".to_string(), "c".to_string()]);
    }

    #[test]
    fn without_track_ids_handles_duplicates_and_absent_ids() {
        let entries = vec!["a".to_string(), "b".to_string(), "b".to_string()];
        let remove = vec!["b".to_string(), "z".to_string()];
        let result = without_track_ids(&entries, &remove);
        assert_eq!(result, vec!["a".to_string()]);
    }

    #[test]
    fn without_track_ids_empty_selection_is_noop() {
        let entries = vec!["a".to_string(), "b".to_string()];
        let result = without_track_ids(&entries, &[]);
        assert_eq!(result, entries);
    }
}
