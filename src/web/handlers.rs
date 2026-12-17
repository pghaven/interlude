use axum::{
    extract::State,
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
    response::IntoResponse,
    Json,
};

use super::extract::{JsonBody, QueryParams};
use futures_util::stream::Stream;
use serde::{Deserialize, Serialize};
use std::time::Duration as StdDuration;
use tokio_stream::wrappers::IntervalStream;
use tokio_stream::StreamExt as TokioStreamExt;

use crate::common::error::AppError;
use crate::podcast;
use crate::podcast_config;
use chrono::{DateTime, Utc};

use super::session::{admin_now, AdminUser, CurrentUser};
use super::state::AppState;

/// Search query parameters
#[derive(Debug, Deserialize)]
pub struct SearchParams {
    pub q: String,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_limit() -> i64 {
    20
}

// ============================================================================
// Podcast Subscription Handlers
// ============================================================================

/// Podcast list response
#[derive(Debug, Serialize)]
pub struct PodcastListResponse {
    pub podcasts: Vec<podcast_config::PodcastSubscription>,
}

/// Add podcast request
#[derive(Debug, Deserialize)]
pub struct AddPodcastRequest {
    pub name: String,
    pub album_id: String,
    #[serde(default = "default_podcast_mode")]
    pub mode: String,
}

fn default_podcast_mode() -> String {
    "latest".to_string()
}

/// Update podcast request
#[derive(Debug, Deserialize)]
pub struct UpdatePodcastRequest {
    pub mode: Option<String>,
    pub enabled: Option<bool>,
    pub sort_order: Option<i32>,
}

/// Reorder podcasts request
#[derive(Debug, Deserialize)]
pub struct ReorderPodcastsRequest {
    pub order: Vec<ReorderEntry>,
}

/// A single entry in a reorder request
#[derive(Debug, Deserialize)]
pub struct ReorderEntry {
    pub id: i32,
    pub sort_order: i32,
}

/// List all podcast subscriptions
pub async fn list_podcasts(State(state): State<AppState>, user: CurrentUser) -> impl IntoResponse {
    match podcast_config::list_subscriptions(&state.pool, user.user_id).await {
        Ok(podcasts) => (StatusCode::OK, Json(PodcastListResponse { podcasts })).into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// Add a new podcast subscription
pub async fn add_podcast(
    State(state): State<AppState>,
    user: CurrentUser,
    JsonBody(req): JsonBody<AddPodcastRequest>,
) -> impl IntoResponse {
    match podcast_config::add_subscription(
        &state.pool,
        user.user_id,
        &req.name,
        &req.album_id,
        &req.mode,
    )
    .await
    {
        Ok(sub) => (StatusCode::CREATED, Json(sub)).into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// Update a podcast subscription by numeric ID
pub async fn update_podcast(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
    JsonBody(req): JsonBody<UpdatePodcastRequest>,
) -> impl IntoResponse {
    // Look up the subscription to get the album_id
    let subs = match podcast_config::list_subscriptions(&state.pool, user.user_id).await {
        Ok(s) => s,
        Err(e) => return AppError::Internal(e).into_response(),
    };

    let sub = match subs.iter().find(|s| s.id == id) {
        Some(s) => s,
        None => {
            return AppError::NotFound("Podcast subscription not found".to_string()).into_response()
        }
    };

    let album_id = sub.album_id.clone();

    // Apply mode update if provided
    if let Some(ref mode) = req.mode {
        if let Err(e) =
            podcast_config::update_mode(&state.pool, user.user_id, &album_id, mode).await
        {
            return AppError::Internal(e).into_response();
        }
    }

    // Apply enabled update if provided
    if let Some(enabled) = req.enabled {
        if let Err(e) =
            podcast_config::set_enabled(&state.pool, user.user_id, &album_id, enabled).await
        {
            return AppError::Internal(e).into_response();
        }
    }

    // Apply sort_order update if provided
    if let Some(sort_order) = req.sort_order {
        if let Err(e) =
            podcast_config::update_sort_order(&state.pool, user.user_id, &album_id, sort_order)
                .await
        {
            return AppError::Internal(e).into_response();
        }
    }

    StatusCode::NO_CONTENT.into_response()
}

/// Delete a podcast subscription by numeric ID
pub async fn delete_podcast(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    // Look up the subscription to get the album_id
    let subs = match podcast_config::list_subscriptions(&state.pool, user.user_id).await {
        Ok(s) => s,
        Err(e) => return AppError::Internal(e).into_response(),
    };

    let sub = match subs.iter().find(|s| s.id == id) {
        Some(s) => s,
        None => {
            return AppError::NotFound("Podcast subscription not found".to_string()).into_response()
        }
    };

    match podcast_config::remove_subscription(&state.pool, user.user_id, &sub.album_id).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// Reorder podcast subscriptions
pub async fn reorder_podcasts(
    State(state): State<AppState>,
    user: CurrentUser,
    JsonBody(req): JsonBody<ReorderPodcastsRequest>,
) -> impl IntoResponse {
    let id_order: Vec<(i32, i32)> = req.order.iter().map(|e| (e.id, e.sort_order)).collect();

    match podcast_config::reorder_subscriptions(&state.pool, user.user_id, &id_order).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

// ============================================================================
// Podcast Mixer Handlers
// ============================================================================

/// Mixer config response
#[derive(Debug, Serialize)]
pub struct MixerConfigResponse {
    pub config: podcast_config::MixerConfig,
}

/// Update mixer config request — all fields optional
#[derive(Debug, Deserialize)]
pub struct UpdateMixerConfigRequest {
    pub music_playlist_id: Option<String>,
    pub podcast_playlist_name: Option<String>,
    pub blend_ratio_music: Option<u32>,
    pub blend_ratio_podcast: Option<u32>,
    pub blend_lead_in: Option<u32>,
}

/// Podcast mixer run response
#[derive(Debug, Serialize)]
pub struct PodcastMixerRunResponse {
    pub playlist_id: String,
    pub playlist_name: String,
    pub total_tracks: usize,
    pub podcast_tracks: usize,
    pub music_tracks: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Preview track entry
#[derive(Debug, Serialize)]
pub struct PreviewTrack {
    pub id: String,
    pub kind: String,
}

/// Podcast mixer preview response
#[derive(Debug, Serialize)]
pub struct PodcastMixerPreviewResponse {
    pub podcast_playlist_name: String,
    pub podcast_episodes: usize,
    pub music_tracks: usize,
    pub total_blended: usize,
    pub blend_ratio_music: u32,
    pub blend_ratio_podcast: u32,
    pub lead_in: u32,
    pub tracks: Vec<PreviewTrack>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Mark played request
#[derive(Debug, Deserialize)]
pub struct MarkPlayedRequest {
    pub track_ids: Vec<String>,
    pub mix_id: Option<i32>,
}

/// Mark played response
#[derive(Debug, Serialize)]
pub struct MarkPlayedResponse {
    pub marked: usize,
    pub removed_from_playlist: usize,
}

/// Podcast mixer status response
#[derive(Debug, Serialize)]
pub struct PodcastMixerStatusResponse {
    /// When a run last wrote the mix's playlist (RFC 3339), or `None` if never.
    pub last_run: Option<String>,
}

/// `?mix_id=` on the status route; without it, the default mix.
#[derive(Debug, Deserialize)]
pub struct MixerStatusParams {
    pub mix_id: Option<i32>,
}

/// Podcast mixer track entry (for the tracks endpoint)
#[derive(Debug, Serialize)]
pub struct PodcastMixerTrack {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<i32>,
    /// True when the song's album is one of the podcasts this playlist's run blends
    /// (switched on); only those rows offer Hide (#34).
    pub is_podcast: bool,
}

/// For each song, whether its album is one of `podcast_album_ids`.
pub fn mark_podcasts(
    songs: &[crate::common::navidrome::Song],
    podcast_album_ids: &std::collections::HashSet<String>,
) -> Vec<bool> {
    songs
        .iter()
        .map(|s| {
            s.album_id
                .as_ref()
                .is_some_and(|a| podcast_album_ids.contains(a))
        })
        .collect()
}

/// The tracks endpoints' rows from a playlist's songs.
fn mixer_tracks(
    songs: Vec<crate::common::navidrome::Song>,
    podcast_album_ids: &std::collections::HashSet<String>,
) -> Vec<PodcastMixerTrack> {
    let marks = mark_podcasts(&songs, podcast_album_ids);
    songs
        .into_iter()
        .zip(marks)
        .map(|(s, is_podcast)| PodcastMixerTrack {
            id: s.id,
            title: s.title,
            artist: s.artist,
            album: s.album,
            duration: s.duration,
            is_podcast,
        })
        .collect()
}

/// Podcast mixer tracks response
#[derive(Debug, Serialize)]
pub struct PodcastMixerTracksResponse {
    pub playlist_id: String,
    pub playlist_name: String,
    pub tracks: Vec<PodcastMixerTrack>,
}

/// GET /api/podcast-mixer/config — returns current mixer configuration
pub async fn get_podcast_mixer_config(
    State(state): State<AppState>,
    user: CurrentUser,
) -> impl IntoResponse {
    match podcast_config::get_mixer_config(&state.pool, user.user_id).await {
        Ok(config) => (StatusCode::OK, Json(MixerConfigResponse { config })).into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// PUT /api/podcast-mixer/config — update mixer configuration keys
pub async fn update_podcast_mixer_config(
    State(state): State<AppState>,
    user: CurrentUser,
    JsonBody(req): JsonBody<UpdateMixerConfigRequest>,
) -> impl IntoResponse {
    let mut errs: Vec<String> = Vec::new();
    if let Some(v) = req.blend_ratio_music {
        if v < 1 {
            errs.push("blend_ratio_music: must be at least 1".to_string());
        }
    }
    if let Some(v) = req.blend_ratio_podcast {
        if v < 1 {
            errs.push("blend_ratio_podcast: must be at least 1".to_string());
        }
    }
    if let Some(ref name) = req.podcast_playlist_name {
        if let Err(e) = podcast_config::validate_mix_name("podcast_playlist_name", name) {
            errs.push(e.to_string());
        }
    }
    if !errs.is_empty() {
        return AppError::Validation(errs).into_response();
    }

    if let Some(ref val) = req.music_playlist_id {
        if let Err(e) =
            podcast_config::set_mixer_config(&state.pool, user.user_id, "music_playlist_id", val)
                .await
        {
            return AppError::Internal(e).into_response();
        }
    }
    if let Some(ref val) = req.podcast_playlist_name {
        if let Err(e) = podcast_config::set_mixer_config(
            &state.pool,
            user.user_id,
            "podcast_playlist_name",
            val,
        )
        .await
        {
            return AppError::Internal(e).into_response();
        }
    }
    if let Some(val) = req.blend_ratio_music {
        if let Err(e) = podcast_config::set_mixer_config(
            &state.pool,
            user.user_id,
            "blend_ratio_music",
            &val.to_string(),
        )
        .await
        {
            return AppError::Internal(e).into_response();
        }
    }
    if let Some(val) = req.blend_ratio_podcast {
        if let Err(e) = podcast_config::set_mixer_config(
            &state.pool,
            user.user_id,
            "blend_ratio_podcast",
            &val.to_string(),
        )
        .await
        {
            return AppError::Internal(e).into_response();
        }
    }
    if let Some(val) = req.blend_lead_in {
        if let Err(e) = podcast_config::set_mixer_config(
            &state.pool,
            user.user_id,
            "blend_lead_in",
            &val.to_string(),
        )
        .await
        {
            return AppError::Internal(e).into_response();
        }
    }

    // Return updated config
    match podcast_config::get_mixer_config(&state.pool, user.user_id).await {
        Ok(config) => (StatusCode::OK, Json(MixerConfigResponse { config })).into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// Map a mixer failure to a response. A missing music playlist is a
/// configuration problem the user can fix, so it carries its message as a 409
/// instead of becoming an opaque 500 (#63). Anything else stays internal.
fn mixer_error(user: &CurrentUser, e: anyhow::Error) -> AppError {
    match navidrome_error(user, e) {
        AppError::Internal(e) => mixer_internal(e),
        other => other,
    }
}

/// A failed Navidrome call made as `user`. For a session client, a refused token
/// (Subsonic error 40 or 41: password changed, account removed) means "Sign in
/// again". For the API key (the env account) a refusal is a server configuration
/// problem, so it stays a 500 and never a 401 that would make a script loop or the
/// page sign out for nothing.
fn navidrome_error(user: &CurrentUser, e: anyhow::Error) -> AppError {
    if !user.via_api_key && super::auth_routes::navidrome_auth_failed(&e) {
        return AppError::SessionRefused(user.user_id);
    }
    AppError::Internal(e)
}

/// The mix `id` when it is this person's; a missing mix and another person's mix
/// both read as not found.
pub async fn require_mix(
    pool: &sqlx::PgPool,
    user_id: i32,
    id: i32,
) -> Result<podcast_config::PodcastMix, AppError> {
    match podcast_config::get_mix_by_id(pool, user_id, id).await {
        Ok(Some(mix)) => Ok(mix),
        Ok(None) => Err(AppError::NotFound("mix not found".to_string())),
        Err(e) => Err(AppError::Internal(e)),
    }
}

fn mixer_internal(e: anyhow::Error) -> AppError {
    if e.downcast_ref::<podcast::NothingToBlend>().is_some() {
        return AppError::Conflict(e.to_string());
    }
    match e.downcast_ref::<podcast::MusicPlaylistNotFound>() {
        Some(missing) => {
            tracing::warn!("podcast mixer: {:#}", e);
            AppError::Conflict(missing.to_string())
        }
        None => AppError::Internal(e),
    }
}

/// POST /api/podcast-mixer/run — execute the podcast mixer, updating Navidrome
pub async fn run_podcast_mixer(
    State(state): State<AppState>,
    user: CurrentUser,
) -> impl IntoResponse {
    let nd = &user.navidrome;

    match podcast::update_podcast_playlist(nd, &state.pool, user.user_id).await {
        Ok(result) => (
            StatusCode::OK,
            Json(PodcastMixerRunResponse {
                playlist_id: result.playlist_id,
                playlist_name: result.playlist_name,
                total_tracks: result.total_tracks,
                podcast_tracks: result.podcast_tracks,
                music_tracks: result.music_tracks,
                warnings: result.warnings,
            }),
        )
            .into_response(),
        Err(e) => mixer_error(&user, e).into_response(),
    }
}

/// GET /api/podcast-mixer/preview — preview what the mixer would produce without modifying Navidrome
pub async fn preview_podcast_mixer(
    State(state): State<AppState>,
    user: CurrentUser,
) -> impl IntoResponse {
    let nd = &user.navidrome;

    let config = match podcast_config::get_mixer_config(&state.pool, user.user_id).await {
        Ok(c) => c,
        Err(e) => return AppError::Internal(e).into_response(),
    };

    let episode_ids = match podcast::collect_all_episodes(nd, &state.pool, user.user_id).await {
        Ok(ids) => ids,
        Err(e) => return navidrome_error(&user, e).into_response(),
    };
    let hidden = match crate::episode_hides::hidden_song_ids(&state.pool, user.user_id).await {
        Ok(h) => h,
        Err(e) => return AppError::Internal(e).into_response(),
    };
    let episode_ids = podcast::drop_hidden(episode_ids, &hidden);

    let music = match podcast::load_music_pool(nd, &config.music_playlist_id).await {
        Ok(m) => m,
        Err(e) => return mixer_error(&user, e).into_response(),
    };
    let music_ids = music.ids;

    let blended = match podcast::blend_tracks(
        &episode_ids,
        &music_ids,
        config.blend_lead_in,
        config.blend_ratio_music,
        config.blend_ratio_podcast,
    ) {
        Ok(b) => b,
        Err(e) => return AppError::Internal(e).into_response(),
    };

    let tracks: Vec<PreviewTrack> = blended
        .iter()
        .map(|tid| PreviewTrack {
            id: tid.clone(),
            kind: if episode_ids.contains(tid) {
                "podcast".to_string()
            } else {
                "music".to_string()
            },
        })
        .collect();

    (
        StatusCode::OK,
        Json(PodcastMixerPreviewResponse {
            podcast_playlist_name: config.podcast_playlist_name,
            podcast_episodes: episode_ids.len(),
            music_tracks: music_ids.len(),
            total_blended: blended.len(),
            blend_ratio_music: config.blend_ratio_music,
            blend_ratio_podcast: config.blend_ratio_podcast,
            lead_in: config.blend_lead_in,
            tracks,
            warnings: music.warning.into_iter().collect(),
        }),
    )
        .into_response()
}

/// POST /api/podcast-mixer/mark-played — mark episodes as played and remove from playlist
pub async fn mark_podcast_played(
    State(state): State<AppState>,
    user: CurrentUser,
    JsonBody(req): JsonBody<MarkPlayedRequest>,
) -> impl IntoResponse {
    if req.track_ids.is_empty() {
        return AppError::Validation(vec!["track_ids must not be empty".to_string()])
            .into_response();
    }

    let nd = &user.navidrome;

    // Another person's mix (or none) answers 404 before Navidrome is touched.
    let mix = match req.mix_id {
        Some(mix_id) => match require_mix(&state.pool, user.user_id, mix_id).await {
            Ok(m) => Some(m),
            Err(e) => return e.into_response(),
        },
        None => None,
    };

    // The albums come first (#34): a refusal here marks nothing. They feed the
    // Discovery rotation timestamps below.
    let albums = match podcast::albums_of_tracks(nd, &req.track_ids).await {
        Ok(albums) => albums,
        Err(e) => return navidrome_error(&user, e).into_response(),
    };

    let result = match &mix {
        Some(mix) => {
            podcast::mark_episodes_played_in(nd, &req.track_ids, &mix.podcast_playlist_name).await
        }
        None => podcast::mark_episodes_played(nd, &state.pool, user.user_id, &req.track_ids).await,
    };
    // A refused login stops here: no rotation timestamps are written (#34).
    let result = match result {
        Err(e) if super::auth_routes::navidrome_auth_failed(&e) => {
            return navidrome_error(&user, e).into_response()
        }
        other => other,
    };
    // Update Discovery rotation timestamps (non-fatal).
    if let Err(e) =
        podcast_config::update_last_played_for_albums(&state.pool, user.user_id, &albums).await
    {
        tracing::warn!("Failed to update last_episode_played_at: {}", e);
    }
    match result {
        Ok(removed) => (
            StatusCode::OK,
            Json(MarkPlayedResponse {
                marked: req.track_ids.len(),
                removed_from_playlist: removed,
            }),
        )
            .into_response(),
        Err(e) => navidrome_error(&user, e).into_response(),
    }
}

/// GET /api/podcast-mixer/status?mix_id= : when a run last wrote that mix's playlist
/// (#42), or the default mix's without `mix_id`. Another person's mix is 404.
pub async fn podcast_mixer_status(
    State(state): State<AppState>,
    user: CurrentUser,
    QueryParams(params): QueryParams<MixerStatusParams>,
) -> Result<Json<PodcastMixerStatusResponse>, AppError> {
    let last_run = match params.mix_id {
        Some(id) => {
            require_mix(&state.pool, user.user_id, id)
                .await?
                .last_run_at
        }
        None => podcast_config::find_default_mix(&state.pool, user.user_id)
            .await?
            .and_then(|mix| mix.last_run_at),
    };
    Ok(Json(PodcastMixerStatusResponse {
        last_run: last_run.map(|dt| dt.to_rfc3339()),
    }))
}

// ─── Episode hides (#20) ─────────────────────────────────────────────────────

/// A Navidrome song id from the path: non-empty and at most 255 bytes. It is only
/// ever used as a bound parameter.
fn checked_song_id(song_id: &str) -> Result<(), AppError> {
    if song_id.is_empty() || song_id.len() > 255 {
        return Err(AppError::Validation(vec![
            "song_id: must be 1 to 255 bytes".to_string(),
        ]));
    }
    Ok(())
}

/// What `getSong` says about a hidden episode (#34).
#[derive(Debug, PartialEq, Eq)]
enum HideLookup {
    /// Still in the library, with its title.
    Found(String),
    /// Navidrome reports the song not found: the hide can go.
    Gone,
    /// Navidrome did not answer usefully: keep the hide, say so.
    Unreachable,
}

/// What the hidden list shows while Navidrome cannot be asked.
const UNREACHABLE_TITLE: &str = "Can't reach Navidrome right now";

/// What the hidden list shows for a song that looks gone while every other hide
/// does too: kept, since that is an outage rather than a deletion.
const NOT_IN_LIBRARY_TITLE: &str = "Not in the library right now";

/// Sort a hide's `getSong` result. Only a refused login is an error (it ends the
/// sessions); only an explicit "not found" counts as gone, so an outage deletes
/// nothing.
fn classify_hide(
    result: anyhow::Result<crate::common::navidrome::Song>,
) -> Result<HideLookup, anyhow::Error> {
    match result {
        Ok(song) => Ok(HideLookup::Found(song.title)),
        Err(e) if super::auth_routes::navidrome_auth_failed(&e) => Err(e),
        Err(e)
            if e.chain().any(|c| {
                c.downcast_ref::<crate::common::navidrome::SubsonicApiError>()
                    .is_some_and(|api| api.is_not_found())
            }) =>
        {
            Ok(HideLookup::Gone)
        }
        Err(_) => Ok(HideLookup::Unreachable),
    }
}

#[derive(Debug, Serialize)]
pub struct HiddenEpisode {
    pub song_id: String,
    pub title: String,
}

/// GET /api/episode-hides: this person's hidden episodes with their titles,
/// newest hide first.
pub async fn list_episode_hides(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<Vec<HiddenEpisode>>, AppError> {
    let ids = crate::episode_hides::hidden_song_ids_newest_first(&state.pool, user.user_id).await?;
    // At most 8 lookups at once, in list order.
    let lookups: Vec<_> = ids
        .iter()
        .map(|id| async { classify_hide(user.navidrome.get_song(id).await) })
        .collect();
    let results: Vec<Result<HideLookup, anyhow::Error>> = futures_util::StreamExt::collect(
        futures_util::StreamExt::buffered(futures_util::stream::iter(lookups), 8),
    )
    .await;
    let results: Vec<HideLookup> = results
        .into_iter()
        .map(|r| r.map_err(|e| navidrome_error(&user, e)))
        .collect::<Result<_, _>>()?;
    // Every hide gone at once is an outage (an unmounted NAS whose files a scan
    // marked missing, or the Podcasts library taken away), not a cleanup: prune
    // only when Navidrome still finds at least one of them (#34 review).
    let can_prune = results.iter().any(|r| matches!(r, HideLookup::Found(_)));
    let mut out = Vec::with_capacity(ids.len());
    for (song_id, result) in ids.into_iter().zip(results) {
        let title = match result {
            HideLookup::Found(title) => title,
            HideLookup::Unreachable => UNREACHABLE_TITLE.to_string(),
            HideLookup::Gone if !can_prune => NOT_IN_LIBRARY_TITLE.to_string(),
            // Navidrome no longer has it: drop this person's hide (#34).
            HideLookup::Gone => {
                if let Err(e) =
                    crate::episode_hides::unhide_episode(&state.pool, user.user_id, &song_id).await
                {
                    let username = &user.username;
                    tracing::warn!("pruning hide {song_id:?} for {username:?}: {e:#}");
                }
                continue;
            }
        };
        out.push(HiddenEpisode { song_id, title });
    }
    Ok(Json(out))
}

/// PUT /api/episode-hides/:song_id: hide an episode from this person's mixes.
pub async fn hide_episode(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(song_id): axum::extract::Path<String>,
) -> Result<StatusCode, AppError> {
    checked_song_id(&song_id)?;
    crate::episode_hides::hide_episode(&state.pool, user.user_id, &song_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// DELETE /api/episode-hides/:song_id: bring an episode back into this person's mixes.
pub async fn unhide_episode(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(song_id): axum::extract::Path<String>,
) -> Result<StatusCode, AppError> {
    checked_song_id(&song_id)?;
    crate::episode_hides::unhide_episode(&state.pool, user.user_id, &song_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/podcast-mixer/tracks — returns tracks in the current podcast mixer playlist
pub async fn podcast_mixer_tracks(
    State(state): State<AppState>,
    user: CurrentUser,
) -> impl IntoResponse {
    let nd = &user.navidrome;

    let config = match podcast_config::get_mixer_config(&state.pool, user.user_id).await {
        Ok(c) => c,
        Err(e) => return AppError::Internal(e).into_response(),
    };

    // Find the podcast playlist by name
    let playlists = match nd.get_playlists().await {
        Ok(p) => p,
        Err(e) => return navidrome_error(&user, e).into_response(),
    };

    let target =
        crate::podcast::find_own_playlist(&playlists, &config.podcast_playlist_name, nd.username());

    let playlist_entry = match target {
        Some(p) => match nd.get_playlist(&p.id).await {
            Ok(full) => full,
            Err(e) => return navidrome_error(&user, e).into_response(),
        },
        None => {
            return (
                StatusCode::OK,
                Json(PodcastMixerTracksResponse {
                    playlist_id: String::new(),
                    playlist_name: config.podcast_playlist_name,
                    tracks: Vec::new(),
                }),
            )
                .into_response();
        }
    };

    // The Hide marker follows what this (legacy) run blends: every subscription
    // switched on (`collect_all_episodes`). A switched-off one offers no Hide (#34).
    let subs = match podcast_config::list_subscriptions(&state.pool, user.user_id).await {
        Ok(v) => v,
        Err(e) => return AppError::Internal(e).into_response(),
    };
    let album_ids = subs
        .into_iter()
        .filter(|s| s.enabled)
        .map(|s| s.album_id)
        .collect();
    let tracks = mixer_tracks(playlist_entry.entry.unwrap_or_default(), &album_ids);

    (
        StatusCode::OK,
        Json(PodcastMixerTracksResponse {
            playlist_id: playlist_entry.id,
            playlist_name: playlist_entry.name,
            tracks,
        }),
    )
        .into_response()
}

// ============================================================================
// Navidrome Search Handlers (for podcast mixer autocomplete)
// ============================================================================

/// Album info from Navidrome search (via Subsonic API)
#[derive(Debug, Serialize)]
pub struct NavidromeAlbumInfo {
    pub id: String,
    pub name: String,
    pub artist: Option<String>,
}

/// Navidrome album search response
#[derive(Debug, Serialize)]
pub struct NavidromeAlbumSearchResponse {
    pub albums: Vec<NavidromeAlbumInfo>,
}

/// Playlist info from Navidrome
#[derive(Debug, Serialize)]
pub struct NavidromePlaylistInfo {
    pub id: String,
    pub name: String,
    pub song_count: Option<i32>,
    pub duration: Option<i32>,
}

/// Navidrome playlist list response
#[derive(Debug, Serialize)]
pub struct NavidromePlaylistListResponse {
    pub playlists: Vec<NavidromePlaylistInfo>,
}

/// GET /api/navidrome/albums/search — search Navidrome albums via Subsonic search3
pub async fn search_navidrome_albums(
    user: CurrentUser,
    QueryParams(params): QueryParams<SearchParams>,
) -> impl IntoResponse {
    let nd = &user.navidrome;

    let limit = (params.limit as usize).min(50);

    match nd.search3(&params.q, limit, None).await {
        Ok(result) => {
            let albums: Vec<NavidromeAlbumInfo> = result
                .album
                .into_iter()
                .map(|a| NavidromeAlbumInfo {
                    id: a.id,
                    name: a.name,
                    artist: a.artist,
                })
                .collect();

            (
                StatusCode::OK,
                Json(NavidromeAlbumSearchResponse { albums }),
            )
                .into_response()
        }
        Err(e) => navidrome_error(&user, e).into_response(),
    }
}

/// GET /api/navidrome/playlists — list all Navidrome playlists
pub async fn list_navidrome_playlists(user: CurrentUser) -> impl IntoResponse {
    let nd = &user.navidrome;

    match nd.get_playlists().await {
        Ok(playlists) => {
            let items: Vec<NavidromePlaylistInfo> = playlists
                .into_iter()
                .map(|p| NavidromePlaylistInfo {
                    id: p.id,
                    name: p.name,
                    song_count: p.song_count,
                    duration: p.duration,
                })
                .collect();

            (
                StatusCode::OK,
                Json(NavidromePlaylistListResponse { playlists: items }),
            )
                .into_response()
        }
        Err(e) => navidrome_error(&user, e).into_response(),
    }
}

// ── Podcast Downloads API ─────────────────────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct PodcastFeedResponse {
    pub id: i32,
    pub rss_url: String,
    pub title: Option<String>,
    pub publisher: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub playback_speed: Option<f32>,
    pub silence_removal_enabled: bool,
    pub transcription_enabled: bool,
    pub max_episodes_override: Option<i32>,
    pub max_age_days_override: Option<i32>,
    pub check_interval_minutes: i32,
    pub sponsorblock_enabled: bool,
    pub sponsorblock_categories: Vec<String>,
    pub youtube_channel_url: Option<String>,
    pub episode_counts: EpisodeCounts,
    /// Removal requested; the worker is deleting the episodes (#261).
    pub removing: bool,
    /// Removing, but an episode's delete has given up after retries.
    pub removal_stalled: bool,
}

#[derive(Debug, Serialize, Default)]
pub struct EpisodeCounts {
    pub pending: i64,
    pub downloading: i64,
    pub completed: i64,
    pub failed: i64,
}

fn default_sponsorblock_categories() -> Vec<String> {
    vec!["sponsor".to_string()]
}

#[derive(Debug, Deserialize)]
pub struct AddPodcastFeedRequest {
    pub rss_url: String,
    pub playback_speed: Option<f32>,
    #[serde(default)]
    pub silence_removal_enabled: bool,
    #[serde(default)]
    pub transcription_enabled: bool,
    pub max_episodes_override: Option<i32>,
    pub max_age_days_override: Option<i32>,
    /// None means the install's check interval (`PODCAST_CHECK_INTERVAL_MINUTES`).
    pub check_interval_minutes: Option<i32>,
    #[serde(default)]
    pub sponsorblock_enabled: bool,
    #[serde(default = "default_sponsorblock_categories")]
    pub sponsorblock_categories: Vec<String>,
    pub youtube_channel_url: Option<String>,
}

impl AddPodcastFeedRequest {
    /// A plain add of `rss_url`: what an add with no settings stores. It has no
    /// interval of its own, so the feed gets the install's.
    fn plain(rss_url: String) -> Self {
        AddPodcastFeedRequest {
            rss_url,
            playback_speed: None,
            silence_removal_enabled: false,
            transcription_enabled: false,
            max_episodes_override: None,
            max_age_days_override: None,
            check_interval_minutes: None,
            sponsorblock_enabled: false,
            sponsorblock_categories: default_sponsorblock_categories(),
            youtube_channel_url: None,
        }
    }

    /// True when the request sets any processing, retention, schedule or source
    /// setting a plain add would not store; only an admin may (R23).
    ///
    /// `install_interval` is the install's check interval: sending that value is
    /// not an override.
    fn has_overrides(&self, install_interval: i32) -> bool {
        let AddPodcastFeedRequest {
            rss_url: _,
            playback_speed,
            silence_removal_enabled,
            transcription_enabled,
            max_episodes_override,
            max_age_days_override,
            check_interval_minutes,
            sponsorblock_enabled,
            sponsorblock_categories,
            youtube_channel_url,
        } = self;
        let plain = Self::plain(String::new());
        playback_speed.is_some()
            || *silence_removal_enabled != plain.silence_removal_enabled
            || *transcription_enabled != plain.transcription_enabled
            || max_episodes_override.is_some()
            || max_age_days_override.is_some()
            || check_interval_minutes.is_some_and(|m| m != install_interval)
            || *sponsorblock_enabled != plain.sponsorblock_enabled
            || *sponsorblock_categories != plain.sponsorblock_categories
            || youtube_channel_url.is_some()
    }
}

struct CountRow {
    feed_id: i32,
    status: String,
    count: i64,
}

impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for CountRow {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> sqlx::Result<Self> {
        use sqlx::Row;
        Ok(CountRow {
            feed_id: row.try_get("feed_id")?,
            status: row.try_get("status")?,
            count: row.try_get("count")?,
        })
    }
}

/// GET /api/podcast-feeds — list all podcast feed subscriptions with episode counts
pub async fn list_podcast_feeds(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> Result<Json<Vec<PodcastFeedResponse>>, AppError> {
    let feeds = sqlx::query_as::<_, crate::podcast_download_models::PodcastFeed>(
        "SELECT * FROM podcast_feeds ORDER BY id ASC",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let counts = sqlx::query_as::<_, CountRow>(
        "SELECT feed_id, status, COUNT(*)::bigint as count FROM podcast_episodes GROUP BY feed_id, status"
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let stalled: std::collections::HashSet<i32> = sqlx::query_scalar::<_, i32>(
        "SELECT DISTINCT feed_id FROM podcast_episodes \
         WHERE delete_requested_at IS NOT NULL AND delete_attempts >= $1",
    )
    .bind(crate::podcast_worker_cleanup::MAX_DELETE_ATTEMPTS)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?
    .into_iter()
    .collect();

    let mut counts_map: std::collections::HashMap<i32, EpisodeCounts> =
        std::collections::HashMap::new();
    for row in counts {
        let entry = counts_map.entry(row.feed_id).or_default();
        match row.status.as_str() {
            "pending" => entry.pending = row.count,
            "downloading" => entry.downloading = row.count,
            "staged" | "processed" | "completed" => entry.completed += row.count,
            "failed" => entry.failed = row.count,
            _ => {}
        }
    }

    let response = feeds
        .into_iter()
        .map(|f| {
            let episode_counts = counts_map.remove(&f.id).unwrap_or_default();
            let removing = f.remove_requested_at.is_some();
            PodcastFeedResponse {
                id: f.id,
                rss_url: f.rss_url,
                title: f.title,
                publisher: f.publisher,
                last_checked_at: f.last_checked_at,
                last_error: f.last_error,
                playback_speed: f.playback_speed,
                silence_removal_enabled: f.silence_removal_enabled,
                transcription_enabled: f.transcription_enabled,
                max_episodes_override: f.max_episodes_override,
                max_age_days_override: f.max_age_days_override,
                check_interval_minutes: f.check_interval_minutes,
                sponsorblock_enabled: f.sponsorblock_enabled,
                sponsorblock_categories: f.sponsorblock_categories,
                youtube_channel_url: f.youtube_channel_url,
                episode_counts,
                removing,
                removal_stalled: removing && stalled.contains(&f.id),
            }
        })
        .collect();

    Ok(Json(response))
}

/// POST /api/podcast-feeds: add a new podcast feed subscription. Anyone may add
/// a feed; only a Navidrome admin may choose its settings. Anyone else's settings
/// are dropped and the feed gets the install's defaults (R23).
pub async fn add_podcast_feed(
    State(state): State<AppState>,
    user: CurrentUser,
    JsonBody(req): JsonBody<AddPodcastFeedRequest>,
) -> Result<Json<AddPodcastFeedResponse>, AppError> {
    // A feed makes the server download into everyone's library, so the person must
    // still be accepted by Navidrome right now, not just hold a session (#34).
    if !user.via_api_key {
        if let Err(e) = user.navidrome.ping().await {
            if super::auth_routes::navidrome_auth_failed(&e) {
                return Err(AppError::SessionRefused(user.user_id));
            }
            let username = &user.username;
            tracing::warn!("feed add by {username:?}: Navidrome: {e:#}");
            return Err(super::auth_routes::navidrome_unavailable(&e));
        }
    }
    let mut req = req;
    // An empty YouTube channel URL means none, as on PATCH.
    if req.youtube_channel_url.as_deref() == Some("") {
        req.youtube_channel_url = None;
    }
    let mut errs: Vec<String> = Vec::new();
    if crate::common::validation::validate_http_url(&req.rss_url).is_err() {
        errs.push("rss_url: must be an http or https URL".to_string());
    }
    if let Some(ref url) = req.youtube_channel_url {
        if crate::common::validation::validate_http_url(url).is_err() {
            errs.push("youtube_channel_url: must be an http or https URL".to_string());
        }
    }
    errs.extend(crate::podcast_feed_cli::feed_setting_errors(
        req.max_episodes_override,
        req.max_age_days_override,
        req.check_interval_minutes,
    ));
    if !errs.is_empty() {
        return Err(AppError::Validation(errs));
    }

    if let Some(s) = req.playback_speed {
        crate::podcast_worker_audio::validate_speed(s)
            .map_err(|e| AppError::Validation(vec![e.to_string()]))?;
    }

    // Fails closed: not an admin, or Navidrome cannot say, means a plain add.
    let install_interval = state.config.podcast_config.check_interval_minutes as i32;
    // Why the request's settings were dropped, if they were; the reply says so (#34).
    let mut dropped: Option<&'static str> = None;
    let req = if req.has_overrides(install_interval) {
        match admin_now(&state, &user).await {
            Ok(true) => req,
            Ok(false) => {
                let username = &user.username;
                tracing::info!("{username:?} added a feed; their settings were dropped");
                dropped = Some("not_admin");
                AddPodcastFeedRequest::plain(req.rss_url)
            }
            // A refused token ends the person's sessions and stores nothing (#34).
            Err(e @ AppError::SessionRefused(_)) => return Err(e),
            // Navidrome did not answer (logged by `admin_now`), or the stored flag
            // could not be written.
            Err(_) => {
                let username = &user.username;
                tracing::warn!(
                    "{username:?} added a feed; settings dropped, the admin check failed"
                );
                dropped = Some("admin_check_failed");
                AddPodcastFeedRequest::plain(req.rss_url)
            }
        }
    } else {
        req
    };
    if crate::podcast_feed_removal::is_being_removed(&state.pool, &req.rss_url)
        .await
        .map_err(AppError::Internal)?
    {
        return Err(AppError::Validation(vec![format!(
            "rss_url: {}",
            crate::podcast_feed_cli::FEED_BEING_REMOVED
        )]));
    }

    crate::podcast_feed_cli::handle_add(
        &state.pool,
        &state.config,
        req.rss_url.clone(),
        req.playback_speed,
        req.silence_removal_enabled,
        req.transcription_enabled,
        req.max_episodes_override,
        req.max_age_days_override,
        req.check_interval_minutes,
        req.sponsorblock_enabled,
        Some(req.sponsorblock_categories),
        req.youtube_channel_url,
    )
    .await
    .map_err(|e| {
        // A feed on the home network is refused, not an internal error (#33).
        if crate::common::safe_fetch::is_blocked(&e) {
            AppError::Validation(vec![format!(
                "rss_url: {}",
                crate::common::safe_fetch::BLOCKED
            )])
        } else {
            AppError::Internal(e)
        }
    })?;

    let feed = sqlx::query_as::<_, crate::podcast_download_models::PodcastFeed>(
        "SELECT * FROM podcast_feeds WHERE rss_url = $1",
    )
    .bind(&req.rss_url)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let feed = PodcastFeedResponse {
        id: feed.id,
        rss_url: feed.rss_url,
        title: feed.title,
        publisher: feed.publisher,
        last_checked_at: feed.last_checked_at,
        last_error: feed.last_error,
        playback_speed: feed.playback_speed,
        silence_removal_enabled: feed.silence_removal_enabled,
        transcription_enabled: feed.transcription_enabled,
        max_episodes_override: feed.max_episodes_override,
        max_age_days_override: feed.max_age_days_override,
        check_interval_minutes: feed.check_interval_minutes,
        sponsorblock_enabled: feed.sponsorblock_enabled,
        sponsorblock_categories: feed.sponsorblock_categories,
        youtube_channel_url: feed.youtube_channel_url,
        episode_counts: EpisodeCounts::default(),
        removing: false,
        removal_stalled: false,
    };
    Ok(Json(AddPodcastFeedResponse {
        feed,
        settings_dropped: dropped.is_some(),
        settings_dropped_reason: dropped,
    }))
}

/// The reply to `POST /api/podcast-feeds`: the feed, and whether the request's
/// settings were dropped (`not_admin` or `admin_check_failed`), so the page and API
/// callers can tell (#34).
#[derive(Debug, Serialize)]
pub struct AddPodcastFeedResponse {
    #[serde(flatten)]
    feed: PodcastFeedResponse,
    settings_dropped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_dropped_reason: Option<&'static str>,
}

// ============================================================
// DELETE/PATCH /api/podcast-feeds/:id + episode list
// ============================================================

#[derive(Debug, Deserialize)]
pub struct UpdatePodcastFeedRequest {
    pub playback_speed: Option<f32>,
    pub silence_removal_enabled: Option<bool>,
    pub transcription_enabled: Option<bool>,
    pub max_episodes_override: Option<i32>,
    pub max_age_days_override: Option<i32>,
    pub check_interval_minutes: Option<i32>,
    pub sponsorblock_enabled: Option<bool>,
    pub sponsorblock_categories: Option<Vec<String>>,
    pub youtube_channel_url: Option<String>,
    pub clear_youtube_channel_url: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct EpisodeListParams {
    #[serde(default = "default_episode_page")]
    pub page: i64,
    #[serde(default = "default_episode_per_page")]
    pub per_page: i64,
}
fn default_episode_page() -> i64 {
    1
}
fn default_episode_per_page() -> i64 {
    20
}

#[derive(Debug, Serialize)]
pub struct EpisodeListResponse {
    pub feed_id: i32,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
    pub episodes: Vec<EpisodeItem>,
}

#[derive(Debug, Serialize)]
pub struct EpisodeItem {
    pub id: i32,
    pub title: Option<String>,
    pub published_at: Option<DateTime<Utc>>,
    pub status: String,
    pub error_message: Option<String>,
    pub duration_seconds: Option<i32>,
    pub file_size_bytes: Option<i64>,
    pub final_path: Option<String>,
    pub sponsorblock_status: Option<String>,
    pub sponsorblock_segments_count: Option<i64>,
    /// True once a delete was requested and the worker has not yet removed it.
    pub delete_requested: bool,
    /// The last error from a failed delete attempt, while a request is pending.
    pub delete_error: Option<String>,
    /// The worker used up its automatic attempts and is waiting for the user
    /// to retry or cancel (#130).
    pub delete_stalled: bool,
}

/// What the episode row shows about a pending delete: the last error (only
/// while a request is pending, so a cancelled request's error can't leak) and
/// whether the worker has stopped retrying on its own (#130).
fn delete_request_state(
    requested: bool,
    attempts: i32,
    error: Option<String>,
) -> (Option<String>, bool) {
    if !requested {
        return (None, false);
    }
    let stalled = attempts >= crate::podcast_worker_cleanup::MAX_DELETE_ATTEMPTS;
    (error, stalled)
}

/// DELETE /api/podcast-feeds/:id — request removal of a podcast feed (#261).
/// Records intent only: the worker deletes the episodes' files and Navidrome
/// records and then the feed, because this process must not touch the NAS.
pub async fn remove_podcast_feed(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> Result<StatusCode, AppError> {
    match crate::podcast_feed_removal::request_removal(&state.pool, id)
        .await
        .map_err(AppError::Internal)?
    {
        Some(_) => {
            let username = &admin.username;
            tracing::info!("{username:?} asked to remove feed #{id}");
            Ok(StatusCode::ACCEPTED)
        }
        None => Err(AppError::NotFound(format!("Feed #{} not found", id))),
    }
}

/// PATCH /api/podcast-feeds/:id — update feed settings
pub async fn update_podcast_feed(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
    JsonBody(req): JsonBody<UpdatePodcastFeedRequest>,
) -> Result<StatusCode, AppError> {
    let mut errs: Vec<String> = Vec::new();
    if let Some(ref url) = req.youtube_channel_url {
        if !url.is_empty() && crate::common::validation::validate_http_url(url).is_err() {
            errs.push("youtube_channel_url: must be an http or https URL".to_string());
        }
    }
    errs.extend(crate::podcast_feed_cli::feed_setting_errors(
        req.max_episodes_override,
        req.max_age_days_override,
        req.check_interval_minutes,
    ));
    if !errs.is_empty() {
        return Err(AppError::Validation(errs));
    }

    if let Some(s) = req.playback_speed {
        crate::podcast_worker_audio::validate_speed(s)
            .map_err(|e| AppError::Validation(vec![e.to_string()]))?;
    }

    let result = sqlx::query(
        r#"UPDATE podcast_feeds
           SET playback_speed = $1,
               silence_removal_enabled = COALESCE($2, silence_removal_enabled),
               transcription_enabled = COALESCE($3, transcription_enabled),
               max_episodes_override = $4,
               max_age_days_override = $5,
               check_interval_minutes = COALESCE($6, check_interval_minutes),
               sponsorblock_enabled = COALESCE($7, sponsorblock_enabled),
               sponsorblock_categories = COALESCE($8, sponsorblock_categories),
               youtube_channel_url = CASE
                   WHEN $9 = true THEN NULL
                   WHEN $10 IS NOT NULL THEN $10
                   ELSE youtube_channel_url
               END,
               updated_at = NOW()
           WHERE id = $11"#,
    )
    .bind(req.playback_speed)
    .bind(req.silence_removal_enabled)
    .bind(req.transcription_enabled)
    .bind(req.max_episodes_override)
    .bind(req.max_age_days_override)
    .bind(req.check_interval_minutes)
    .bind(req.sponsorblock_enabled)
    .bind(req.sponsorblock_categories)
    .bind(req.clear_youtube_channel_url.unwrap_or(false))
    .bind(req.youtube_channel_url.as_deref())
    .bind(id)
    .execute(&state.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("Feed #{} not found", id)));
    }

    let username = &admin.username;
    tracing::info!("{username:?} changed the settings of feed #{id}");
    Ok(StatusCode::NO_CONTENT)
}

struct EpisodeRow {
    id: i32,
    title: Option<String>,
    published_at: Option<chrono::DateTime<chrono::Utc>>,
    status: String,
    error_message: Option<String>,
    duration_seconds: Option<i32>,
    file_size_bytes: Option<i64>,
    final_path: Option<String>,
    sponsorblock_status: Option<String>,
    sponsorblock_segments_count: Option<i64>,
    delete_requested: bool,
    delete_attempts: i32,
    delete_error: Option<String>,
}

impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for EpisodeRow {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> sqlx::Result<Self> {
        use sqlx::Row;
        Ok(EpisodeRow {
            id: row.try_get("id")?,
            title: row.try_get("title")?,
            published_at: row.try_get("published_at")?,
            status: row.try_get("status")?,
            error_message: row.try_get("error_message")?,
            duration_seconds: row.try_get("duration_seconds")?,
            file_size_bytes: row.try_get("file_size_bytes")?,
            final_path: row.try_get("final_path")?,
            sponsorblock_status: row.try_get("sponsorblock_status")?,
            sponsorblock_segments_count: row.try_get("sponsorblock_segments_count")?,
            delete_requested: row.try_get("delete_requested")?,
            delete_attempts: row.try_get("delete_attempts")?,
            delete_error: row.try_get("delete_error")?,
        })
    }
}

/// GET /api/podcast-feeds/:id/episodes — list episodes for a feed with pagination
pub async fn list_feed_episodes(
    State(state): State<AppState>,
    _user: CurrentUser,
    axum::extract::Path(feed_id): axum::extract::Path<i32>,
    QueryParams(params): QueryParams<EpisodeListParams>,
) -> Result<Json<EpisodeListResponse>, AppError> {
    let offset = (params.page - 1) * params.per_page;

    let total: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM podcast_episodes WHERE feed_id = $1")
            .bind(feed_id)
            .fetch_one(&state.pool)
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let rows = sqlx::query_as::<_, EpisodeRow>(
        r#"SELECT id, title, published_at, status, error_message, duration_seconds,
                  file_size_bytes, final_path, sponsorblock_status,
                  CASE WHEN sponsorblock_segments IS NOT NULL
                       THEN jsonb_array_length(sponsorblock_segments)
                       ELSE NULL END as sponsorblock_segments_count,
                  (delete_requested_at IS NOT NULL) AS delete_requested,
                  delete_attempts, delete_error
           FROM podcast_episodes
           WHERE feed_id = $1
           ORDER BY published_at DESC NULLS LAST
           LIMIT $2 OFFSET $3"#,
    )
    .bind(feed_id)
    .bind(params.per_page)
    .bind(offset)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;

    let episodes = rows
        .into_iter()
        .map(|r| {
            let (delete_error, delete_stalled) =
                delete_request_state(r.delete_requested, r.delete_attempts, r.delete_error);
            EpisodeItem {
                id: r.id,
                title: r.title,
                published_at: r.published_at,
                status: r.status,
                error_message: r.error_message,
                duration_seconds: r.duration_seconds,
                file_size_bytes: r.file_size_bytes,
                final_path: r.final_path,
                sponsorblock_status: r.sponsorblock_status,
                sponsorblock_segments_count: r.sponsorblock_segments_count,
                delete_requested: r.delete_requested,
                delete_error,
                delete_stalled,
            }
        })
        .collect();

    Ok(Json(EpisodeListResponse {
        feed_id,
        total,
        page: params.page,
        per_page: params.per_page,
        episodes,
    }))
}

/// DELETE /api/podcast-episodes/:id — request deletion of a downloaded episode.
///
/// Only records the request. The web process has no Full Disk Access and an NFS
/// `unlink` from it hangs forever, so the file removal, purge bookkeeping, row
/// delete and Navidrome scan are done by interlude-worker on its next cycle (#128).
/// Also the Retry for a stalled request: it resets the attempts and error, so
/// the worker tries again (#130).
pub async fn delete_podcast_episode(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    match sqlx::query(
        "UPDATE podcast_episodes \
         SET delete_requested_at = COALESCE(delete_requested_at, now()), \
             delete_attempts = 0, delete_error = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .execute(&state.pool)
    .await
    {
        Ok(r) if r.rows_affected() == 0 => {
            AppError::NotFound("episode not found".to_string()).into_response()
        }
        Ok(_) => {
            let username = &admin.username;
            tracing::info!("{username:?} asked to delete episode #{id}");
            StatusCode::ACCEPTED.into_response()
        }
        Err(e) => AppError::Internal(anyhow::anyhow!(e)).into_response(),
    }
}

/// POST /api/podcast-episodes/:id/cancel-delete — withdraw a pending delete
/// request, e.g. one that keeps failing (#130). Postgres only. The tombstone the
/// worker may already have written stays: it only stops re-ingesting a removed
/// episode, and this row is kept.
pub async fn cancel_podcast_episode_delete(
    State(state): State<AppState>,
    AdminUser(admin): AdminUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    match sqlx::query(
        "UPDATE podcast_episodes \
         SET delete_requested_at = NULL, delete_attempts = 0, delete_error = NULL \
         WHERE id = $1",
    )
    .bind(id)
    .execute(&state.pool)
    .await
    {
        Ok(r) if r.rows_affected() == 0 => {
            AppError::NotFound("episode not found".to_string()).into_response()
        }
        Ok(_) => {
            let username = &admin.username;
            tracing::info!("{username:?} cancelled the delete of episode #{id}");
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => AppError::Internal(anyhow::anyhow!(e)).into_response(),
    }
}

// ============================================================================
// SSE: live podcast feed + episode status updates
// ============================================================================

#[derive(serde::Serialize, sqlx::FromRow)]
struct FeedBadgeCount {
    feed_id: i32,
    pending: i64,
    downloading: i64,
    staged: i64,
    processed: i64,
    completed: i64,
    failed: i64,
}

#[derive(serde::Serialize, sqlx::FromRow)]
struct ActiveEpisode {
    id: i32,
    feed_id: i32,
    title: Option<String>,
    status: String,
    download_progress_bytes: Option<i64>,
    file_size_bytes: Option<i64>,
}

#[derive(serde::Serialize)]
struct SsePayload {
    feed_counts: Vec<FeedBadgeCount>,
    active_episodes: Vec<ActiveEpisode>,
}

/// GET /api/podcast-feeds/events — SSE stream with feed badge counts + active episodes
pub async fn podcast_feeds_events(
    State(state): State<AppState>,
    _user: CurrentUser,
) -> Sse<impl Stream<Item = Result<Event, std::convert::Infallible>>> {
    let pool = state.pool.clone();

    let stream = IntervalStream::new(tokio::time::interval(StdDuration::from_secs(3)))
        .map(move |_| {
            let pool = pool.clone();
            async move {
                let feed_counts: Vec<FeedBadgeCount> = sqlx::query_as(
                    r#"
                    SELECT feed_id,
                        COUNT(*) FILTER (WHERE status = 'pending')     AS pending,
                        COUNT(*) FILTER (WHERE status = 'downloading') AS downloading,
                        COUNT(*) FILTER (WHERE status = 'staged')      AS staged,
                        COUNT(*) FILTER (WHERE status = 'processed')   AS processed,
                        COUNT(*) FILTER (WHERE status = 'completed')   AS completed,
                        COUNT(*) FILTER (WHERE status = 'failed')      AS failed
                    FROM podcast_episodes
                    GROUP BY feed_id
                    "#,
                )
                .fetch_all(&pool)
                .await
                .unwrap_or_default();

                let active_episodes: Vec<ActiveEpisode> = sqlx::query_as(
                    r#"
                    SELECT id, feed_id, title, status,
                           download_progress_bytes, file_size_bytes
                    FROM podcast_episodes
                    WHERE status IN ('downloading', 'staged', 'processed')
                    ORDER BY id
                    "#,
                )
                .fetch_all(&pool)
                .await
                .unwrap_or_default();

                let payload = SsePayload {
                    feed_counts,
                    active_episodes,
                };
                let json = serde_json::to_string(&payload).unwrap_or_default();
                Ok::<Event, std::convert::Infallible>(Event::default().data(json))
            }
        })
        .then(|fut| fut);

    Sse::new(stream).keep_alive(KeepAlive::default())
}

// ---------------------------------------------------------------------------
// Podcast Mixes API  (/api/podcast-mixes/*)
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct MixResponse {
    pub id: i32,
    pub name: String,
    pub music_playlist_id: String,
    pub podcast_playlist_name: String,
    pub blend_ratio_music: i32,
    pub blend_ratio_podcast: i32,
    pub blend_lead_in: i32,
    pub is_default: bool,
    pub discovery_blend_ratio_music: i32,
    pub discovery_blend_ratio_podcast: i32,
    pub shuffle_music: bool,
}

impl From<podcast_config::PodcastMix> for MixResponse {
    fn from(m: podcast_config::PodcastMix) -> Self {
        MixResponse {
            id: m.id,
            name: m.name,
            music_playlist_id: m.music_playlist_id,
            podcast_playlist_name: m.podcast_playlist_name,
            blend_ratio_music: m.blend_ratio_music,
            blend_ratio_podcast: m.blend_ratio_podcast,
            blend_lead_in: m.blend_lead_in,
            is_default: m.is_default,
            discovery_blend_ratio_music: m.discovery_blend_ratio_music,
            discovery_blend_ratio_podcast: m.discovery_blend_ratio_podcast,
            shuffle_music: m.shuffle_music,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateMixRequest {
    pub name: String,
    pub music_playlist_id: Option<String>,
    pub podcast_playlist_name: Option<String>,
    pub blend_ratio_music: Option<i32>,
    pub blend_ratio_podcast: Option<i32>,
    pub blend_lead_in: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateMixRequest {
    pub name: Option<String>,
    pub music_playlist_id: Option<String>,
    pub podcast_playlist_name: Option<String>,
    pub blend_ratio_music: Option<i32>,
    pub blend_ratio_podcast: Option<i32>,
    pub blend_lead_in: Option<i32>,
    pub discovery_blend_ratio_music: Option<i32>,
    pub discovery_blend_ratio_podcast: Option<i32>,
    pub shuffle_music: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct AddMixSubscriptionRequest {
    pub subscription_id: i32,
}

#[derive(Debug, Deserialize)]
pub struct UpdateMixSubscriptionRequest {
    pub enabled: Option<bool>,
    pub sort_order: Option<i32>,
    pub section: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReorderMixSubscriptionsRequest {
    pub order: Vec<i32>,
}

/// GET /api/podcast-mixes
pub async fn list_mixes(State(state): State<AppState>, user: CurrentUser) -> impl IntoResponse {
    match podcast_config::list_mixes(&state.pool, user.user_id).await {
        Ok(mixes) => {
            let resp: Vec<MixResponse> = mixes.into_iter().map(MixResponse::from).collect();
            (StatusCode::OK, Json(resp)).into_response()
        }
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// POST /api/podcast-mixes
pub async fn create_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    JsonBody(req): JsonBody<CreateMixRequest>,
) -> impl IntoResponse {
    let mut errs: Vec<String> = Vec::new();
    if let Some(v) = req.blend_ratio_music {
        if !(1..=100).contains(&v) {
            errs.push("blend_ratio_music: must be 1–100".to_string());
        }
    }
    if let Some(v) = req.blend_ratio_podcast {
        if !(1..=100).contains(&v) {
            errs.push("blend_ratio_podcast: must be 1–100".to_string());
        }
    }
    if let Some(v) = req.blend_lead_in {
        if !(0..=100).contains(&v) {
            errs.push("blend_lead_in: must be 0–100".to_string());
        }
    }
    if !errs.is_empty() {
        return AppError::Validation(errs).into_response();
    }

    match podcast_config::create_mix(
        &state.pool,
        user.user_id,
        &req.name,
        req.music_playlist_id.as_deref().unwrap_or(""),
        req.podcast_playlist_name
            .as_deref()
            .unwrap_or("Podcasts - Daily Drive"),
        req.blend_ratio_music.unwrap_or(1),
        req.blend_ratio_podcast.unwrap_or(3),
        req.blend_lead_in.unwrap_or(4),
    )
    .await
    {
        Ok(mix) => (StatusCode::CREATED, Json(MixResponse::from(mix))).into_response(),
        Err(e) if e.downcast_ref::<podcast_config::MixNameTaken>().is_some() => {
            AppError::Validation(vec![e.to_string()]).into_response()
        }
        Err(e) if e.to_string().contains("must be") => {
            AppError::Validation(vec![e.to_string()]).into_response()
        }
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// GET /api/podcast-mixes/:id
pub async fn get_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    match podcast_config::get_mix_by_id(&state.pool, user.user_id, id).await {
        Ok(Some(mix)) => (StatusCode::OK, Json(MixResponse::from(mix))).into_response(),
        Ok(None) => AppError::NotFound("mix not found".to_string()).into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// PUT /api/podcast-mixes/:id
pub async fn update_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
    JsonBody(req): JsonBody<UpdateMixRequest>,
) -> impl IntoResponse {
    let mut errs: Vec<String> = Vec::new();
    if let Some(v) = req.blend_ratio_music {
        if !(1..=100).contains(&v) {
            errs.push("blend_ratio_music: must be 1–100".to_string());
        }
    }
    if let Some(v) = req.blend_ratio_podcast {
        if !(1..=100).contains(&v) {
            errs.push("blend_ratio_podcast: must be 1–100".to_string());
        }
    }
    if let Some(v) = req.blend_lead_in {
        if !(0..=100).contains(&v) {
            errs.push("blend_lead_in: must be 0–100".to_string());
        }
    }
    if let Some(v) = req.discovery_blend_ratio_music {
        if !(1..=100).contains(&v) {
            errs.push("discovery_blend_ratio_music: must be 1–100".to_string());
        }
    }
    if let Some(v) = req.discovery_blend_ratio_podcast {
        if !(1..=100).contains(&v) {
            errs.push("discovery_blend_ratio_podcast: must be 1–100".to_string());
        }
    }
    if req.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        errs.push("name: must not be empty".to_string());
    }
    if !errs.is_empty() {
        return AppError::Validation(errs).into_response();
    }

    match podcast_config::update_mix(
        &state.pool,
        user.user_id,
        id,
        req.name.as_deref().map(str::trim),
        req.music_playlist_id.as_deref(),
        req.podcast_playlist_name.as_deref(),
        req.blend_ratio_music,
        req.blend_ratio_podcast,
        req.blend_lead_in,
        req.discovery_blend_ratio_music,
        req.discovery_blend_ratio_podcast,
        req.shuffle_music,
    )
    .await
    {
        Ok(mix) => (StatusCode::OK, Json(MixResponse::from(mix))).into_response(),
        Err(e) if e.downcast_ref::<podcast_config::MixNameTaken>().is_some() => {
            AppError::Validation(vec![e.to_string()]).into_response()
        }
        Err(e) if e.to_string().contains("not found") => {
            AppError::NotFound(e.to_string()).into_response()
        }
        Err(e) if e.to_string().contains("must be") => {
            AppError::Validation(vec![e.to_string()]).into_response()
        }
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// DELETE /api/podcast-mixes/:id
pub async fn delete_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    match podcast_config::delete_mix(&state.pool, user.user_id, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) if e.to_string().contains("cannot delete") => {
            AppError::Validation(vec![e.to_string()]).into_response()
        }
        Err(e) if e.to_string().contains("not found") => {
            AppError::NotFound(e.to_string()).into_response()
        }
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// PUT /api/podcast-mixes/:id/default
pub async fn set_default_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    match podcast_config::set_default_mix(&state.pool, user.user_id, id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) if e.to_string().contains("not found") => {
            AppError::NotFound(e.to_string()).into_response()
        }
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// GET /api/podcast-mixes/:id/subscriptions
pub async fn list_mix_subscriptions(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    if let Err(e) = require_mix(&state.pool, user.user_id, id).await {
        return e.into_response();
    }
    match podcast_config::list_mix_subscriptions(&state.pool, user.user_id, id).await {
        Ok(subs) => (StatusCode::OK, Json(subs)).into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// POST /api/podcast-mixes/:id/subscriptions
pub async fn add_mix_subscription(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
    JsonBody(req): JsonBody<AddMixSubscriptionRequest>,
) -> impl IntoResponse {
    if let Err(e) = require_mix(&state.pool, user.user_id, id).await {
        return e.into_response();
    }
    match podcast_config::add_subscription_to_mix(
        &state.pool,
        user.user_id,
        id,
        req.subscription_id,
        "headline",
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e)
            if e.downcast_ref::<podcast_config::MixOrPodcastNotFound>()
                .is_some() =>
        {
            AppError::NotFound(e.to_string()).into_response()
        }
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// DELETE /api/podcast-mixes/:id/subscriptions/:sub_id
pub async fn remove_mix_subscription(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path((id, sub_id)): axum::extract::Path<(i32, i32)>,
) -> impl IntoResponse {
    if let Err(e) = require_mix(&state.pool, user.user_id, id).await {
        return e.into_response();
    }
    match podcast_config::remove_subscription_from_mix(&state.pool, user.user_id, id, sub_id).await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// PUT /api/podcast-mixes/:id/subscriptions/:sub_id
pub async fn update_mix_subscription(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path((id, sub_id)): axum::extract::Path<(i32, i32)>,
    JsonBody(req): JsonBody<UpdateMixSubscriptionRequest>,
) -> impl IntoResponse {
    if let Err(e) = require_mix(&state.pool, user.user_id, id).await {
        return e.into_response();
    }
    match podcast_config::update_mix_subscription(
        &state.pool,
        user.user_id,
        id,
        sub_id,
        req.enabled,
        req.sort_order,
        req.section,
    )
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// POST /api/podcast-mixes/:id/subscriptions/reorder
pub async fn reorder_mix_subscriptions(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
    JsonBody(req): JsonBody<ReorderMixSubscriptionsRequest>,
) -> impl IntoResponse {
    if let Err(e) = require_mix(&state.pool, user.user_id, id).await {
        return e.into_response();
    }
    match podcast_config::reorder_mix_subscriptions(&state.pool, user.user_id, id, &req.order).await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => AppError::Internal(e).into_response(),
    }
}

/// POST /api/podcast-mixes/:id/run
pub async fn run_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    let mix = match require_mix(&state.pool, user.user_id, id).await {
        Ok(m) => m,
        Err(e) => return e.into_response(),
    };
    let nd = &user.navidrome;
    match podcast::update_podcast_playlist_for_mix(nd, &state.pool, &mix, false).await {
        Ok(result) => (
            StatusCode::OK,
            Json(PodcastMixerRunResponse {
                playlist_id: result.playlist_id,
                playlist_name: result.playlist_name,
                total_tracks: result.total_tracks,
                podcast_tracks: result.podcast_tracks,
                music_tracks: result.music_tracks,
                warnings: result.warnings,
            }),
        )
            .into_response(),
        Err(e) => mixer_error(&user, e).into_response(),
    }
}

/// GET /api/podcast-mixes/:id/tracks — returns tracks currently in this mix's Navidrome playlist
pub async fn get_mix_tracks(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    let mix = match require_mix(&state.pool, user.user_id, id).await {
        Ok(m) => m,
        Err(e) => return e.into_response(),
    };
    let nd = &user.navidrome;
    let playlists = match nd.get_playlists().await {
        Ok(p) => p,
        Err(e) => return navidrome_error(&user, e).into_response(),
    };
    let target =
        crate::podcast::find_own_playlist(&playlists, &mix.podcast_playlist_name, nd.username());
    let playlist_entry = match target {
        Some(p) => match nd.get_playlist(&p.id).await {
            Ok(full) => full,
            Err(e) => return navidrome_error(&user, e).into_response(),
        },
        None => {
            return (
                StatusCode::OK,
                Json(PodcastMixerTracksResponse {
                    playlist_id: String::new(),
                    playlist_name: mix.podcast_playlist_name,
                    tracks: Vec::new(),
                }),
            )
                .into_response();
        }
    };
    let subs = match podcast_config::list_mix_subscriptions(&state.pool, user.user_id, mix.id).await
    {
        Ok(v) => v,
        Err(e) => return AppError::Internal(e).into_response(),
    };
    // `list_mix_subscriptions` returns only enabled picks; the filter keeps that
    // explicit for the Hide marker (#34).
    let album_ids = subs
        .into_iter()
        .filter(|s| s.enabled)
        .map(|s| s.album_id)
        .collect();
    let tracks = mixer_tracks(playlist_entry.entry.unwrap_or_default(), &album_ids);
    (
        StatusCode::OK,
        Json(PodcastMixerTracksResponse {
            playlist_id: playlist_entry.id,
            playlist_name: playlist_entry.name,
            tracks,
        }),
    )
        .into_response()
}

/// GET /api/podcast-mixes/:id/preview
pub async fn preview_mix(
    State(state): State<AppState>,
    user: CurrentUser,
    axum::extract::Path(id): axum::extract::Path<i32>,
) -> impl IntoResponse {
    let mix = match require_mix(&state.pool, user.user_id, id).await {
        Ok(m) => m,
        Err(e) => return e.into_response(),
    };
    let nd = &user.navidrome;
    match podcast::update_podcast_playlist_for_mix(nd, &state.pool, &mix, true).await {
        Ok(result) => (
            StatusCode::OK,
            Json(PodcastMixerPreviewResponse {
                podcast_playlist_name: result.playlist_name,
                podcast_episodes: result.podcast_tracks,
                music_tracks: result.music_tracks,
                total_blended: result.total_tracks,
                blend_ratio_music: mix.blend_ratio_music as u32,
                blend_ratio_podcast: mix.blend_ratio_podcast as u32,
                lead_in: mix.blend_lead_in as u32,
                tracks: vec![],
                warnings: result.warnings,
            }),
        )
            .into_response(),
        Err(e) => mixer_error(&user, e).into_response(),
    }
}

// ─── Podcast Search ──────────────────────────────────────────────────────────

static ITUNES_HTTP_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();

fn itunes_http_client() -> &'static reqwest::Client {
    ITUNES_HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("Failed to build iTunes HTTP client")
    })
}

#[derive(Debug, Deserialize)]
pub struct PodcastSearchParams {
    pub q: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PodcastSearchResult {
    pub title: String,
    pub publisher: String,
    pub artwork_url: String,
    pub rss_url: String,
}

#[derive(Debug, Deserialize)]
struct ItunesSearchResponse {
    results: Vec<ItunesResult>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItunesResult {
    collection_name: Option<String>,
    artist_name: Option<String>,
    artwork_url100: Option<String>,
    artwork_url600: Option<String>,
    feed_url: Option<String>,
}

/// GET /api/podcast-search?q=<query>
/// Proxies the iTunes Search API to find podcasts by name.
pub async fn search_podcasts(
    _user: CurrentUser,
    QueryParams(params): QueryParams<PodcastSearchParams>,
) -> impl IntoResponse {
    let q = match params.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(q) => q.to_owned(),
        None => return AppError::Validation(vec!["query required".to_string()]).into_response(),
    };

    let resp = match itunes_http_client()
        .get("https://itunes.apple.com/search")
        .query(&[
            ("media", "podcast"),
            ("entity", "podcast"),
            ("limit", "20"),
            ("term", q.as_str()),
        ])
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("iTunes search request failed: {e}");
            return AppError::ServiceUnavailable("Podcast search unavailable".to_string())
                .into_response();
        }
    };

    if !resp.status().is_success() {
        tracing::warn!(
            "iTunes search returned non-success status: {}",
            resp.status()
        );
        return AppError::ServiceUnavailable("Podcast search unavailable".to_string())
            .into_response();
    }

    let itunes: ItunesSearchResponse = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Failed to parse iTunes search response: {e}");
            return AppError::ServiceUnavailable("Podcast search unavailable".to_string())
                .into_response();
        }
    };

    let results: Vec<PodcastSearchResult> = itunes
        .results
        .into_iter()
        .filter_map(|r| {
            Some(PodcastSearchResult {
                title: r.collection_name?,
                publisher: r.artist_name.unwrap_or_default(),
                artwork_url: r.artwork_url600.or(r.artwork_url100).unwrap_or_default(),
                rss_url: r.feed_url?,
            })
        })
        .collect();

    (StatusCode::OK, Json(results)).into_response()
}

// ─── Podcast Trending ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct AppleChartsResponse {
    feed: AppleChartsFeed,
}

#[derive(Debug, Deserialize)]
struct AppleChartsFeed {
    results: Vec<AppleChartsEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppleChartsEntry {
    id: String,
    name: String,
    artist_name: String,
    artwork_url100: Option<String>,
}

async fn resolve_chart_entry(entry: AppleChartsEntry) -> Option<PodcastSearchResult> {
    let resp = itunes_http_client()
        .get("https://itunes.apple.com/lookup")
        .query(&[("id", entry.id.as_str()), ("entity", "podcast")])
        .send()
        .await
        .ok()?;

    if !resp.status().is_success() {
        return None;
    }

    let lookup: ItunesSearchResponse = resp.json().await.ok()?;
    let itunes = lookup.results.into_iter().next()?;

    Some(PodcastSearchResult {
        title: itunes.collection_name.unwrap_or(entry.name),
        // Prefer iTunes artist_name (authoritative), fall back to Apple Charts name
        publisher: itunes.artist_name.unwrap_or(entry.artist_name),
        artwork_url: itunes
            .artwork_url600
            .or(itunes.artwork_url100)
            .or(entry.artwork_url100)
            .unwrap_or_default(),
        rss_url: itunes.feed_url?,
    })
}

/// GET /api/podcast-trending
/// Returns top 20 podcasts from Apple Podcasts Charts with resolved RSS feed URLs.
pub async fn trending_podcasts(_user: CurrentUser) -> impl IntoResponse {
    // Step 1: fetch top 20 from Apple Podcasts Charts
    let charts_resp = match itunes_http_client()
        .get("https://rss.marketingtools.apple.com/api/v2/us/podcasts/top/20/podcasts.json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("Apple Charts request failed: {e}");
            return AppError::ServiceUnavailable("Trending unavailable".to_string())
                .into_response();
        }
    };

    if !charts_resp.status().is_success() {
        tracing::warn!(
            "Apple Charts returned non-success status: {}",
            charts_resp.status()
        );
        return AppError::ServiceUnavailable("Trending unavailable".to_string()).into_response();
    }

    let charts: AppleChartsResponse = match charts_resp.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Failed to parse Apple Charts response: {e}");
            return AppError::ServiceUnavailable("Trending unavailable".to_string())
                .into_response();
        }
    };

    // Step 2: resolve each chart entry to a PodcastSearchResult concurrently.
    let lookup_futures = charts.feed.results.into_iter().map(resolve_chart_entry);

    let results: Vec<PodcastSearchResult> = futures_util::future::join_all(lookup_futures)
        .await
        .into_iter()
        .flatten()
        .collect();

    (StatusCode::OK, Json(results)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_songs_of_a_podcast_album_are_marked_podcast() {
        let song = |id: &str, album: Option<&str>| -> crate::common::navidrome::Song {
            serde_json::from_value(serde_json::json!({
                "id": id, "title": "t", "albumId": album
            }))
            .unwrap()
        };
        let songs = vec![
            song("m1", Some("album-music")),
            song("p1", Some("album-pod")),
            song("n1", None),
        ];
        let pods = ["album-pod".to_string()].into_iter().collect();
        assert_eq!(mark_podcasts(&songs, &pods), vec![false, true, false]);
    }

    /// Every handler acts as the person asking (`user.navidrome`); the env account's
    /// client belongs to the worker, the CLI and start-up (#20).
    #[test]
    fn web_handlers_never_build_the_env_client() {
        let prod = include_str!("handlers.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let hits: Vec<usize> = prod
            .lines()
            .enumerate()
            .filter(|(_, l)| {
                !l.trim_start().starts_with("//") && l.contains("NavidromeClient::new(")
            })
            .map(|(i, _)| i + 1)
            .collect();
        assert!(
            hits.is_empty(),
            "handlers.rs builds the env client at lines {hits:?}; use `&user.navidrome`"
        );
    }

    #[test]
    fn web_handlers_find_mix_playlists_by_owner() {
        let prod = include_str!("handlers.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let hits: Vec<usize> = prod
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim_start().starts_with("//") && l.contains("p.name =="))
            .map(|(i, _)| i + 1)
            .collect();
        assert!(
            hits.is_empty(),
            "handlers.rs looks a playlist up by name alone at lines {hits:?}; use `podcast::find_own_playlist`"
        );
    }

    // ── #130: a failing delete is visible ─────────────────────────────

    #[test]
    fn no_delete_request_shows_nothing() {
        // A stale error from a cancelled request must not leak into the row.
        assert_eq!(delete_request_state(false, 0, None), (None, false));
        assert_eq!(
            delete_request_state(false, 3, Some("old".into())),
            (None, false)
        );
    }

    #[test]
    fn a_pending_delete_that_has_not_failed_is_just_deleting() {
        assert_eq!(delete_request_state(true, 0, None), (None, false));
    }

    #[test]
    fn a_failed_delete_still_retrying_shows_its_error() {
        let (error, stalled) =
            delete_request_state(true, 2, Some("final file still present".into()));
        assert_eq!(error.as_deref(), Some("final file still present"));
        assert!(!stalled);
    }

    #[test]
    fn a_delete_that_used_up_its_automatic_attempts_is_stalled() {
        // The worker retries 5 times, then waits for Retry or Cancel.
        assert!(!delete_request_state(true, 4, Some("e".into())).1);
        assert!(delete_request_state(true, 5, Some("e".into())).1);
    }

    fn subsonic_error(code: i32) -> anyhow::Error {
        anyhow::Error::new(crate::common::navidrome::SubsonicApiError {
            call: "getSong",
            code,
            message: "m".into(),
        })
        .context("getSong failed")
    }

    #[test]
    fn classify_hide_sorts_found_gone_and_unreachable() {
        let song: crate::common::navidrome::Song =
            serde_json::from_str(r#"{"id":"s1","title":"Episode One"}"#).unwrap();
        assert_eq!(
            classify_hide(Ok(song)).unwrap(),
            HideLookup::Found("Episode One".into())
        );
        assert_eq!(
            classify_hide(Err(subsonic_error(70))).unwrap(),
            HideLookup::Gone
        );
        assert_eq!(
            classify_hide(Err(anyhow::anyhow!("connection reset"))).unwrap(),
            HideLookup::Unreachable
        );
        assert_eq!(
            classify_hide(Err(subsonic_error(50))).unwrap(),
            HideLookup::Unreachable
        );
        for code in [40, 41] {
            assert!(classify_hide(Err(subsonic_error(code))).is_err(), "{code}");
        }
    }

    fn add_request(json: &str) -> AddPodcastFeedRequest {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn a_plain_add_has_no_overrides() {
        assert!(!add_request(r#"{"rss_url":"https://x/f"}"#).has_overrides(30));
        // What the add form sends with every field left at its default.
        assert!(!add_request(
            r#"{"rss_url":"https://x/f","playback_speed":null,"silence_removal_enabled":false,
                "transcription_enabled":false,"max_episodes_override":null,
                "max_age_days_override":null,"check_interval_minutes":30,
                "sponsorblock_enabled":false,"sponsorblock_categories":["sponsor"],
                "youtube_channel_url":null}"#
        )
        .has_overrides(30));
        assert!(!AddPodcastFeedRequest::plain("https://x/f".into()).has_overrides(30));
    }

    /// M2: the install's own interval is the plain value, whatever it is.
    #[test]
    fn the_install_interval_is_not_an_override() {
        let req = add_request(r#"{"rss_url":"https://x/f","check_interval_minutes":60}"#);
        assert!(!req.has_overrides(60));
        assert!(req.has_overrides(30));
        // No interval at all is plain for any install.
        assert!(!add_request(r#"{"rss_url":"https://x/f"}"#).has_overrides(60));
    }

    #[test]
    fn each_setting_is_an_override() {
        for field in [
            r#""playback_speed":1.5"#,
            r#""silence_removal_enabled":true"#,
            r#""transcription_enabled":true"#,
            r#""max_episodes_override":5"#,
            r#""max_age_days_override":5"#,
            r#""check_interval_minutes":5"#,
            r#""sponsorblock_enabled":true"#,
            r#""sponsorblock_categories":["intro"]"#,
            r#""youtube_channel_url":"https://y/c""#,
        ] {
            let req = add_request(&format!(r#"{{"rss_url":"https://x/f",{field}}}"#));
            assert!(req.has_overrides(30), "{field}");
        }
    }

    /// A person whose Navidrome client points at a closed port; never called.
    fn test_user(via_api_key: bool) -> CurrentUser {
        let tmp = std::env::temp_dir();
        let config = crate::common::test_db::test_config(&tmp);
        CurrentUser {
            user_id: 1,
            username: "someone".to_string(),
            is_admin: false,
            can_see_podcasts: true,
            navidrome: crate::common::navidrome::NavidromeClient::new(&config).unwrap(),
            via_api_key,
        }
    }

    fn refused_token() -> anyhow::Error {
        anyhow::Error::new(crate::common::navidrome::SubsonicApiError {
            call: "getPlaylists",
            code: 40,
            message: "Wrong username or password".into(),
        })
        .context("listing playlists")
    }

    #[tokio::test]
    async fn a_refused_token_asks_a_session_client_to_sign_in_again() {
        let (status, body) =
            status_and_body(navidrome_error(&test_user(false), refused_token())).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, r#"{"error":"Sign in again"}"#);
    }

    #[tokio::test]
    async fn a_refused_token_for_the_api_key_is_a_server_error_not_a_401() {
        let (status, _) = status_and_body(navidrome_error(&test_user(true), refused_token())).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        // The mixer's own mapping follows the same rule.
        let (status, _) = status_and_body(mixer_error(&test_user(true), refused_token())).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn other_navidrome_failures_stay_internal_for_both_kinds_of_client() {
        for via_api_key in [false, true] {
            let (status, _) = status_and_body(navidrome_error(
                &test_user(via_api_key),
                anyhow::anyhow!("connection refused"),
            ))
            .await;
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    async fn status_and_body(e: AppError) -> (StatusCode, String) {
        let resp = e.into_response();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn missing_music_playlist_reaches_the_ui_with_its_reason() {
        let e = anyhow::anyhow!("getPlaylist failed: playlist not found (subsonic error 70)")
            .context(podcast::MusicPlaylistNotFound {
                playlist_id: "jKeX2ZcwdBq3jlBmKd1zQ9".to_string(),
            });
        let (status, body) = status_and_body(mixer_error(&test_user(false), e)).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(body.contains("jKeX2ZcwdBq3jlBmKd1zQ9"), "{body}");
        assert!(body.contains("no longer exists in Navidrome"), "{body}");
    }

    #[tokio::test]
    async fn a_mix_with_nothing_to_blend_is_a_conflict_with_its_reason() {
        for (reason, text) in [
            (
                podcast::NothingToBlend::NoPicksNoMusic,
                "This mix has no podcasts or music yet. Add some podcasts to it first.",
            ),
            (
                podcast::NothingToBlend::NothingUnplayed,
                "Nothing unplayed to add yet, so no playlist was created.",
            ),
        ] {
            let e = anyhow::Error::new(reason);
            let (status, body) = status_and_body(mixer_error(&test_user(false), e)).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(body, format!(r#"{{"error":"{text}"}}"#));
        }
    }

    #[tokio::test]
    async fn navidrome_auth_failure_maps_to_unauthorized() {
        let e = anyhow::Error::new(crate::common::navidrome::SubsonicApiError {
            call: "getPlaylist",
            code: 40,
            message: "Wrong username or password".into(),
        })
        .context("mixer step");
        let (status, body) = status_and_body(mixer_error(&test_user(false), e)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, r#"{"error":"Sign in again"}"#);
    }

    #[tokio::test]
    async fn other_mixer_failures_stay_internal_errors() {
        let (status, body) =
            status_and_body(mixer_error(&test_user(false), anyhow::anyhow!("db down"))).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!body.contains("db down"), "internal details leaked: {body}");
    }

    #[test]
    fn podcast_feed_response_includes_check_interval_minutes() {
        let resp = PodcastFeedResponse {
            id: 1,
            rss_url: "https://example.com/feed.rss".to_string(),
            title: None,
            publisher: None,
            last_checked_at: None,
            last_error: None,
            playback_speed: None,
            silence_removal_enabled: false,
            transcription_enabled: false,
            max_episodes_override: None,
            max_age_days_override: None,
            check_interval_minutes: 10,
            sponsorblock_enabled: false,
            sponsorblock_categories: vec![],
            youtube_channel_url: None,
            episode_counts: EpisodeCounts::default(),
            removing: false,
            removal_stalled: false,
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["check_interval_minutes"], 10);
    }
}
