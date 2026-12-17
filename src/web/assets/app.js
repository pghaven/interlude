// ============================================================================
// Sign-in: every /api call goes through apiFetch
// ============================================================================

let signingOut = false;

// End the session and go to the sign-in page. Posting /auth/logout makes the
// server drop a session whose Navidrome token was rejected.
async function signOut() {
  if (signingOut) return;
  signingOut = true;
  try {
    await fetch('/auth/logout', { method: 'POST' });
  } catch (err) {
    console.error('Sign-out request failed:', err);
  }
  location.href = '/login';
}

// Same as fetch (same-origin, cookies included), but a 401 signs out and never returns.
async function apiFetch(url, options) {
  const response = await fetch(url, options);
  if (response.status === 401) {
    await signOut();
    // The page is going to sign-in: never settle, so the caller stops here (#34).
    return new Promise(() => {});
  }
  return response;
}

async function loadWhoAmI() {
  try {
    const response = await apiFetch('/api/me');
    if (!response.ok) return;
    const me = await response.json();
    const label = document.getElementById('signed-in-as');
    if (label) label.textContent = 'Signed in as ' + me.username;
    const banner = document.getElementById('no-podcasts-banner');
    if (banner) banner.classList.toggle('hidden', me.can_see_podcasts !== false);
    // Feed edit and remove and episode delete are for Navidrome admins only; the
    // server refuses anyone else (403), so non-admins are not offered them.
    document.body.classList.toggle('is-admin', me.is_admin === true);
  } catch (err) {
    console.error('Failed to load the signed-in user:', err);
  }
}

const signOutBtn = document.getElementById('sign-out-btn');
if (signOutBtn) signOutBtn.addEventListener('click', signOut);
loadWhoAmI();

// ============================================================================
// Theme Management
// ============================================================================

function initTheme() {
  const savedTheme = localStorage.getItem('theme');
  const prefersDark = window.matchMedia('(prefers-color-scheme: dark)').matches;
  const theme = savedTheme || (prefersDark ? 'dark' : 'dark'); // Default to dark

  setTheme(theme);
}

function setTheme(theme) {
  document.documentElement.setAttribute('data-theme', theme);
  localStorage.setItem('theme', theme);
  updateThemeIcon(theme);
}

function toggleTheme() {
  const currentTheme = document.documentElement.getAttribute('data-theme') || 'dark';
  const newTheme = currentTheme === 'dark' ? 'light' : 'dark';
  setTheme(newTheme);
}

function updateThemeIcon(theme) {
  const icon = document.getElementById('theme-icon');
  if (icon) {
    icon.textContent = theme === 'dark' ? '🌙' : '☀️';
  }
}

// Initialize theme on load
initTheme();

// Theme toggle button
document.getElementById('theme-toggle')?.addEventListener('click', toggleTheme);

// ============================================================================
// Podcast Mixer - Settings Sheet
// ============================================================================

function openPodcastSettings() {
  const overlay = document.getElementById('settings-overlay');
  const sheet = document.getElementById('settings-sheet');

  if (overlay && sheet) {
    overlay.classList.add('show');
    sheet.classList.add('show');
    // Prevent body scroll on mobile
    document.body.style.overflow = 'hidden';
  }
}

function closePodcastSettings() {
  const overlay = document.getElementById('settings-overlay');
  const sheet = document.getElementById('settings-sheet');

  if (overlay && sheet) {
    overlay.classList.remove('show');
    sheet.classList.remove('show');
    // Restore body scroll
    document.body.style.overflow = '';
  }
}

// Settings button
document.getElementById('pm-settings-btn')?.addEventListener('click', openPodcastSettings);

// Close button
document.getElementById('settings-close-btn')?.addEventListener('click', closePodcastSettings);

// Overlay click
document.getElementById('settings-overlay')?.addEventListener('click', closePodcastSettings);

// Touch drag-to-close
let touchStartY = 0;
let touchMoveY = 0;

const settingsHandle = document.querySelector('.settings-sheet-handle');
if (settingsHandle) {
  settingsHandle.addEventListener('touchstart', (e) => {
    touchStartY = e.touches[0].clientY;
    touchMoveY = touchStartY;
  });

  settingsHandle.addEventListener('touchmove', (e) => {
    touchMoveY = e.touches[0].clientY;
    const delta = touchMoveY - touchStartY;

    if (delta > 0) {
      const sheet = document.getElementById('settings-sheet');
      if (sheet) {
        sheet.style.transform = `translateY(${delta}px)`;
      }
    }
  });

  settingsHandle.addEventListener('touchend', () => {
    const delta = touchMoveY - touchStartY;
    const sheet = document.getElementById('settings-sheet');

    if (sheet) {
      sheet.style.transform = '';

      if (delta > 100) {
        closePodcastSettings();
      }
    }
  });
}

// ============================================================================
// Blend Ratio Controls
// ============================================================================

// Helper to get current slider/number values
function getCurrentRatioValues() {
  const musicSlider = document.getElementById('music-tracks-slider');
  const podcastSlider = document.getElementById('podcast-tracks-slider');
  const leadinSlider = document.getElementById('leadin-tracks-slider');

  return {
    music: musicSlider ? parseInt(musicSlider.value, 10) : 1,
    podcast: podcastSlider ? parseInt(podcastSlider.value, 10) : 3,
    leadin: leadinSlider ? parseInt(leadinSlider.value, 10) : 0
  };
}

// Update all UI elements to match the current values
function syncRatioUI() {
  const musicSlider = document.getElementById('music-tracks-slider');
  const musicNumber = document.getElementById('music-tracks-number');
  const podcastSlider = document.getElementById('podcast-tracks-slider');
  const podcastNumber = document.getElementById('podcast-tracks-number');
  const leadinSlider = document.getElementById('leadin-tracks-slider');
  const leadinNumber = document.getElementById('leadin-tracks-number');

  if (musicSlider && musicNumber) musicNumber.value = musicSlider.value;
  if (podcastSlider && podcastNumber) podcastNumber.value = podcastSlider.value;
  if (leadinSlider && leadinNumber) leadinNumber.value = leadinSlider.value;

  updateBlendPreview();
  updateActivePreset();
}

// Set ratio values and sync UI
function setRatio(music, podcast) {
  const musicSlider = document.getElementById('music-tracks-slider');
  const podcastSlider = document.getElementById('podcast-tracks-slider');

  if (musicSlider) musicSlider.value = music;
  if (podcastSlider) podcastSlider.value = podcast;

  syncRatioUI();
}

// Update the active preset button based on current values
function updateActivePreset() {
  const { music, podcast } = getCurrentRatioValues();

  // Find matching preset button
  document.querySelectorAll('.preset-btn').forEach(btn => {
    const ratio = btn.dataset.ratio;
    if (ratio === 'custom') {
      btn.classList.remove('active');
      return;
    }

    // Parse ratio like "1:3" into [1, 3]
    const [m, p] = ratio.split(':').map(n => parseInt(n, 10));
    if (m === music && p === podcast) {
      btn.classList.add('active');
    } else {
      btn.classList.remove('active');
    }
  });
}

// Update the blend preview pattern
function updateBlendPreview() {
  const preview = document.getElementById('blend-preview-pattern');
  if (!preview) return;

  const { music, podcast, leadin } = getCurrentRatioValues();

  // Generate pattern: lead-in podcasts, then alternating cycles
  const pattern = [];

  // Add lead-in podcast episodes
  for (let i = 0; i < leadin; i++) {
    pattern.push('🎙️');
  }

  // Add one cycle of the pattern (music first, then podcasts)
  for (let i = 0; i < music; i++) {
    pattern.push('🎵');
  }
  for (let i = 0; i < podcast; i++) {
    pattern.push('🎙️');
  }

  // Add one more partial cycle to show the repeating nature
  for (let i = 0; i < Math.min(music, 3); i++) {
    pattern.push('🎵');
  }

  preview.textContent = pattern.join(' ');
}

// Preset button handlers
document.querySelectorAll('.preset-btn').forEach(btn => {
  btn.addEventListener('click', () => {
    const ratio = btn.dataset.ratio;

    if (ratio === 'custom') {
      // Just update active state, don't change values
      document.querySelectorAll('.preset-btn').forEach(b => b.classList.remove('active'));
      btn.classList.add('active');
      return;
    }

    // Parse ratio like "1:3" into [music, podcast]
    const [music, podcast] = ratio.split(':').map(n => parseInt(n, 10));
    setRatio(music, podcast);
  });
});

// Slider change handlers
document.getElementById('music-tracks-slider')?.addEventListener('input', (e) => {
  const number = document.getElementById('music-tracks-number');
  if (number) number.value = e.target.value;
  updateBlendPreview();
  updateActivePreset();
});

document.getElementById('podcast-tracks-slider')?.addEventListener('input', (e) => {
  const number = document.getElementById('podcast-tracks-number');
  if (number) number.value = e.target.value;
  updateBlendPreview();
  updateActivePreset();
});

document.getElementById('leadin-tracks-slider')?.addEventListener('input', (e) => {
  const number = document.getElementById('leadin-tracks-number');
  if (number) number.value = e.target.value;
  updateBlendPreview();
});

// Number input change handlers
document.getElementById('music-tracks-number')?.addEventListener('input', (e) => {
  const slider = document.getElementById('music-tracks-slider');
  if (slider) slider.value = e.target.value;
  updateBlendPreview();
  updateActivePreset();
});

document.getElementById('podcast-tracks-number')?.addEventListener('input', (e) => {
  const slider = document.getElementById('podcast-tracks-slider');
  if (slider) slider.value = e.target.value;
  updateBlendPreview();
  updateActivePreset();
});

document.getElementById('leadin-tracks-number')?.addEventListener('input', (e) => {
  const slider = document.getElementById('leadin-tracks-slider');
  if (slider) slider.value = e.target.value;
  updateBlendPreview();
});

document.getElementById('discovery-podcast-slider')?.addEventListener('input', (e) => {
  const number = document.getElementById('discovery-podcast-number');
  if (number) number.value = e.target.value;
});
document.getElementById('discovery-music-slider')?.addEventListener('input', (e) => {
  const number = document.getElementById('discovery-music-number');
  if (number) number.value = e.target.value;
});
document.getElementById('discovery-podcast-number')?.addEventListener('input', (e) => {
  const slider = document.getElementById('discovery-podcast-slider');
  if (slider) slider.value = e.target.value;
});
document.getElementById('discovery-music-number')?.addEventListener('input', (e) => {
  const slider = document.getElementById('discovery-music-slider');
  if (slider) slider.value = e.target.value;
});

// Initialize on page load
setTimeout(() => {
  syncRatioUI();
}, 100);

// ============================================================================
// Track List Selection
// ============================================================================

let selectedTracks = new Set();

// --- Hidden episodes (per person) ---

// The message in a failed reply's JSON body: `error` (most failures), else the
// `errors` list that bad input answers with (#42), else `fallback`.
function errorText(body, fallback) {
  if (body && typeof body.error === 'string' && body.error) return body.error;
  if (body && Array.isArray(body.errors) && body.errors.length) return body.errors.join('; ');
  return fallback;
}

// The server's message for a failed response, else `fallback`.
async function hideErrorMessage(response, fallback) {
  const body = await response.json().catch(() => ({}));
  return errorText(body, fallback);
}

async function loadEpisodeHides() {
  const container = document.getElementById('hidden-episodes-list');
  if (!container) return;
  try {
    const response = await apiFetch('/api/episode-hides');
    if (!response.ok) throw new Error(await hideErrorMessage(response, 'Failed to load hidden episodes'));
    const hidden = await response.json();
    if (hidden.length === 0) {
      container.innerHTML = '<p class="settings-section-hint">No hidden episodes.</p>';
      return;
    }
    container.innerHTML = '';
    hidden.forEach(({ song_id, title }) => {
      const row = document.createElement('div');
      row.className = 'hidden-episode-row';
      const name = document.createElement('span');
      name.textContent = title;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn-ghost btn-sm';
      btn.textContent = 'Unhide';
      btn.addEventListener('click', () => unhideEpisode(song_id));
      row.append(name, btn);
      container.appendChild(row);
    });
  } catch (err) {
    container.innerHTML = `<p class="settings-section-hint">${escapeHtml(err.message)}</p>`;
  }
}

async function hideEpisode(id, btn) {
  try {
    const response = await apiFetch(`/api/episode-hides/${encodeURIComponent(id)}`, { method: 'PUT' });
    if (!response.ok) throw new Error(await hideErrorMessage(response, 'Failed to hide the episode'));
    btn.textContent = 'Hidden';
    btn.disabled = true;
    loadEpisodeHides();
  } catch (err) {
    alert('Failed to hide episode: ' + err.message);
  }
}

async function unhideEpisode(id) {
  try {
    const response = await apiFetch(`/api/episode-hides/${encodeURIComponent(id)}`, { method: 'DELETE' });
    if (!response.ok) throw new Error(await hideErrorMessage(response, 'Failed to unhide the episode'));
    // Offer Hide again on this song's rows in the track list (#34).
    document.querySelectorAll(`.pm-track-row[data-track-id="${CSS.escape(id)}"] .pm-hide-btn`).forEach(btn => {
      btn.textContent = 'Hide';
      btn.disabled = false;
    });
    loadEpisodeHides();
  } catch (err) {
    alert('Failed to unhide episode: ' + err.message);
  }
}

loadEpisodeHides();

function renderTrackList(tracks) {
  const tbody = document.getElementById('pm-track-tbody');
  if (!tbody) return;

  tbody.innerHTML = '';

  if (!tracks || tracks.length === 0) {
    return;
  }

  tracks.forEach(track => {
    const tr = document.createElement('tr');
    tr.className = 'pm-track-row';
    tr.dataset.trackId = track.id;

    const isSelected = selectedTracks.has(track.id);
    if (isSelected) {
      tr.classList.add('selected');
    }

    tr.innerHTML = `
      <td><input type="checkbox" class="pm-track-cb" value="${escapeHtml(track.id)}" ${isSelected ? 'checked' : ''}></td>
      <td>${escapeHtml(track.title)}</td>
      <td>${escapeHtml(track.artist || '')}${track.album ? ' / ' + escapeHtml(track.album) : ''}</td>
      <td>${formatDuration(track.duration)}</td>
      <td>${track.is_podcast ? '<button type="button" class="btn-ghost btn-sm pm-hide-btn" title="Leave this episode out of your mixes">Hide</button>' : ''}</td>
    `;
    if (track.is_podcast) {
      tr.querySelector('.pm-hide-btn').addEventListener('click', (e) => {
        e.stopPropagation();
        hideEpisode(track.id, e.currentTarget);
      });
    }

    tbody.appendChild(tr);
  });

  setupTrackListListeners();
  updateFAB();
}

function setupTrackListListeners() {
  const tbody = document.getElementById('pm-track-tbody');
  if (!tbody) return;

  // Row clicks (click anywhere on row to toggle)
  tbody.querySelectorAll('.pm-track-row').forEach(row => {
    row.addEventListener('click', (e) => {
      // Don't toggle if clicking directly on checkbox (it handles itself)
      if (e.target.classList.contains('pm-track-cb')) return;

      const trackId = row.dataset.trackId;
      const checkbox = row.querySelector('.pm-track-cb');

      if (checkbox) {
        checkbox.checked = !checkbox.checked;
        updateTrackSelection(trackId, checkbox.checked);
      }
    });
  });

  // Checkbox clicks
  tbody.querySelectorAll('.pm-track-cb').forEach(cb => {
    cb.addEventListener('change', (e) => {
      const trackId = cb.value;
      updateTrackSelection(trackId, cb.checked);
    });
  });
}

function updateTrackSelection(trackId, isSelected) {
  if (isSelected) {
    selectedTracks.add(trackId);
  } else {
    selectedTracks.delete(trackId);
  }

  // Update row styling
  const row = document.querySelector(`.pm-track-row[data-track-id="${CSS.escape(trackId)}"]`);
  if (row) {
    if (isSelected) {
      row.classList.add('selected');
    } else {
      row.classList.remove('selected');
    }
  }

  // Update select-all checkbox
  const selectAllCb = document.getElementById('pm-select-all');
  const allCheckboxes = document.querySelectorAll('.pm-track-cb');
  const checkedCount = Array.from(allCheckboxes).filter(cb => cb.checked).length;

  if (selectAllCb) {
    selectAllCb.checked = checkedCount > 0 && checkedCount === allCheckboxes.length;
    selectAllCb.indeterminate = checkedCount > 0 && checkedCount < allCheckboxes.length;
  }

  updateFAB();
}

function updateFAB() {
  const fab = document.getElementById('pm-mark-played-fab');
  if (!fab) return;

  if (selectedTracks.size > 0) {
    fab.classList.add('show');
    fab.textContent = `Mark ${selectedTracks.size} Played`;
  } else {
    fab.classList.remove('show');
  }
}


// ============================================================================
// Utility Functions
// ============================================================================

// Escapes text for HTML content and for quoted attribute values alike
// (& < > " '), the same set as pdEsc in podcast_downloads.js.
function escapeHtml(text) {
    if (!text) return '';
    return String(text)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#39;');
}

// ============================================================================
// Podcast Mixer
// ============================================================================

// --- Mode switching ---
document.querySelectorAll('.mode-tab').forEach(tab => {
    tab.addEventListener('click', () => {
        document.querySelectorAll('.mode-tab').forEach(t => t.classList.remove('active'));
        tab.classList.add('active');

        const mode = tab.dataset.mode;
        const podcastView = document.getElementById('podcast-mixer-view');
        const downloadsPanel = document.getElementById('podcast-downloads-panel');
        const settingsBtn = document.getElementById('pm-settings-btn');

        if (mode === 'podcast-mixer') {
            podcastView.classList.remove('hidden');
            downloadsPanel?.classList.add('hidden');
            settingsBtn?.classList.remove('hidden');

            // Load podcast mixer data on switch
            // (renderMixSelector loads the status once the selected mix is known)
            loadMixes().then(() => {
                loadPodcastTracks();
                loadPodcastConfig();
            });

            // Stop downloads SSE when leaving that tab
            if (typeof onPodcastDownloadsTabDeactivated === 'function') {
                onPodcastDownloadsTabDeactivated();
            }
        } else if (mode === 'podcast-downloads') {
            podcastView.classList.add('hidden');
            downloadsPanel?.classList.remove('hidden');
            settingsBtn?.classList.add('hidden');

            // Close settings if open
            closePodcastSettings();

            // Notify podcast downloads tab
            if (typeof onPodcastDownloadsTabActivated === 'function') {
                onPodcastDownloadsTabActivated();
            }
        }
    });
});

// Load podcast mixer on initial page load (default tab is podcast-mixer)
// (renderMixSelector loads the status once the selected mix is known)
loadMixes().then(() => {
    loadPodcastTracks();
    loadPodcastConfig();
});

// --- Run Panel ---

// "today 9:41 PM", "yesterday 7:02 AM", "Dec 3, 9:41 PM" or, in another year,
// "Dec 31, 2025, 9:41 PM": when a mix last ran, in the browser's time zone (#42).
function formatLastRun(iso, now) {
    const when = new Date(iso);
    const time = when.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    const dayOf = d => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
    const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
    if (dayOf(when) === dayOf(now)) return 'today ' + time;
    if (dayOf(when) === dayOf(yesterday)) return 'yesterday ' + time;
    const date = { month: 'short', day: 'numeric' };
    if (when.getFullYear() !== now.getFullYear()) date.year = 'numeric';
    return when.toLocaleDateString([], date) + ', ' + time;
}

async function loadPodcastMixerStatus() {
    // Only the reply for the mix still selected is shown: a slow reply for the mix
    // just left must not put its time under the new one (#42).
    const asked = activeMixId;
    const lastRunDiv = document.getElementById('pm-last-run');
    try {
        const query = asked ? `?mix_id=${asked}` : '';
        const response = await apiFetch('/api/podcast-mixer/status' + query);
        if (!response.ok) throw new Error('Failed to load status');
        const data = await response.json();
        if (activeMixId !== asked) return;

        if (data.last_run) {
            lastRunDiv.textContent = 'Last run: ' + formatLastRun(data.last_run, new Date());
        } else {
            lastRunDiv.textContent = 'No previous runs.';
        }
    } catch (err) {
        console.error('Failed to load podcast mixer status:', err);
        if (activeMixId === asked) lastRunDiv.textContent = "Last run: can't load right now.";
    }
}

async function runPodcastMixer() {
    const btn = document.getElementById('pm-update-btn');
    const statusDiv = document.getElementById('pm-status');
    const iconDiv = document.getElementById('pm-status-icon');
    const titleDiv = document.getElementById('pm-status-title');
    const logDiv = document.getElementById('pm-status-log');
    const summaryDiv = document.getElementById('pm-status-summary');

    if (!btn || !statusDiv) return;

    // Update button to loading state
    btn.textContent = '⏳ Updating...';
    btn.disabled = true;

    // Show status section with loading state
    statusDiv.dataset.variant = 'loading';
    statusDiv.classList.remove('hidden');
    if (iconDiv) iconDiv.textContent = '⏳';
    if (titleDiv) titleDiv.textContent = 'Updating Playlist...';
    if (logDiv) {
        logDiv.textContent = '';
        logDiv.style.display = ''; // a previous success auto-hid it
    }
    if (summaryDiv) summaryDiv.innerHTML = '';

    try {
        const url = activeMixId ? `/api/podcast-mixes/${activeMixId}/run` : '/api/podcast-mixer/run';
        const response = await apiFetch(url, { method: 'POST' });
        if (!response.ok) throw new Error(await hideErrorMessage(response, 'Podcast mixer run failed'));

        const data = await response.json();

        // Success state, or a warning when the run succeeded but something
        // needs attention, e.g. a music playlist with no tracks (#63)
        const warnings = data.warnings || [];
        if (warnings.length) {
            statusDiv.dataset.variant = 'warning';
            if (iconDiv) iconDiv.textContent = '⚠';
            if (titleDiv) titleDiv.textContent = 'Playlist Updated with Warnings';
            if (logDiv) logDiv.textContent = warnings.map(w => 'Warning: ' + w).join('\n');
        } else {
            statusDiv.dataset.variant = 'success';
            if (iconDiv) iconDiv.textContent = '✓';
            if (titleDiv) titleDiv.textContent = 'Playlist Updated Successfully';
        }

        // Display summary (the run endpoints return the result fields directly)
        if (summaryDiv) {
            const r = data;
            summaryDiv.innerHTML = `
                <div><strong>Playlist:</strong> ${escapeHtml(r.playlist_name || r.playlist_id)}</div>
                <div><strong>Total tracks:</strong> ${Number(r.total_tracks)}</div>
                <div><strong>Podcast tracks:</strong> ${Number(r.podcast_tracks)}</div>
                <div><strong>Music tracks:</strong> ${Number(r.music_tracks)}</div>
            `;
        }

        // Auto-collapse the log after 5 seconds, but keep warnings on screen
        if (!warnings.length) {
            setTimeout(() => {
                if (logDiv) logDiv.style.display = 'none';
            }, 5000);
        }

        // Refresh tracks
        await loadPodcastTracks();
        // The "Last run" line, which otherwise kept its stale text (#34).
        await loadPodcastMixerStatus();
    } catch (err) {
        // Error state
        statusDiv.dataset.variant = 'error';
        if (iconDiv) iconDiv.textContent = '✗';
        if (titleDiv) titleDiv.textContent = 'Update Failed';
        if (logDiv) logDiv.textContent = 'Error: ' + err.message;
    } finally {
        // Reset button
        btn.textContent = '🔄 Update Playlist';
        btn.disabled = false;
    }
}

document.getElementById('pm-update-btn')?.addEventListener('click', runPodcastMixer);

// --- Track List Panel ---

async function loadPodcastTracks() {
    const container = document.getElementById('pm-track-list-container');
    if (!container) return;

    try {
        const url = activeMixId ? `/api/podcast-mixes/${activeMixId}/tracks` : '/api/podcast-mixer/tracks';
        const response = await apiFetch(url);
        if (!response.ok) throw new Error('Failed to load tracks');
        const data = await response.json();

        if (!data.tracks || data.tracks.length === 0) {
            container.innerHTML = `
                <div class="pm-track-list-empty">
                    <p>No tracks yet. Click "Update Playlist" to generate your mix.</p>
                </div>
            `;
            selectedTracks.clear();
            return;
        }

        // Build track table
        const playlistName = escapeHtml(data.playlist_name || 'Podcast Mix');
        const trackCount = data.tracks.length;

        container.innerHTML = `
            <div class="pm-track-list-header">
                <h3>${playlistName}</h3>
                <p>${trackCount} tracks</p>
            </div>
            <div class="pm-track-list-table">
                <table>
                    <thead>
                        <tr>
                            <th><input type="checkbox" id="pm-select-all"></th>
                            <th>Title</th>
                            <th>Artist / Album</th>
                            <th>Duration</th>
                            <th></th>
                        </tr>
                    </thead>
                    <tbody id="pm-track-tbody">
                    </tbody>
                </table>
            </div>
        `;

        selectedTracks.clear();
        renderTrackList(data.tracks);

        // Re-attach select-all handler
        const selectAllCb = document.getElementById('pm-select-all');
        if (selectAllCb) {
            selectAllCb.addEventListener('change', (e) => {
                const checked = e.target.checked;
                selectedTracks.clear();

                document.querySelectorAll('.pm-track-cb').forEach(cb => {
                    cb.checked = checked;
                    if (checked) {
                        selectedTracks.add(cb.value);
                    }

                    const row = cb.closest('.pm-track-row');
                    if (row) {
                        if (checked) {
                            row.classList.add('selected');
                        } else {
                            row.classList.remove('selected');
                        }
                    }
                });

                updateFAB();
            });
        }
    } catch (err) {
        console.error('Failed to load podcast tracks:', err);
        container.innerHTML = `
            <div class="pm-track-list-empty">
                <p>Failed to load tracks: ${escapeHtml(err.message)}</p>
            </div>
        `;
        selectedTracks.clear();
    }
}

// Select-all checkbox handler is set up in loadPodcastTracks()

// Mark selected as played
async function markPodcastPlayed() {
    if (selectedTracks.size === 0) return;

    const trackIds = Array.from(selectedTracks);
    const fab = document.getElementById('pm-mark-played-fab');
    const originalText = fab?.textContent || '';

    try {
        // Update FAB to loading state
        if (fab) {
            fab.textContent = '⏳ Marking...';
            fab.disabled = true;
        }

        const response = await apiFetch('/api/podcast-mixer/mark-played', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ track_ids: trackIds, mix_id: activeMixId || undefined })
        });

        if (!response.ok) throw new Error(await hideErrorMessage(response, 'Failed to mark as played'));

        // Clear selections
        const selectAllCb = document.getElementById('pm-select-all');
        if (selectAllCb) selectAllCb.checked = false;
        selectedTracks.clear();

        // Update FAB (will be hidden by updateFAB())
        updateFAB();

        // Re-run the mixer to refresh playlist
        await runPodcastMixer();
    } catch (err) {
        console.error('Failed to mark as played:', err);
        alert('Failed to mark tracks as played: ' + err.message);
    } finally {
        // Reset FAB
        if (fab) {
            fab.disabled = false;
            fab.textContent = originalText;
        }
    }
}

document.getElementById('pm-mark-played-fab')?.addEventListener('click', markPodcastPlayed);

// Format seconds to mm:ss
function formatDuration(seconds) {
    if (!seconds && seconds !== 0) return '--:--';
    const mins = Math.floor(seconds / 60);
    const secs = Math.floor(seconds % 60);
    return mins + ':' + String(secs).padStart(2, '0');
}

// --- Configuration Panel ---

let podcastSubscriptions = [];
let activeMixId = null;
let allMixes = [];

async function loadMixes() {
    try {
        const response = await apiFetch('/api/podcast-mixes');
        if (!response.ok) return;
        const data = await response.json();
        allMixes = Array.isArray(data) ? data : (data.mixes || []);
        if (!activeMixId) {
            const defaultMix = allMixes.find(m => m.is_default) || allMixes[0];
            if (defaultMix) activeMixId = defaultMix.id;
        }
        renderMixSelector();
    } catch (err) {
        console.error('Failed to load mixes:', err);
    }
}

function renderMixSelector() {
    const select = document.getElementById('pm-mix-selector');
    if (!select) return;
    select.innerHTML = '';
    allMixes.forEach(mix => {
        const option = document.createElement('option');
        option.value = mix.id;
        option.textContent = mix.name + (mix.is_default ? ' (default)' : '');
        if (mix.id === activeMixId) option.selected = true;
        select.appendChild(option);
    });
    const active = allMixes.find(m => m.id === activeMixId);
    const isDefault = !active || active.is_default;

    const deleteBtn = document.getElementById('pm-mix-delete-btn');
    if (deleteBtn) {
        deleteBtn.disabled = isDefault;
        deleteBtn.title = isDefault ? 'Cannot delete the default mix' : 'Delete this mix';
    }
    const defaultBtn = document.getElementById('pm-mix-default-btn');
    if (defaultBtn) {
        defaultBtn.disabled = isDefault;
        defaultBtn.title = isDefault ? 'Already the default mix' : 'Set as default mix';
        defaultBtn.textContent = isDefault ? '★' : '⭐';
    }
    const renameBtn = document.getElementById('pm-mix-rename-btn');
    if (renameBtn) renameBtn.disabled = !active;
    // The "Last run" line belongs to the selected mix (#42).
    loadPodcastMixerStatus();
}

document.getElementById('pm-mix-selector')?.addEventListener('change', (e) => {
    activeMixId = parseInt(e.target.value, 10);
    renderMixSelector(); // update delete button state
    loadPodcastTracks();
    loadPodcastConfig();
});

// --- Create Mix ---

document.getElementById('pm-mix-add-btn')?.addEventListener('click', () => {
    document.getElementById('pm-new-mix-name').value = '';
    document.getElementById('pm-create-mix-error').textContent = '';
    document.getElementById('pm-create-mix-overlay').classList.remove('hidden');
    document.getElementById('pm-new-mix-name').focus();
});

document.getElementById('pm-create-mix-cancel-btn')?.addEventListener('click', () => {
    document.getElementById('pm-create-mix-overlay').classList.add('hidden');
});

document.getElementById('pm-create-mix-overlay')?.addEventListener('click', (e) => {
    if (e.target === e.currentTarget) {
        e.currentTarget.classList.add('hidden');
    }
});

document.getElementById('pm-new-mix-name')?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') submitCreateMix();
});

document.getElementById('pm-create-mix-submit-btn')?.addEventListener('click', submitCreateMix);

async function submitCreateMix() {
    const nameInput = document.getElementById('pm-new-mix-name');
    const errorEl = document.getElementById('pm-create-mix-error');
    const submitBtn = document.getElementById('pm-create-mix-submit-btn');
    const name = nameInput.value.trim();

    if (!name) {
        errorEl.textContent = 'Please enter a mix name.';
        return;
    }

    submitBtn.disabled = true;
    submitBtn.textContent = 'Creating…';
    errorEl.textContent = '';

    try {
        const response = await apiFetch('/api/podcast-mixes', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ name, podcast_playlist_name: `Podcasts - ${name}` })
        });

        if (!response.ok) {
            const err = await response.json().catch(() => ({}));
            throw new Error(errorText(err, 'Failed to create mix'));
        }

        const newMix = await response.json();
        document.getElementById('pm-create-mix-overlay').classList.add('hidden');

        // Switch to new mix
        activeMixId = newMix.id;
        await loadMixes();
        loadPodcastTracks();
        loadPodcastConfig();
    } catch (err) {
        errorEl.textContent = err.message;
    } finally {
        submitBtn.disabled = false;
        submitBtn.textContent = 'Create Mix';
    }
}

// --- Delete Mix ---

document.getElementById('pm-mix-delete-btn')?.addEventListener('click', async () => {
    const active = allMixes.find(m => m.id === activeMixId);
    if (!active || active.is_default) return;

    if (!confirm(`Delete the mix "${active.name}"? This cannot be undone.`)) return;

    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}`, { method: 'DELETE' });
        if (!response.ok) {
            const err = await response.json().catch(() => ({}));
            throw new Error(errorText(err, 'Failed to delete mix'));
        }

        // Switch to default mix
        activeMixId = null;
        await loadMixes();
        loadPodcastTracks();
        loadPodcastConfig();
    } catch (err) {
        alert('Error deleting mix: ' + err.message);
    }
});

// --- Set as Default ---

document.getElementById('pm-mix-default-btn')?.addEventListener('click', async () => {
    const active = allMixes.find(m => m.id === activeMixId);
    if (!active || active.is_default) return;

    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}/default`, { method: 'PUT' });
        if (!response.ok) {
            const err = await response.json().catch(() => ({}));
            throw new Error(errorText(err, 'Failed to set default'));
        }
        await loadMixes();
    } catch (err) {
        alert('Error setting default mix: ' + err.message);
    }
});

// --- Rename Mix ---

document.getElementById('pm-mix-rename-btn')?.addEventListener('click', () => {
    const active = allMixes.find(m => m.id === activeMixId);
    if (!active) return;
    document.getElementById('pm-rename-mix-name').value = active.name;
    document.getElementById('pm-rename-mix-error').textContent = '';
    document.getElementById('pm-rename-mix-overlay').classList.remove('hidden');
    document.getElementById('pm-rename-mix-name').focus();
    document.getElementById('pm-rename-mix-name').select();
});

document.getElementById('pm-rename-mix-cancel-btn')?.addEventListener('click', () => {
    document.getElementById('pm-rename-mix-overlay').classList.add('hidden');
});

document.getElementById('pm-rename-mix-overlay')?.addEventListener('click', (e) => {
    if (e.target === e.currentTarget) e.currentTarget.classList.add('hidden');
});

document.getElementById('pm-rename-mix-name')?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') submitRenameMix();
});

document.getElementById('pm-rename-mix-submit-btn')?.addEventListener('click', submitRenameMix);

async function submitRenameMix() {
    const nameInput = document.getElementById('pm-rename-mix-name');
    const errorEl = document.getElementById('pm-rename-mix-error');
    const submitBtn = document.getElementById('pm-rename-mix-submit-btn');
    const name = nameInput.value.trim();

    if (!name) { errorEl.textContent = 'Please enter a name.'; return; }

    submitBtn.disabled = true;
    submitBtn.textContent = 'Saving…';
    errorEl.textContent = '';

    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ name })
        });
        if (!response.ok) {
            const err = await response.json().catch(() => ({}));
            throw new Error(errorText(err, 'Failed to rename mix'));
        }
        document.getElementById('pm-rename-mix-overlay').classList.add('hidden');
        await loadMixes();
    } catch (err) {
        errorEl.textContent = err.message;
    } finally {
        submitBtn.disabled = false;
        submitBtn.textContent = 'Rename';
    }
}

async function loadPodcastConfig() {
    if (!activeMixId) return;
    try {
        const [mixResponse, subsResponse] = await Promise.all([
            apiFetch(`/api/podcast-mixes/${activeMixId}`),
            apiFetch(`/api/podcast-mixes/${activeMixId}/subscriptions`)
        ]);

        if (subsResponse.ok) {
            const subsData = await subsResponse.json();
            podcastSubscriptions = Array.isArray(subsData) ? subsData : (subsData.subscriptions || []);
            renderSubscriptions();
        }

        if (mixResponse.ok) {
            const mix = await mixResponse.json();
            if (mix.music_playlist_id) {
                restorePlaylistSelection(mix.music_playlist_id);
            }
            if (mix.podcast_playlist_name) {
                document.getElementById('output-playlist-name').value = mix.podcast_playlist_name;
            }
            const musicSlider = document.getElementById('music-tracks-slider');
            const musicNumber = document.getElementById('music-tracks-number');
            if (musicSlider) musicSlider.value = mix.blend_ratio_music;
            if (musicNumber) musicNumber.value = mix.blend_ratio_music;
            const podcastSlider = document.getElementById('podcast-tracks-slider');
            const podcastNumber = document.getElementById('podcast-tracks-number');
            if (podcastSlider) podcastSlider.value = mix.blend_ratio_podcast;
            if (podcastNumber) podcastNumber.value = mix.blend_ratio_podcast;
            const leadinSlider = document.getElementById('leadin-tracks-slider');
            const leadinNumber = document.getElementById('leadin-tracks-number');
            if (leadinSlider) leadinSlider.value = mix.blend_lead_in;
            if (leadinNumber) leadinNumber.value = mix.blend_lead_in;
            // Discovery ratio
            const discoveryPodcastSlider = document.getElementById('discovery-podcast-slider');
            const discoveryPodcastNumber = document.getElementById('discovery-podcast-number');
            const discoveryMusicSlider = document.getElementById('discovery-music-slider');
            const discoveryMusicNumber = document.getElementById('discovery-music-number');
            if (discoveryPodcastSlider) discoveryPodcastSlider.value = mix.discovery_blend_ratio_podcast || 3;
            if (discoveryPodcastNumber) discoveryPodcastNumber.value = mix.discovery_blend_ratio_podcast || 3;
            if (discoveryMusicSlider) discoveryMusicSlider.value = mix.discovery_blend_ratio_music || 1;
            if (discoveryMusicNumber) discoveryMusicNumber.value = mix.discovery_blend_ratio_music || 1;
            // Shuffle music toggle
            const shuffleToggle = document.getElementById('shuffle-music-toggle');
            if (shuffleToggle) shuffleToggle.checked = !!mix.shuffle_music;
            syncRatioUI();
        }
    } catch (err) {
        console.error('Failed to load podcast config:', err);
    }
}

function renderSubscriptions() {
    const list = document.getElementById('subscription-list');
    if (!list) return;

    list.innerHTML = '';

    const headlineSubs = [...podcastSubscriptions]
        .filter(s => (s.section || 'headline') === 'headline')
        .sort((a, b) => (a.sort_order || 0) - (b.sort_order || 0));

    const discoverySubs = [...podcastSubscriptions]
        .filter(s => s.section === 'discovery')
        .sort((a, b) => (a.sort_order || 0) - (b.sort_order || 0));

    const discoveryRatioSection = document.getElementById('discovery-ratio-section');
    if (discoveryRatioSection) {
        discoveryRatioSection.style.display = discoverySubs.length > 0 ? '' : 'none';
    }

    // The headline ratio and lead-in only affect headline podcasts, so a
    // discovery-only mix hides them rather than offering controls that do nothing (#16).
    const headlineRatioSection = document.getElementById('headline-ratio-section');
    if (headlineRatioSection) {
        const discoveryOnly = headlineSubs.length === 0 && discoverySubs.length > 0;
        headlineRatioSection.style.display = discoveryOnly ? 'none' : '';
    }

    const headlineZone = createSubscriptionZone('headline', 'Headline', headlineSubs);
    const discoveryZone = createSubscriptionZone('discovery', 'Discovery', discoverySubs);

    list.appendChild(headlineZone);
    list.appendChild(discoveryZone);

    setupZoneDragReorder(list);
}

function createSubscriptionZone(section, label, subs) {
    const zone = document.createElement('div');
    zone.className = 'subscription-zone';
    zone.dataset.section = section;

    const header = document.createElement('div');
    header.className = 'zone-header';
    header.textContent = label;
    zone.appendChild(header);

    subs.forEach(sub => {
        const row = document.createElement('div');
        row.className = 'subscription-item';
        row.dataset.id = sub.id;
        row.draggable = true;
        row.innerHTML = `
            <div class="subscription-info">
                <span class="subscription-name">${escapeHtml(sub.name)}</span>
                <select class="subscription-mode" data-id="${Number(sub.id)}">
                    <option value="latest" ${sub.mode === 'latest' ? 'selected' : ''}>Latest</option>
                    <option value="all_unplayed" ${sub.mode === 'all_unplayed' ? 'selected' : ''}>All Unplayed</option>
                </select>
            </div>
            <div class="subscription-actions">
                <button type="button" class="subscription-remove" data-id="${Number(sub.id)}" title="Remove">&times;</button>
            </div>
        `;
        zone.appendChild(row);
    });

    zone.querySelectorAll('.subscription-mode').forEach(select => {
        select.addEventListener('change', async () => {
            await updatePodcastSubscription(select.dataset.id, { mode: select.value });
        });
    });

    zone.querySelectorAll('.subscription-remove').forEach(btn => {
        btn.addEventListener('click', async () => {
            if (confirm('Remove this podcast from the mix?')) {
                await removeFromMix(btn.dataset.id);
            }
        });
    });

    return zone;
}

let currentDragItem = null;

function setupZoneDragReorder(list) {
    list.querySelectorAll('.subscription-item').forEach(row => {
        row.addEventListener('dragstart', (e) => {
            currentDragItem = row;
            row.style.opacity = '0.4';
            e.dataTransfer.effectAllowed = 'move';
        });

        row.addEventListener('dragend', () => {
            row.style.opacity = '';
            currentDragItem = null;
            list.querySelectorAll('.subscription-item').forEach(r => r.style.borderTop = '');
        });

        row.addEventListener('dragover', (e) => {
            e.preventDefault();
            if (currentDragItem && currentDragItem !== row) {
                row.style.borderTop = '2px solid var(--pico-primary)';
            }
        });

        row.addEventListener('dragleave', () => {
            row.style.borderTop = '';
        });

        row.addEventListener('drop', async (e) => {
            e.preventDefault();
            e.stopPropagation();
            row.style.borderTop = '';
            if (!currentDragItem || currentDragItem === row) return;

            const sourceZone = currentDragItem.closest('.subscription-zone');
            const targetZone = row.closest('.subscription-zone');

            targetZone.insertBefore(currentDragItem, row);

            if (sourceZone !== targetZone) {
                await updateMixSubscription(
                    parseInt(currentDragItem.dataset.id),
                    { section: targetZone.dataset.section }
                );
            }

            await reorderMixSubscriptions(getSubscriptionIdsInOrder(list));
        });
    });

    list.querySelectorAll('.subscription-zone').forEach(zone => {
        zone.addEventListener('dragover', (e) => {
            if (!e.target.closest('.subscription-item')) e.preventDefault();
        });

        zone.addEventListener('drop', async (e) => {
            if (e.target.closest('.subscription-item')) return;
            e.preventDefault();
            if (!currentDragItem) return;

            const sourceZone = currentDragItem.closest('.subscription-zone');
            zone.appendChild(currentDragItem);

            if (sourceZone !== zone) {
                await updateMixSubscription(
                    parseInt(currentDragItem.dataset.id),
                    { section: zone.dataset.section }
                );
            }

            await reorderMixSubscriptions(getSubscriptionIdsInOrder(list));
        });
    });
}

function getSubscriptionIdsInOrder(list) {
    return Array.from(list.querySelectorAll('.subscription-item')).map(r => parseInt(r.dataset.id));
}

async function updatePodcastSubscription(id, updates) {
    try {
        const response = await apiFetch(`/api/podcasts/${id}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(updates)
        });
        if (!response.ok) throw new Error('Failed to update subscription');
        // Reload config to keep in sync
        await loadPodcastConfig();
    } catch (err) {
        console.error('Failed to update podcast subscription:', err);
    }
}

async function removePodcast(id) {
    try {
        const response = await apiFetch(`/api/podcasts/${id}`, { method: 'DELETE' });
        if (!response.ok) throw new Error('Failed to remove podcast');
        await loadPodcastConfig();
    } catch (err) {
        console.error('Failed to remove podcast:', err);
    }
}


async function reorderPodcasts(idList) {
    // idList is a flat array of subscription IDs in the desired order.
    // The backend expects { order: [{ id, sort_order }, ...] }.
    const order = idList.map((id, index) => ({ id: id, sort_order: index }));
    try {
        const response = await apiFetch('/api/podcasts/reorder', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ order: order })
        });
        if (!response.ok) throw new Error('Failed to reorder');
        await loadPodcastConfig();
    } catch (err) {
        console.error('Failed to reorder podcasts:', err);
    }
}

async function updateMixSubscription(subId, updates) {
    if (!activeMixId) return;
    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}/subscriptions/${subId}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(updates)
        });
        if (!response.ok) throw new Error('Failed to update mix subscription');
        await loadPodcastConfig();
    } catch (err) {
        console.error('Failed to update mix subscription:', err);
    }
}

async function removeFromMix(subId) {
    if (!activeMixId) return;
    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}/subscriptions/${subId}`, {
            method: 'DELETE'
        });
        if (!response.ok) throw new Error('Failed to remove from mix');
        await loadPodcastConfig();
    } catch (err) {
        console.error('Failed to remove from mix:', err);
    }
}

async function reorderMixSubscriptions(idList) {
    if (!activeMixId) return;
    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}/subscriptions/reorder`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ order: idList })
        });
        if (!response.ok) throw new Error('Failed to reorder mix subscriptions');
        await loadPodcastConfig();
    } catch (err) {
        console.error('Failed to reorder mix subscriptions:', err);
    }
}

async function savePodcastConfig() {
    if (!activeMixId) return;
    const btn = document.getElementById('save-config-btn');
    if (!btn) return;

    btn.disabled = true;
    const originalText = btn.textContent;
    btn.textContent = '💾 Saving...';

    const musicPlaylistSelection = document.getElementById('music-playlist-selection');
    const musicPlaylistId = musicPlaylistSelection?.dataset.playlistId || '';

    const config = {
        music_playlist_id: musicPlaylistId,
        podcast_playlist_name: document.getElementById('output-playlist-name')?.value.trim() || 'Podcast Mix',
        blend_ratio_music: parseInt(document.getElementById('music-tracks-slider')?.value || '1', 10),
        blend_ratio_podcast: parseInt(document.getElementById('podcast-tracks-slider')?.value || '3', 10),
        blend_lead_in: parseInt(document.getElementById('leadin-tracks-slider')?.value || '0', 10),
        discovery_blend_ratio_music: parseInt(document.getElementById('discovery-music-slider')?.value || '1', 10),
        discovery_blend_ratio_podcast: parseInt(document.getElementById('discovery-podcast-slider')?.value || '3', 10),
        shuffle_music: document.getElementById('shuffle-music-toggle')?.checked || false
    };

    try {
        const response = await apiFetch(`/api/podcast-mixes/${activeMixId}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(config)
        });

        if (!response.ok) throw new Error(await hideErrorMessage(response, 'Failed to save configuration'));

        btn.textContent = '✓ Saved! Updating playlist...';

        // Re-run the mixer to apply the new configuration
        await runPodcastMixer();

        btn.textContent = '✓ Configuration saved and playlist updated';
        setTimeout(() => {
            btn.textContent = originalText;
        }, 3000);
    } catch (err) {
        alert('Error saving configuration: ' + err.message);
        btn.textContent = originalText;
    } finally {
        btn.disabled = false;
    }
}

document.getElementById('save-config-btn')?.addEventListener('click', savePodcastConfig);

// ============================================================================
// Podcast Mixer Autocomplete (Navidrome search)
// ============================================================================

// Cached playlists for client-side filtering
let cachedPlaylists = null;

// --- Podcast Search Autocomplete ---

function setupPodcastSearchAutocomplete() {
    const searchInput = document.getElementById('podcast-search');
    const resultsDiv = document.getElementById('podcast-results');
    const selectionDiv = document.getElementById('podcast-selection');
    const addBtn = document.getElementById('add-subscription-btn');
    let selectedPodcast = null;
    let timeout = null;

    if (!searchInput || !resultsDiv || !selectionDiv || !addBtn) return;

    searchInput.addEventListener('input', () => {
        clearTimeout(timeout);
        const query = searchInput.value.trim();

        if (query.length < 2) {
            resultsDiv.classList.remove('show');
            return;
        }

        timeout = setTimeout(async () => {
            try {
                const response = await apiFetch(`/api/navidrome/albums/search?q=${encodeURIComponent(query)}&limit=10`);
                if (!response.ok) throw new Error('Search failed');

                const data = await response.json();
                resultsDiv.innerHTML = '';

                if (!data.albums || data.albums.length === 0) {
                    resultsDiv.innerHTML = '<div class="autocomplete-item">No podcasts found</div>';
                    resultsDiv.classList.add('show');
                    return;
                }

                data.albums.forEach(album => {
                    const item = document.createElement('div');
                    item.className = 'autocomplete-item';
                    item.innerHTML = `
                        <div>${escapeHtml(album.name)}</div>
                        <small>${escapeHtml(album.artist || 'Unknown')}</small>
                    `;
                    item.addEventListener('click', () => {
                        selectedPodcast = album;
                        const text = selectionDiv.querySelector('.selection-display-text');
                        if (text) text.textContent = album.name;
                        selectionDiv.classList.add('show');
                        searchInput.value = '';
                        resultsDiv.classList.remove('show');
                        addBtn.disabled = false;
                    });
                    resultsDiv.appendChild(item);
                });

                resultsDiv.classList.add('show');
            } catch (err) {
                console.error('Podcast search error:', err);
                resultsDiv.innerHTML = '<div class="autocomplete-item">Search failed</div>';
                resultsDiv.classList.add('show');
            }
        }, 300);
    });

    // Remove button handler
    const removeBtn = selectionDiv.querySelector('.selection-display-remove');
    if (removeBtn) {
        removeBtn.addEventListener('click', () => {
            selectedPodcast = null;
            selectionDiv.classList.remove('show');
            const text = selectionDiv.querySelector('.selection-display-text');
            if (text) text.textContent = '';
            addBtn.disabled = true;
        });
    }

    // Hide results when clicking outside
    document.addEventListener('click', (e) => {
        if (!searchInput.contains(e.target) && !resultsDiv.contains(e.target)) {
            resultsDiv.classList.remove('show');
        }
    });

    // Add subscription button
    addBtn.addEventListener('click', async () => {
        if (!selectedPodcast) {
            alert('Please select a podcast first.');
            return;
        }

        const modeSelect = document.getElementById('podcast-mode-select');
        const mode = modeSelect ? modeSelect.value : 'latest';

        try {
            addBtn.disabled = true;
            addBtn.textContent = '⏳ Adding...';

            const response = await apiFetch('/api/podcasts', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({
                    name: selectedPodcast.name,
                    album_id: selectedPodcast.id,
                    mode: mode
                })
            });

            let subId;
            if (!response.ok) {
                // Subscription may already exist globally — look it up by album_id
                const allSubsResp = await apiFetch('/api/podcasts');
                if (allSubsResp.ok) {
                    const allSubs = await allSubsResp.json();
                    const existing = (allSubs.podcasts || allSubs).find(
                        s => s.album_id === selectedPodcast.id
                    );
                    if (existing) {
                        subId = existing.id;
                    } else {
                        const error = await response.json().catch(() => ({}));
                        throw new Error(errorText(error, 'Failed to add podcast'));
                    }
                } else {
                    const error = await response.json().catch(() => ({}));
                    throw new Error(errorText(error, 'Failed to add podcast'));
                }
            } else {
                const newSub = await response.json();
                subId = newSub.id;
            }

            // Add to the active mix
            if (activeMixId && subId) {
                await apiFetch(`/api/podcast-mixes/${activeMixId}/subscriptions`, {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({ subscription_id: subId })
                });
            }

            // Clear selection
            selectedPodcast = null;
            selectionDiv.classList.remove('show');
            const text = selectionDiv.querySelector('.selection-display-text');
            if (text) text.textContent = '';
            searchInput.value = '';

            // Reload config to show new subscription
            await loadPodcastConfig();

            addBtn.textContent = '✓ Added';
            setTimeout(() => {
                addBtn.textContent = '+ Add Subscription';
                addBtn.disabled = true;
            }, 2000);
        } catch (err) {
            console.error('Failed to add podcast:', err);
            alert('Failed to add podcast: ' + err.message);
            addBtn.textContent = '+ Add Subscription';
            addBtn.disabled = false;
        }
    });
}

// --- Playlist Search Autocomplete ---

function setupPlaylistSearchAutocomplete() {
    const searchInput = document.getElementById('music-playlist-search');
    const resultsDiv = document.getElementById('music-playlist-results');
    const selectionDiv = document.getElementById('music-playlist-selection');

    if (!searchInput || !resultsDiv || !selectionDiv) return;

    async function fetchPlaylists() {
        try {
            const response = await apiFetch('/api/navidrome/playlists');
            if (!response.ok) throw new Error('Failed to fetch playlists');
            const data = await response.json();
            cachedPlaylists = data.playlists || [];
        } catch (err) {
            console.error('Failed to fetch playlists:', err);
            cachedPlaylists = [];
        }
    }

    function showFilteredPlaylists(filter) {
        resultsDiv.innerHTML = '';
        const query = filter.toLowerCase();
        const filtered = cachedPlaylists.filter(p =>
            p.name.toLowerCase().includes(query)
        );

        if (filtered.length === 0) {
            resultsDiv.innerHTML = '<div class="autocomplete-item">No playlists found</div>';
            resultsDiv.classList.add('show');
            return;
        }

        filtered.forEach(playlist => {
            const item = document.createElement('div');
            item.className = 'autocomplete-item';
            item.innerHTML = `
                <div>${escapeHtml(playlist.name)}</div>
                <small>${Number(playlist.song_count) || 0} tracks • ID: ${escapeHtml(playlist.id)}</small>
            `;
            item.addEventListener('click', () => {
                selectPlaylist(playlist, selectionDiv, searchInput);
                resultsDiv.classList.remove('show');
            });
            resultsDiv.appendChild(item);
        });

        resultsDiv.classList.add('show');
    }

    // Fetch playlists on focus, then filter client-side
    searchInput.addEventListener('focus', async () => {
        // Invalidate cache on focus to pick up new playlists
        cachedPlaylists = null;
        await fetchPlaylists();
        showFilteredPlaylists(searchInput.value.trim());
    });

    searchInput.addEventListener('input', () => {
        if (cachedPlaylists) {
            showFilteredPlaylists(searchInput.value.trim());
        }
    });

    document.addEventListener('click', (e) => {
        if (!searchInput.contains(e.target) && !resultsDiv.contains(e.target)) {
            resultsDiv.classList.remove('show');
        }
    });
}

function selectPlaylist(playlist, selectionDiv, searchInput) {
    searchInput.value = '';
    const text = selectionDiv.querySelector('.selection-display-text');
    if (text) text.textContent = `${playlist.name} (${playlist.id})`;
    selectionDiv.classList.add('show');
    selectionDiv.dataset.playlistId = playlist.id;
}

// Restore playlist selection display from a saved ID
async function restorePlaylistSelection(playlistId) {
    if (!playlistId) return;

    const selectionDiv = document.getElementById('music-playlist-selection');
    if (!selectionDiv) return;

    try {
        if (!cachedPlaylists) {
            const response = await apiFetch('/api/navidrome/playlists');
            if (!response.ok) return;
            const data = await response.json();
            cachedPlaylists = data.playlists || [];
        }

        const match = cachedPlaylists.find(p => p.id === playlistId);
        if (match) {
            const text = selectionDiv.querySelector('.selection-display-text');
            if (text) text.textContent = `${match.name} (${match.id})`;
            selectionDiv.classList.add('show');
            selectionDiv.dataset.playlistId = match.id;
        } else {
            // Show the raw ID if we can't find the name
            const text = selectionDiv.querySelector('.selection-display-text');
            if (text) text.textContent = playlistId;
            selectionDiv.classList.add('show');
            selectionDiv.dataset.playlistId = playlistId;
        }

        // Setup remove button
        const removeBtn = selectionDiv.querySelector('.selection-display-remove');
        if (removeBtn) {
            removeBtn.addEventListener('click', () => {
                selectionDiv.classList.remove('show');
                const text = selectionDiv.querySelector('.selection-display-text');
                if (text) text.textContent = '';
                selectionDiv.dataset.playlistId = '';
            });
        }
    } catch (err) {
        console.error('Failed to restore playlist selection:', err);
    }
}

// Initialize podcast mixer autocomplete
setupPodcastSearchAutocomplete();
setupPlaylistSearchAutocomplete();

// Setup playlist selection remove button
const playlistRemoveBtn = document.querySelector('#music-playlist-selection .selection-display-remove');
if (playlistRemoveBtn) {
    playlistRemoveBtn.addEventListener('click', () => {
        const selectionDiv = document.getElementById('music-playlist-selection');
        if (selectionDiv) {
            selectionDiv.classList.remove('show');
            const text = selectionDiv.querySelector('.selection-display-text');
            if (text) text.textContent = '';
            selectionDiv.dataset.playlistId = '';
        }
    });
}
