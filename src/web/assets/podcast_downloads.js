// podcast_downloads.js — Podcast Downloads tab

let pdFeeds = [];
let pdSearchResults = [];
let pdTrendingResults = [];
let pdTrendingLoaded = false;
let pdEditingFeedId = null;

// ── SSE / EventSource lifecycle ───────────────────────────────────────────────

let feedsEventSource = null;

function startFeedsEventSource() {
    if (feedsEventSource) return; // already open
    feedsEventSource = new EventSource('/api/podcast-feeds/events');
    feedsEventSource.onmessage = (e) => handleFeedsEvent(JSON.parse(e.data));
    feedsEventSource.onerror = () => {
        feedsEventSource.close();
        feedsEventSource = null;
        // EventSource hides the status code; /api/me through apiFetch signs
        // out on a 401 and does nothing otherwise.
        apiFetch('/api/me').catch(() => {});
    };
}

function stopFeedsEventSource() {
    if (feedsEventSource) {
        feedsEventSource.close();
        feedsEventSource = null;
    }
}

window.addEventListener('beforeunload', stopFeedsEventSource);

function handleFeedsEvent(payload) {
    // Update badge counts in the feeds table
    if (payload.feed_counts) {
        payload.feed_counts.forEach(fc => {
            const row = document.querySelector(`tr[data-feed-id="${fc.feed_id}"]`);
            if (!row) return;
            const pending = row.querySelector('.badge-pending');
            const downloading = row.querySelector('.badge-downloading');
            const failed = row.querySelector('.badge-failed');
            const completed = row.querySelector('.badge-completed');
            if (pending) pending.textContent = fc.pending;
            if (downloading) downloading.textContent = fc.downloading;
            if (failed) failed.textContent = fc.failed;
            if (completed) completed.textContent = fc.completed;
        });
    }

    // Update progress bars in any expanded episode list
    if (payload.active_episodes) {
        payload.active_episodes.forEach(ep => {
            const row = document.querySelector(`tr[data-episode-id="${ep.id}"]`);
            if (!row) return;
            // Update status badge
            const badge = row.querySelector('.episode-status');
            if (badge) badge.textContent = ep.status;
            // Update or create progress bar
            let progress = row.querySelector('.download-progress');
            if (ep.status === 'downloading') {
                if (!progress) {
                    progress = document.createElement('td');
                    progress.className = 'download-progress';
                    row.appendChild(progress);
                }
                if (ep.file_size_bytes && ep.download_progress_bytes) {
                    const pct = Math.round(ep.download_progress_bytes / ep.file_size_bytes * 100);
                    progress.innerHTML = `<progress value="${pct}" max="100"></progress> ${pct}%`;
                } else if (ep.download_progress_bytes) {
                    const mb = (ep.download_progress_bytes / 1024 / 1024).toFixed(1);
                    progress.textContent = `${mb} MB downloaded`;
                }
            } else if (progress) {
                progress.remove();
            }
        });
    }
}

// ── Tab activation ────────────────────────────────────────────────────────────

function onPodcastDownloadsTabActivated() {
    loadPodcastFeeds();
    startFeedsEventSource();
    // Wire up trending section toggle (lazy load on first open)
    const trendingSection = document.getElementById('pd-trending-section');
    if (trendingSection && !trendingSection._pdToggleWired) {
        trendingSection._pdToggleWired = true;
        trendingSection.addEventListener('toggle', () => {
            if (trendingSection.open) pdLoadTrending(false);
        });
    }
    // If already open, refresh in background
    if (trendingSection?.open) pdLoadTrending(false);
}

function onPodcastDownloadsTabDeactivated() {
    stopFeedsEventSource();
}

// ── API helpers ───────────────────────────────────────────────────────────────

async function pdApiFetch(path, options = {}) {
    const resp = await apiFetch(path, {
        headers: { 'Content-Type': 'application/json' },
        ...options,
    });
    if (!resp.ok) {
        // The server's message (errorText, app.js), never raw JSON or a proxy's HTML.
        const text = await resp.text().catch(() => '');
        let body = null;
        try { body = JSON.parse(text); } catch (_) { /* not JSON */ }
        throw new Error(errorText(body, `HTTP ${resp.status}`));
    }
    if (resp.status === 204 || resp.status === 202) return null;
    return resp.json();
}

// ── Feed list ─────────────────────────────────────────────────────────────────

async function loadPodcastFeeds() {
    const tbody = document.getElementById('pd-feeds-tbody');
    if (!tbody) return;
    tbody.innerHTML = '<tr><td colspan="7" class="pd-empty">Loading…</td></tr>';
    try {
        pdFeeds = await pdApiFetch('/api/podcast-feeds');
        pdFeeds.sort((a, b) => (a.title || a.rss_url || '').localeCompare(b.title || b.rss_url || ''));
        renderPdFeedsTable();
    } catch (e) {
        tbody.innerHTML = `<tr><td colspan="7" class="pd-error">Error loading feeds: ${pdEsc(e.message)}</td></tr>`;
    }
}

function renderPdFeedsTable() {
    const tbody = document.getElementById('pd-feeds-tbody');
    if (!tbody) return;

    if (pdFeeds.length === 0) {
        tbody.innerHTML = '<tr><td colspan="7" class="pd-empty">No feeds subscribed. Click "+ Add Feed" to get started.</td></tr>';
        return;
    }

    tbody.innerHTML = pdFeeds.map(feed => {
        const fid = Number(feed.id);
        const counts = feed.episode_counts || {};
        const speedStr = feed.playback_speed != null ? feed.playback_speed.toFixed(2) + '×' : '—';
        const retentionStr = pdRetentionStr(feed);
        const lastChecked = feed.last_checked_at
            ? new Date(feed.last_checked_at).toLocaleString([], { dateStyle: 'short', timeStyle: 'short' })
            : 'Never';
        const hasError = feed.last_error ? ' title="' + pdEsc(feed.last_error) + '" class="pd-has-error"' : '';
        const left = pdEpisodeTotal(feed);
        const checkedCell = !feed.removing
            ? pdEsc(lastChecked)
            : feed.removal_stalled
                ? '<span class="pd-removing pd-removing-stalled" title="An episode could not be deleted; open the episodes to retry it">Removal stalled</span>'
                : `<span class="pd-removing">Removing (${Number(left)} left)</span>`;
        // Clicks reach these through one listener on the table (pdFeedRowAction):
        // the CSP allows no inline handlers (#34).
        const actions = feed.removing
            ? `<button class="btn-icon" data-pd-action="toggle-episodes" data-feed-id="${fid}" title="Show episodes">▼</button>`
            : `<button class="btn-icon" data-pd-action="toggle-episodes" data-feed-id="${fid}" title="Show episodes">▼</button>
            <button class="btn-icon admin-only" data-pd-action="edit" data-feed-id="${fid}" title="Edit settings">✎</button>
            <button class="btn-icon btn-danger admin-only" data-pd-action="remove" data-feed-id="${fid}" title="Remove">✕</button>`;

        return `
        <tr class="pd-feed-row" data-feed-id="${fid}">
          <td${hasError}>${pdEsc(feed.title || feed.rss_url)}</td>
          <td>${pdEsc(feed.publisher || '—')}</td>
          <td>
            <span class="badge badge-pending" title="Pending">${Number(counts.pending) || 0}</span>
            <span class="badge badge-downloading" title="Downloading">${Number(counts.downloading) || 0}</span>
            <span class="badge badge-completed" title="Completed">${Number(counts.completed) || 0}</span>
            <span class="badge badge-failed" title="Failed">${Number(counts.failed) || 0}</span>
          </td>
          <td>${pdEsc(speedStr)}</td>
          <td>${pdEsc(retentionStr)}</td>
          <td>${checkedCell}</td>
          <td class="pd-feed-actions">
            ${actions}
          </td>
        </tr>
        <tr id="pd-ep-row-${fid}" style="display:none">
          <td colspan="7"><div id="pd-ep-container-${fid}" class="pd-episodes-container"></div></td>
        </tr>`;
    }).join('');
}

function pdRetentionStr(feed) {
    const eps = feed.max_episodes_override != null ? `${feed.max_episodes_override}ep` : '←global';
    const age = feed.max_age_days_override != null ? `${feed.max_age_days_override}d` : '←global';
    return `${eps} / ${age}`;
}

// ── Episode toggle ────────────────────────────────────────────────────────────

async function pdToggleEpisodes(feedId) {
    const row = document.getElementById(`pd-ep-row-${feedId}`);
    const container = document.getElementById(`pd-ep-container-${feedId}`);
    if (!row || !container) return;

    if (row.style.display !== 'none') {
        row.style.display = 'none';
        return;
    }

    row.style.display = '';
    container.innerHTML = '<p class="pd-empty">Loading episodes…</p>';

    try {
        const data = await pdApiFetch(`/api/podcast-feeds/${feedId}/episodes?page=1&per_page=20`);
        const feed = pdFeeds.find(f => f.id === feedId);
        pdRenderEpisodes(container, data, feed?.sponsorblock_enabled || false);
    } catch (e) {
        container.innerHTML = `<p class="pd-error">Error: ${pdEsc(e.message)}</p>`;
    }
}

// Status cell for an episode with a pending delete, or '' if there is none.
// "deleting…" while the worker is on it, the error on hover once an attempt has
// failed, and "delete failed" with Retry and Cancel once it stops retrying (#130).
function pdDeleteStateCell(ep) {
    if (!ep.delete_requested) return '';
    const err = ep.delete_error ? pdEsc(ep.delete_error) : '';
    if (ep.delete_stalled) {
        return `<span class="badge badge-failed episode-status" title="${err}">delete failed</span>
            <button class="btn-secondary btn-sm pd-delete-retry admin-only" data-episode-id="${Number(ep.id)}" title="Try the delete again">Retry</button>
            <button class="btn-ghost btn-sm pd-delete-cancel admin-only" data-episode-id="${Number(ep.id)}" title="Keep this episode">Cancel</button>`;
    }
    if (err) {
        return `<span class="badge badge-deleting episode-status" title="Last attempt failed: ${err}">deleting… (retrying)</span>`;
    }
    return '<span class="badge badge-deleting episode-status">deleting…</span>';
}

function pdRenderEpisodes(container, data, feedSponsorblockEnabled = false) {
    if (!data.episodes || data.episodes.length === 0) {
        container.innerHTML = '<p class="pd-empty">No episodes yet.</p>';
        return;
    }

    const rows = data.episodes.map(ep => {
        const date = ep.published_at ? new Date(ep.published_at).toLocaleDateString() : '—';
        const duration = ep.duration_seconds ? pdFmtDuration(ep.duration_seconds) : '—';
        const error = ep.error_message ? `<span class="pd-error-cell" title="${pdEsc(ep.error_message)}">⚠ ${pdEsc(ep.error_message.slice(0, 60))}${ep.error_message.length > 60 ? '…' : ''}</span>` : '';
        const canDelete = !ep.delete_requested && ['completed', 'failed', 'staged', 'processed'].includes(ep.status);
        const deleteBtn = canDelete
            ? `<button class="btn-icon btn-danger pd-delete-ep admin-only" data-episode-id="${Number(ep.id)}" title="Delete episode">🗑</button>`
            : '';
        const sbBadge = sponsorblockBadge(ep, feedSponsorblockEnabled);
        const deleteState = pdDeleteStateCell(ep);
        return `
          <tr data-episode-id="${Number(ep.id)}">
            <td>${pdEsc(date)}</td>
            <td>${pdEsc(ep.title || '—')}</td>
            <td>${deleteState || `<span class="badge badge-${pdEsc(ep.status)} episode-status">${pdEsc(ep.status)}</span>`}${sbBadge}</td>
            <td>${pdEsc(duration)}</td>
            <td>${error}</td>
            <td>${deleteBtn}</td>
          </tr>`;
    }).join('');

    const pagination = data.total > data.per_page
        ? `<p class="pd-pagination">Showing ${data.episodes.length} of ${Number(data.total)} episodes</p>`
        : '';

    container.innerHTML = `
        <table class="pd-episodes-table">
          <thead><tr><th>Published</th><th>Title</th><th>Status</th><th>Duration</th><th>Error</th><th></th></tr></thead>
          <tbody>${rows}</tbody>
        </table>
        ${pagination}`;

    // Retry re-requests the delete (the DELETE endpoint resets the attempts);
    // Cancel withdraws it. Both only touch Postgres (#130).
    container.querySelectorAll('.pd-delete-retry').forEach(btn => {
        btn.addEventListener('click', async () => {
            btn.disabled = true;
            try {
                await pdApiFetch(`/api/podcast-episodes/${btn.dataset.episodeId}`, { method: 'DELETE' });
                btn.closest('td').innerHTML =
                    '<span class="badge badge-deleting episode-status">deleting…</span>';
            } catch (e) {
                btn.disabled = false;
                alert(`Error retrying delete: ${e.message}`);
            }
        });
    });
    container.querySelectorAll('.pd-delete-cancel').forEach(btn => {
        btn.addEventListener('click', async () => {
            btn.disabled = true;
            try {
                await pdApiFetch(`/api/podcast-episodes/${btn.dataset.episodeId}/cancel-delete`, { method: 'POST' });
                btn.closest('td').innerHTML = '<span class="badge episode-status">delete cancelled</span>';
            } catch (e) {
                btn.disabled = false;
                alert(`Error cancelling delete: ${e.message}`);
            }
        });
    });

    container.querySelectorAll('.pd-delete-ep').forEach(btn => {
        btn.addEventListener('click', async () => {
            const epId = btn.dataset.episodeId;
            if (!confirm('Delete this episode and remove it from your library?')) return;
            btn.disabled = true;
            try {
                await pdApiFetch(`/api/podcast-episodes/${epId}`, { method: 'DELETE' });
                // The worker removes the files on its next cycle (a few minutes).
                const row = btn.closest('tr');
                row.querySelector('.episode-status').outerHTML =
                    '<span class="badge badge-deleting episode-status">deleting…</span>';
                btn.remove();
            } catch (e) {
                btn.disabled = false;
                alert(`Error deleting episode: ${e.message}`);
            }
        });
    });
}

function pdFmtDuration(seconds) {
    const m = Math.floor(seconds / 60);
    const s = Math.floor(seconds % 60);
    return `${m}:${String(s).padStart(2, '0')}`;
}

function toggleSponsorblockCategories(mode) {
    const enabled = document.getElementById(`pd-${mode}-sponsorblock`)?.checked;
    const catDiv = document.getElementById(`pd-${mode}-sb-categories`);
    const ytDiv = document.getElementById(`pd-${mode}-sb-yturl`);
    if (catDiv) catDiv.style.display = enabled ? 'block' : 'none';
    if (ytDiv) ytDiv.style.display = enabled ? 'block' : 'none';
}

function clearYoutubeChannelUrl() {
    const el = document.getElementById('pd-edit-youtube-channel-url');
    if (el) el.value = '';
}

function sponsorblockBadge(episode, feedSponsorblockEnabled) {
    if (!feedSponsorblockEnabled) return '';
    const status = episode.sponsorblock_status;
    if (!status || status === 'pending') {
        return `<span class="sb-badge sb-pending" title="SponsorBlock: checking…">⟳</span>`;
    }
    if (status === 'found') {
        const n = Number(episode.sponsorblock_segments_count) || 0;
        return `<span class="sb-badge sb-found" title="${n} segment(s) removed">●</span>`;
    }
    if (status === 'not_found') {
        return `<span class="sb-badge sb-not-found" title="No SponsorBlock data for this episode">●</span>`;
    }
    if (status === 'no_youtube_id') {
        return `<span class="sb-badge sb-no-id" title="No YouTube ID found">●</span>`;
    }
    return '';
}

// ── Add feed modal ────────────────────────────────────────────────────────────

function openAddFeedModal() {
    ['pd-add-rss-url', 'pd-add-speed', 'pd-add-max-episodes', 'pd-add-max-age', 'pd-add-check-interval'].forEach(id => {
        const el = document.getElementById(id);
        if (el) el.value = '';
    });
    const silence = document.getElementById('pd-add-silence');
    if (silence) silence.checked = false;
    const err = document.getElementById('pd-add-error');
    if (err) err.textContent = '';
    const submit = document.getElementById('pd-add-submit');
    if (submit) submit.disabled = false;
    // Reset search tab
    pdSearchResults = [];
    const searchQuery = document.getElementById('pd-search-query');
    if (searchQuery) searchQuery.value = '';
    const searchResults = document.getElementById('pd-search-results');
    if (searchResults) searchResults.replaceChildren();
    pdSwitchTab('search');
    const modal = document.getElementById('pd-add-modal');
    if (modal) modal.style.display = 'flex';
}

function closeAddFeedModal() {
    const modal = document.getElementById('pd-add-modal');
    if (modal) modal.style.display = 'none';
}

async function submitAddFeed() {
    const rssUrl = (document.getElementById('pd-add-rss-url')?.value || '').trim();
    const errEl = document.getElementById('pd-add-error');
    if (!rssUrl) { if (errEl) errEl.textContent = 'RSS URL is required'; return; }

    // Only an admin may choose a feed's settings (the server drops anyone else's),
    // so a non-admin sends the URL alone and the feed gets the install's defaults.
    const body = document.body.classList.contains('is-admin')
        ? pdAddFeedSettings(rssUrl)
        : { rss_url: rssUrl };

    const submit = document.getElementById('pd-add-submit');
    if (submit) submit.disabled = true;
    if (errEl) errEl.textContent = '';

    try {
        const added = await pdApiFetch('/api/podcast-feeds', { method: 'POST', body: JSON.stringify(body) });
        pdShowAddNotice(added);
        closeAddFeedModal();
        await loadPodcastFeeds();
    } catch (e) {
        if (errEl) errEl.textContent = e.message;
        if (submit) submit.disabled = false;
    }
}

// Says when the server dropped an add's settings (#34), else clears the notice.
function pdShowAddNotice(added) {
    const notice = document.getElementById('pd-add-notice');
    if (!notice) return;
    if (added && added.settings_dropped) {
        notice.textContent = added.settings_dropped_reason === 'admin_check_failed'
            ? 'Added with the default settings; Navidrome could not confirm you are an admin.'
            : 'Added with the default settings; only an admin can change them.';
        notice.classList.remove('hidden');
    } else {
        notice.textContent = '';
        notice.classList.add('hidden');
    }
}

// The add form's settings section, as the request body.
function pdAddFeedSettings(rssUrl) {
    const speedVal = parseFloat(document.getElementById('pd-add-speed')?.value);
    const rawEps = parseInt(document.getElementById('pd-add-max-episodes')?.value);
    const rawAge = parseInt(document.getElementById('pd-add-max-age')?.value);
    const rawInterval = parseInt(document.getElementById('pd-add-check-interval')?.value);
    return {
        rss_url: rssUrl,
        playback_speed: isNaN(speedVal) ? null : speedVal,
        silence_removal_enabled: document.getElementById('pd-add-silence')?.checked || false,
        transcription_enabled: document.getElementById('pd-add-transcription')?.checked || false,
        max_episodes_override: isNaN(rawEps) ? null : rawEps,
        max_age_days_override: isNaN(rawAge) ? null : rawAge,
        // Blank: left unset (the install's default on add, unchanged on edit) (#34).
        check_interval_minutes: isNaN(rawInterval) ? null : rawInterval,
        sponsorblock_enabled: document.getElementById('pd-add-sponsorblock')?.checked || false,
        sponsorblock_categories: Array.from(document.querySelectorAll('.pd-add-sb-cat:checked')).map(el => el.value),
        youtube_channel_url: document.getElementById('pd-add-youtube-channel-url')?.value || null,
    };
}

// ── Edit settings modal ───────────────────────────────────────────────────────

function pdOpenEditModal(feedId) {
    const feed = pdFeeds.find(f => f.id === feedId);
    if (!feed) return;
    pdEditingFeedId = feedId;

    const title = document.getElementById('pd-edit-title');
    if (title) title.textContent = feed.title || feed.rss_url;

    const speed = document.getElementById('pd-edit-speed');
    if (speed) speed.value = feed.playback_speed != null ? feed.playback_speed : '';

    const silence = document.getElementById('pd-edit-silence');
    if (silence) silence.checked = feed.silence_removal_enabled || false;

    const transcription = document.getElementById('pd-edit-transcription');
    if (transcription) transcription.checked = feed.transcription_enabled || false;

    const maxEps = document.getElementById('pd-edit-max-episodes');
    if (maxEps) maxEps.value = feed.max_episodes_override != null ? feed.max_episodes_override : '';

    const maxAge = document.getElementById('pd-edit-max-age');
    if (maxAge) maxAge.value = feed.max_age_days_override != null ? feed.max_age_days_override : '';

    const checkInterval = document.getElementById('pd-edit-check-interval');
    if (checkInterval) checkInterval.value = feed.check_interval_minutes ?? 30;

    const sb = document.getElementById('pd-edit-sponsorblock');
    if (sb) {
        sb.checked = feed.sponsorblock_enabled || false;
        toggleSponsorblockCategories('edit');
    }
    document.querySelectorAll('.pd-edit-sb-cat').forEach(el => {
        el.checked = (feed.sponsorblock_categories || []).includes(el.value);
    });
    const ytUrl = document.getElementById('pd-edit-youtube-channel-url');
    if (ytUrl) ytUrl.value = feed.youtube_channel_url || '';

    const errEl = document.getElementById('pd-edit-error');
    if (errEl) errEl.textContent = '';

    const submit = document.getElementById('pd-edit-submit');
    if (submit) submit.disabled = false;

    const modal = document.getElementById('pd-edit-modal');
    if (modal) modal.style.display = 'flex';
}

function closeEditModal() {
    const modal = document.getElementById('pd-edit-modal');
    if (modal) modal.style.display = 'none';
    pdEditingFeedId = null;
}

async function submitEditFeed() {
    if (!pdEditingFeedId) return;

    const speedVal = parseFloat(document.getElementById('pd-edit-speed')?.value);
    const rawEps = parseInt(document.getElementById('pd-edit-max-episodes')?.value);
    const rawAge = parseInt(document.getElementById('pd-edit-max-age')?.value);
    const rawInterval = parseInt(document.getElementById('pd-edit-check-interval')?.value);
    const body = {
        playback_speed: isNaN(speedVal) ? null : speedVal,
        silence_removal_enabled: document.getElementById('pd-edit-silence')?.checked || false,
        transcription_enabled: document.getElementById('pd-edit-transcription')?.checked || false,
        max_episodes_override: isNaN(rawEps) ? null : rawEps,
        max_age_days_override: isNaN(rawAge) ? null : rawAge,
        // Blank: left unset (the install's default on add, unchanged on edit) (#34).
        check_interval_minutes: isNaN(rawInterval) ? null : rawInterval,
        sponsorblock_enabled: document.getElementById('pd-edit-sponsorblock')?.checked,
        sponsorblock_categories: Array.from(document.querySelectorAll('.pd-edit-sb-cat:checked')).map(el => el.value),
        youtube_channel_url: document.getElementById('pd-edit-youtube-channel-url')?.value || null,
        clear_youtube_channel_url: !(document.getElementById('pd-edit-youtube-channel-url')?.value),
    };

    const submit = document.getElementById('pd-edit-submit');
    const errEl = document.getElementById('pd-edit-error');
    if (submit) submit.disabled = true;
    if (errEl) errEl.textContent = '';

    try {
        await pdApiFetch(`/api/podcast-feeds/${pdEditingFeedId}`, { method: 'PATCH', body: JSON.stringify(body) });
        closeEditModal();
        await loadPodcastFeeds();
    } catch (e) {
        if (errEl) errEl.textContent = e.message;
        if (submit) submit.disabled = false;
    }
}

// ── Remove feed ───────────────────────────────────────────────────────────────

function pdEpisodeTotal(feed) {
    const c = feed.episode_counts || {};
    return (c.pending || 0) + (c.downloading || 0) + (c.completed || 0) + (c.failed || 0);
}

async function pdConfirmRemove(feedId) {
    const feed = pdFeeds.find(f => f.id === feedId);
    const title = feed?.title || feed?.rss_url || 'this feed';
    const n = feed ? pdEpisodeTotal(feed) : 0;
    const what = n === 1 ? '1 episode' : `${n} episodes`;
    if (!confirm(`Remove "${title}"? This deletes its ${what} from the NAS and Navidrome. This can't be undone.`)) return;
    try {
        await pdApiFetch(`/api/podcast-feeds/${feedId}`, { method: 'DELETE' });
        await loadPodcastFeeds();
    } catch (e) {
        alert(`Error removing feed: ${e.message}`);
    }
}

// ── Utilities ─────────────────────────────────────────────────────────────────

// `url` when it is an absolute http(s) URL, else ''. Artwork URLs come from
// podcast feeds and directories, so anything else (javascript:, data:) is dropped.
function pdSafeHttpUrl(url) {
    try {
        const u = new URL(String(url));
        return u.protocol === 'http:' || u.protocol === 'https:' ? u.href : '';
    } catch (e) {
        return '';
    }
}

function pdEsc(str) {
    return String(str)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
}

// ─── Podcast Search ───────────────────────────────────────────────────────────

function pdSwitchTab(tab) {
    const isSearch = tab === 'search';
    document.getElementById('pd-tab-search')?.classList.toggle('active', isSearch);
    document.getElementById('pd-tab-manual')?.classList.toggle('active', !isSearch);
    const searchPanel = document.getElementById('pd-tab-search-panel');
    if (searchPanel) searchPanel.style.display = isSearch ? '' : 'none';
    const manualPanel = document.getElementById('pd-tab-manual-panel');
    if (manualPanel) manualPanel.style.display = isSearch ? 'none' : '';
}

async function pdSearchPodcasts() {
    const q = (document.getElementById('pd-search-query')?.value || '').trim();
    const resultsEl = document.getElementById('pd-search-results');
    const btn = document.getElementById('pd-search-btn');
    if (btn?.disabled) return; // prevent concurrent searches via Enter key
    if (!q || !resultsEl) return;

    if (btn) { btn.disabled = true; btn.textContent = 'Searching\u2026'; }
    resultsEl.replaceChildren();
    pdSearchResults = [];

    try {
        const results = await pdApiFetch('/api/podcast-search?q=' + encodeURIComponent(q));
        pdSearchResults = results;

        if (!results.length) {
            const p = document.createElement('p');
            p.style.cssText = 'font-size:0.875rem;color:var(--text-muted,#999);margin:0.5rem 0';
            p.textContent = 'No podcasts found for \u201c' + q + '\u201d';
            resultsEl.appendChild(p);
            return;
        }

        const subscribedUrls = new Set(pdFeeds.map(f => f.rss_url));
        // Build result rows using pdEsc() for all dynamic values.
        // RSS URLs are referenced by numeric index (not interpolated into attributes)
        // to prevent attribute injection.
        const fragment = document.createDocumentFragment();
        results.forEach((r, i) => {
            const row = document.createElement('div');
            row.className = 'pd-search-result';
            row.id = 'pd-sr-' + i;

            const img = document.createElement('img');
            img.alt = '';
            const artwork = pdSafeHttpUrl(r.artwork_url);
            if (artwork) {
                img.src = artwork;
                img.onerror = function() { this.style.display = 'none'; };
            } else {
                img.style.display = 'none';
            }

            const info = document.createElement('div');
            info.className = 'pd-search-result-info';

            const titleEl = document.createElement('div');
            titleEl.className = 'pd-search-result-title';
            titleEl.title = r.title || '';
            titleEl.textContent = r.title || '';

            const pubEl = document.createElement('div');
            pubEl.className = 'pd-search-result-publisher';
            pubEl.textContent = r.publisher || '';

            info.appendChild(titleEl);
            info.appendChild(pubEl);

            row.appendChild(img);
            row.appendChild(info);

            if (subscribedUrls.has(r.rss_url)) {
                const badge = document.createElement('span');
                badge.style.cssText = 'font-size:0.75rem;color:var(--text-muted,#999);flex-shrink:0';
                badge.textContent = 'Subscribed';
                row.appendChild(badge);
            } else {
                const subBtn = document.createElement('button');
                subBtn.className = 'btn-primary pd-sr-subscribe';
                subBtn.style.cssText = 'font-size:0.75rem;padding:0.25rem 0.75rem;flex-shrink:0';
                subBtn.dataset.idx = i;
                subBtn.textContent = 'Subscribe';
                subBtn.addEventListener('click', () => pdSubscribeResult(i));
                row.appendChild(subBtn);
            }

            fragment.appendChild(row);
        });
        resultsEl.appendChild(fragment);
    } catch (e) {
        const p = document.createElement('p');
        p.className = 'pd-error';
        p.textContent = 'Search unavailable, please try again';
        resultsEl.appendChild(p);
    } finally {
        if (btn) { btn.disabled = false; btn.textContent = 'Search'; }
    }
}

async function pdSubscribeResult(idx) {
    const rssUrl = pdSearchResults[idx]?.rss_url;
    if (!rssUrl) return;

    const row = document.getElementById('pd-sr-' + idx);
    const btn = row?.querySelector('.pd-sr-subscribe');
    if (btn) { btn.disabled = true; btn.textContent = 'Subscribing\u2026'; }

    // Remove any previous error for this row
    const prevErr = row?.nextElementSibling;
    if (prevErr?.classList.contains('pd-sr-err')) prevErr.remove();

    try {
        await pdApiFetch('/api/podcast-feeds', {
            method: 'POST',
            body: JSON.stringify({ rss_url: rssUrl }),
        });
    } catch (e) {
        if (btn) { btn.disabled = false; btn.textContent = 'Subscribe'; }
        const errDiv = document.createElement('div');
        errDiv.className = 'pd-sr-err pd-error';
        errDiv.style.cssText = 'margin:0 0 0.25rem 52px';
        errDiv.textContent = e.message || 'Failed to subscribe';
        row?.insertAdjacentElement('afterend', errDiv);
        return;
    }

    // Replace button with "Subscribed" badge (POST succeeded)
    if (btn) {
        const badge = document.createElement('span');
        badge.style.cssText = 'font-size:0.75rem;color:var(--text-muted,#999);flex-shrink:0';
        badge.textContent = 'Subscribed';
        btn.replaceWith(badge);
    }
    // Refresh feed list silently — failure here doesn't affect the subscribe success UI
    loadPodcastFeeds().catch(() => {});
}

// ─── Podcast Trending ─────────────────────────────────────────────────────────

async function pdLoadTrending(force) {
    const resultsEl = document.getElementById('pd-trending-results');
    const refreshBtn = document.getElementById('pd-trending-refresh');
    if (!resultsEl) return;

    // Use cache unless forced refresh or never loaded
    if (!force && pdTrendingLoaded) {
        pdRenderTrending(resultsEl, pdTrendingResults);
        return;
    }

    // Loading state
    if (refreshBtn) refreshBtn.disabled = true;
    resultsEl.replaceChildren();
    const spinner = document.createElement('p');
    spinner.style.cssText = 'font-size:0.875rem;color:var(--text-muted,#999);margin:0.5rem 0';
    spinner.textContent = 'Loading trending podcasts\u2026';
    resultsEl.appendChild(spinner);

    try {
        const results = await pdApiFetch('/api/podcast-trending');
        pdTrendingResults = results;
        pdTrendingLoaded = true;
        pdRenderTrending(resultsEl, results);
    } catch (e) {
        resultsEl.replaceChildren();
        const errP = document.createElement('p');
        errP.className = 'pd-error';
        errP.style.cssText = 'margin:0.5rem 0';
        errP.textContent = 'Trending unavailable, please try again';

        const retryBtn = document.createElement('button');
        retryBtn.className = 'btn-ghost';
        retryBtn.style.cssText = 'margin-left:0.5rem';
        retryBtn.textContent = 'Retry';
        retryBtn.addEventListener('click', () => pdLoadTrending(true));

        const row = document.createElement('div');
        row.style.cssText = 'display:flex;align-items:center;padding:0.5rem 0';
        row.appendChild(errP);
        row.appendChild(retryBtn);
        resultsEl.appendChild(row);
    } finally {
        if (refreshBtn) refreshBtn.disabled = false;
    }
}

function pdRenderTrending(resultsEl, results) {
    resultsEl.replaceChildren();

    if (!results.length) {
        const empty = document.createElement('p');
        empty.style.cssText = 'font-size:0.875rem;color:var(--text-muted,#999);margin:0.5rem 0';
        empty.textContent = 'No trending podcasts available right now';
        resultsEl.appendChild(empty);
        return;
    }

    const subscribedUrls = new Set(pdFeeds.map(f => f.rss_url));

    results.forEach((r, i) => {
        const row = document.createElement('div');
        row.className = 'pd-search-result';
        row.id = 'pd-tr-' + i;

        const img = document.createElement('img');
        img.alt = '';
        const artwork = pdSafeHttpUrl(r.artwork_url);
        if (artwork) {
            img.src = artwork;
            img.onerror = function() { this.style.display = 'none'; };
        } else {
            img.style.display = 'none';
        }

        const info = document.createElement('div');
        info.className = 'pd-search-result-info';

        const title = document.createElement('div');
        title.className = 'pd-search-result-title';
        title.textContent = r.title || '';
        title.title = r.title || '';

        const publisher = document.createElement('div');
        publisher.className = 'pd-search-result-publisher';
        publisher.textContent = r.publisher || '';

        info.appendChild(title);
        info.appendChild(publisher);

        row.appendChild(img);
        row.appendChild(info);

        if (subscribedUrls.has(r.rss_url)) {
            const badge = document.createElement('span');
            badge.style.cssText = 'font-size:0.75rem;color:var(--text-muted,#999);flex-shrink:0';
            badge.textContent = 'Subscribed';
            row.appendChild(badge);
        } else {
            const btn = document.createElement('button');
            btn.className = 'btn-primary pd-tr-subscribe';
            btn.style.cssText = 'font-size:0.75rem;padding:0.25rem 0.75rem;flex-shrink:0';
            btn.textContent = 'Subscribe';
            btn.dataset.idx = i;
            btn.addEventListener('click', () => pdSubscribeTrending(i));
            row.appendChild(btn);
        }

        resultsEl.appendChild(row);
    });
}

async function pdSubscribeTrending(idx) {
    const rssUrl = pdTrendingResults[idx]?.rss_url;
    if (!rssUrl) return;

    const row = document.getElementById('pd-tr-' + idx);
    const btn = row?.querySelector('.pd-tr-subscribe');
    if (btn) { btn.disabled = true; btn.textContent = 'Subscribing\u2026'; }

    // Remove any previous error for this row
    const prevErr = row?.nextElementSibling;
    if (prevErr?.classList.contains('pd-tr-err')) prevErr.remove();

    try {
        await pdApiFetch('/api/podcast-feeds', {
            method: 'POST',
            body: JSON.stringify({ rss_url: rssUrl }),
        });
    } catch (e) {
        if (btn) { btn.disabled = false; btn.textContent = 'Subscribe'; }
        const errDiv = document.createElement('div');
        errDiv.className = 'pd-tr-err pd-error';
        errDiv.style.cssText = 'margin:0 0 0.25rem 52px';
        errDiv.textContent = e.message || 'Failed to subscribe';
        row?.insertAdjacentElement('afterend', errDiv);
        return;
    }
    if (btn) {
        const badge = document.createElement('span');
        badge.style.cssText = 'font-size:0.75rem;color:var(--text-muted,#999);flex-shrink:0';
        badge.textContent = 'Subscribed';
        btn.replaceWith(badge);
    }
    loadPodcastFeeds().catch(() => {});
}

// ── Wiring (#34) ──────────────────────────────────────────────────────────────
// The Content-Security-Policy allows no inline handlers, so every control the
// markup used to wire with on...= is wired here. This file loads at the end of
// <body>, so the elements exist.

function pdOn(id, event, handler) {
    const el = document.getElementById(id);
    if (el) el.addEventListener(event, handler);
}

// One listener for the feed table's row buttons, which are re-rendered often.
function pdFeedRowAction(e) {
    const btn = e.target.closest('[data-pd-action]');
    if (!btn) return;
    const fid = Number(btn.dataset.feedId);
    switch (btn.dataset.pdAction) {
        case 'toggle-episodes': pdToggleEpisodes(fid); break;
        case 'edit': pdOpenEditModal(fid); break;
        case 'remove': pdConfirmRemove(fid); break;
    }
}

pdOn('pd-add-feed-btn', 'click', openAddFeedModal);
pdOn('pd-trending-refresh', 'click', (e) => { e.preventDefault(); pdLoadTrending(true); });
pdOn('pd-add-modal', 'click', (e) => { if (e.target === e.currentTarget) closeAddFeedModal(); });
pdOn('pd-tab-search', 'click', () => pdSwitchTab('search'));
pdOn('pd-tab-manual', 'click', () => pdSwitchTab('manual'));
pdOn('pd-search-query', 'keydown', (e) => { if (e.key === 'Enter') pdSearchPodcasts(); });
pdOn('pd-search-btn', 'click', pdSearchPodcasts);
pdOn('pd-search-cancel', 'click', closeAddFeedModal);
pdOn('pd-add-sponsorblock', 'change', () => toggleSponsorblockCategories('add'));
pdOn('pd-add-cancel', 'click', closeAddFeedModal);
pdOn('pd-add-submit', 'click', submitAddFeed);
pdOn('pd-edit-modal', 'click', (e) => { if (e.target === e.currentTarget) closeEditModal(); });
pdOn('pd-edit-sponsorblock', 'change', () => toggleSponsorblockCategories('edit'));
pdOn('pd-edit-clear-yt', 'click', clearYoutubeChannelUrl);
pdOn('pd-edit-cancel', 'click', closeEditModal);
pdOn('pd-edit-submit', 'click', submitEditFeed);
pdOn('pd-feeds-tbody', 'click', pdFeedRowAction);
