use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
};

/// Embedded index.html
pub const INDEX_HTML: &str = include_str!("assets/index.html");

/// Embedded style.css
pub const STYLE_CSS: &str = include_str!("assets/style.css");

/// Embedded app.js
pub const APP_JS: &str = include_str!("assets/app.js");

/// Embedded podcast_downloads.js
pub const PODCAST_DOWNLOADS_JS: &str = include_str!("assets/podcast_downloads.js");

/// Embedded login.html
pub const LOGIN_HTML: &str = include_str!("assets/login.html");

/// Embedded theme.js: sets the theme before the first paint (#34: no inline script).
pub const THEME_JS: &str = include_str!("assets/theme.js");

/// Embedded login.js: the sign-in form (#34: no inline script).
pub const LOGIN_JS: &str = include_str!("assets/login.js");

/// Embedded icon.svg
pub const ICON_SVG: &str = include_str!("assets/icon.svg");

/// Embedded favicon.svg
pub const FAVICON_SVG: &str = include_str!("assets/favicon.svg");

/// Serve index.html
pub async fn serve_index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        INDEX_HTML,
    )
}

/// Serve login.html (open: no session needed to sign in)
pub async fn serve_login() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        LOGIN_HTML,
    )
}

/// Serve style.css
pub async fn serve_style() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

/// Serve app.js
pub async fn serve_app_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

/// Serve theme.js (public: the sign-in page needs it).
pub async fn serve_theme_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        THEME_JS,
    )
}

/// Serve login.js (public: the sign-in page needs it).
pub async fn serve_login_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        LOGIN_JS,
    )
}

/// Serve podcast_downloads.js
pub async fn serve_podcast_downloads_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        PODCAST_DOWNLOADS_JS,
    )
}

/// Serve icon.svg
pub async fn serve_icon() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "image/svg+xml")],
        ICON_SVG,
    )
}

/// Serve favicon.svg
pub async fn serve_favicon() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "image/svg+xml")],
        FAVICON_SVG,
    )
}

#[cfg(test)]
mod tests {
    use super::{
        APP_JS, INDEX_HTML, LOGIN_HTML, LOGIN_JS, PODCAST_DOWNLOADS_JS, STYLE_CSS, THEME_JS,
    };

    /// #16: a mix has two ratios, one for Headline podcasts and one for
    /// Discovery podcasts. Each settings section must say which zone it
    /// governs, and the headline section (ratio and lead-in) must be hidden
    /// for a mix with no headline podcasts, where it has no effect.
    #[test]
    fn each_ratio_section_names_its_zone() {
        assert!(INDEX_HTML.contains(r#"id="headline-ratio-section""#));
        assert!(INDEX_HTML.contains("Headline Ratio</h4>"));
        assert!(INDEX_HTML.contains("Discovery Ratio</h4>"));
        assert!(!INDEX_HTML.contains(">Blend Ratio</h4>"));
    }

    #[test]
    fn headline_ratio_section_follows_headline_podcasts() {
        assert!(APP_JS.contains("getElementById('headline-ratio-section')"));
    }

    #[test]
    fn login_page_posts_json_to_auth_login() {
        assert!(LOGIN_JS.contains("fetch('/auth/login'"));
        assert!(LOGIN_HTML.contains(r#"type="password""#));
    }

    #[test]
    fn login_page_checks_the_cookie_was_kept() {
        assert!(LOGIN_JS.contains("fetch('/api/me')"));
        assert!(LOGIN_JS.contains("did not keep the sign-in"));
    }

    #[test]
    fn hidden_error_messages_stay_hidden() {
        assert!(STYLE_CSS.contains(".error-message[hidden]"));
    }

    #[test]
    fn app_signs_out_and_redirects_on_401() {
        assert!(APP_JS.contains("fetch('/auth/logout'"));
        assert!(APP_JS.contains("location.href = '/login'"));
    }

    #[test]
    fn app_shows_who_is_signed_in() {
        assert!(INDEX_HTML.contains(r#"id="signed-in-as""#));
        assert!(INDEX_HTML.contains(r#"id="sign-out-btn""#));
    }

    /// #20: only a Navidrome admin may change or remove a feed or delete an episode,
    /// so those controls are hidden unless `/api/me` says `is_admin`.
    #[test]
    fn admin_controls_are_hidden_from_non_admins() {
        assert!(APP_JS.contains("classList.toggle('is-admin', me.is_admin === true)"));
        assert!(STYLE_CSS.contains("body:not(.is-admin) .admin-only"));
        for control in [
            r#"class="btn-icon admin-only" data-pd-action="edit""#,
            r#"class="btn-icon btn-danger admin-only" data-pd-action="remove""#,
            r#"class="btn-icon btn-danger pd-delete-ep admin-only""#,
            r#"class="btn-secondary btn-sm pd-delete-retry admin-only""#,
            r#"class="btn-ghost btn-sm pd-delete-cancel admin-only""#,
        ] {
            assert!(PODCAST_DOWNLOADS_JS.contains(control), "{control}");
        }
    }

    /// R23: only an admin may choose a new feed's settings, so the add form's
    /// settings section is hidden and a non-admin's add sends the URL alone.
    #[test]
    fn add_feed_settings_are_for_admins_only() {
        assert!(INDEX_HTML.contains(r#"<details class="pd-settings-section admin-only">"#));
        assert!(PODCAST_DOWNLOADS_JS.contains(
            "document.body.classList.contains('is-admin')\n        ? pdAddFeedSettings(rssUrl)\n        : { rss_url: rssUrl };"
        ));
    }

    /// #34: when the server dropped an add's settings, the page says so and why.
    #[test]
    fn add_feed_shows_dropped_settings() {
        assert!(INDEX_HTML.contains(r#"id="pd-add-notice""#));
        for copy in [
            "Added with the default settings; only an admin can change them.",
            "Added with the default settings; Navidrome could not confirm you are an admin.",
            "settings_dropped_reason === 'admin_check_failed'",
        ] {
            assert!(PODCAST_DOWNLOADS_JS.contains(copy), "{copy}");
        }
    }

    /// #34: the server needs at least 5 minutes, and a blank interval is left out so
    /// the install's default applies (a 30 would count as a setting).
    #[test]
    fn interval_inputs_start_at_five() {
        for (id, placeholder) in [
            ("pd-add-check-interval", "30"),
            ("pd-edit-check-interval", "unchanged if blank"),
        ] {
            let input = format!(r#"id="{id}" placeholder="{placeholder}" min="5""#);
            assert!(INDEX_HTML.contains(&input), "{input}");
        }
    }

    #[test]
    fn a_blank_interval_is_not_sent() {
        assert!(!PODCAST_DOWNLOADS_JS.contains("isNaN(rawInterval) ? 30"));
        assert_eq!(
            PODCAST_DOWNLOADS_JS
                .matches("isNaN(rawInterval) ? null")
                .count(),
            2,
            "add and edit both send a blank interval as unset"
        );
    }

    /// #34: after a 401, `apiFetch` never returns, so a caller does not carry on with
    /// the 401 body while the page goes to sign-in.
    #[test]
    fn api_fetch_stops_callers_on_401() {
        let start = APP_JS.find("async function apiFetch").unwrap();
        let end = start + APP_JS[start + 1..].find("async function").unwrap();
        assert!(
            APP_JS[start..end].contains("return new Promise(() => {});"),
            "{}",
            &APP_JS[start..end]
        );
    }

    /// #34: Unhide puts the Hide button back on the song's rows in the track list.
    #[test]
    fn unhide_restores_the_hide_button() {
        let start = APP_JS.find("async function unhideEpisode").unwrap();
        let end = start + APP_JS[start + 1..].find("\n}\n").unwrap();
        let body = &APP_JS[start..end];
        assert!(body.contains(".pm-hide-btn"), "{body}");
        assert!(body.contains("CSS.escape(id)"), "{body}");
    }

    /// #34: after a run the "Last run" line is fetched again (it used to say "No
    /// previous runs." until the page was reloaded).
    #[test]
    fn a_run_refreshes_the_status_line() {
        let run = APP_JS.find("/run` : '/api/podcast-mixer/run'").unwrap();
        let start = APP_JS[..run].rfind("async function").unwrap();
        let end = start + 1 + APP_JS[start + 1..].find("\nasync function").unwrap();
        assert!(
            APP_JS[start..end].contains("loadPodcastMixerStatus()"),
            "{}",
            &APP_JS[start..end]
        );
    }

    /// #34: a blank interval on the edit form keeps the feed's value.
    #[test]
    fn edit_interval_placeholder_says_blank_keeps_it() {
        assert!(INDEX_HTML
            .contains(r#"id="pd-edit-check-interval" placeholder="unchanged if blank" min="5""#));
    }

    /// `on<event>=` attributes in `src` (an HTML page, or markup inside JS strings):
    /// a space, `on`, lowercase letters, `=`, then a quote, a backslash (an escaped
    /// quote in a JS string) or a letter (an unquoted value). JS property assignments
    /// (`x.onmessage = ...`) have a `.` before `on` and a space after it. Unformatted
    /// JS such as `let one=two` would also match; the scripts are formatted, so a hit
    /// there is a reason to look, not a false alarm to silence (#42).
    fn inline_handlers(src: &str) -> Vec<String> {
        let b = src.as_bytes();
        let mut found = Vec::new();
        for i in 0..b.len().saturating_sub(3) {
            if !b[i].is_ascii_whitespace() || &b[i + 1..i + 3] != b"on" {
                continue;
            }
            let mut j = i + 3;
            while j < b.len() && b[j].is_ascii_lowercase() {
                j += 1;
            }
            let value_starts = |c: u8| matches!(c, b'"' | b'\'' | b'\\') || c.is_ascii_alphabetic();
            if j > i + 3
                && j < b.len()
                && b[j] == b'='
                && b.get(j + 1).is_some_and(|&c| value_starts(c))
            {
                found.push(src[i + 1..j].to_string());
            }
        }
        found
    }

    /// #34: the Content-Security-Policy allows no inline script, so no page or
    /// JS-built markup may carry an `on...=` handler.
    #[test]
    fn no_inline_event_handlers() {
        for (name, src) in [
            ("index.html", INDEX_HTML),
            ("login.html", LOGIN_HTML),
            ("app.js", APP_JS),
            ("podcast_downloads.js", PODCAST_DOWNLOADS_JS),
        ] {
            assert_eq!(inline_handlers(src), Vec::<String>::new(), "{name}");
        }
        assert_eq!(inline_handlers(r#"<b onclick="x()">"#), ["onclick"]);
        assert_eq!(inline_handlers("<b onclick='x()'>"), ["onclick"]);
        assert_eq!(inline_handlers("<b onclick=x()>"), ["onclick"]);
        assert_eq!(inline_handlers(r#"'<b onclick=\"x()\">'"#), ["onclick"]);
        assert!(inline_handlers("a == b && onlyOne = 1").is_empty());
        assert!(inline_handlers("es.onmessage = (e) => 1;").is_empty());
    }

    /// #34: every `<script>` loads a file; none is inline.
    #[test]
    fn no_inline_scripts() {
        for (name, src) in [("index.html", INDEX_HTML), ("login.html", LOGIN_HTML)] {
            for tag in src.split("<script").skip(1) {
                let open = &tag[..tag.find('>').unwrap()];
                assert!(open.contains("src="), "{name}: <script{open}>");
            }
        }
    }

    /// #34: the theme is set before the first paint, as the inline script did.
    #[test]
    fn theme_loads_before_first_paint() {
        let head = &LOGIN_HTML[..LOGIN_HTML.find("</head>").unwrap()];
        assert!(head.contains(r#"<script src="/theme.js"></script>"#));
        assert!(LOGIN_HTML.contains(r#"<script src="/login.js"></script>"#));
        assert!(THEME_JS.contains("localStorage.getItem('theme')"));
        assert!(LOGIN_JS.contains("fetch('/auth/login'"));
    }

    /// #34: each control that had an inline handler is wired in the JS instead.
    #[test]
    fn every_former_handler_is_wired() {
        for wiring in [
            "pdOn('pd-add-feed-btn', 'click', openAddFeedModal)",
            "pdOn('pd-trending-refresh', 'click',",
            "pdLoadTrending(true)",
            "pdOn('pd-add-modal', 'click',",
            "pdOn('pd-tab-search', 'click', () => pdSwitchTab('search'))",
            "pdOn('pd-tab-manual', 'click', () => pdSwitchTab('manual'))",
            "pdOn('pd-search-query', 'keydown',",
            "pdOn('pd-search-btn', 'click', pdSearchPodcasts)",
            "pdOn('pd-search-cancel', 'click', closeAddFeedModal)",
            "pdOn('pd-add-sponsorblock', 'change', () => toggleSponsorblockCategories('add'))",
            "pdOn('pd-add-cancel', 'click', closeAddFeedModal)",
            "pdOn('pd-add-submit', 'click', submitAddFeed)",
            "pdOn('pd-edit-modal', 'click',",
            "pdOn('pd-edit-sponsorblock', 'change', () => toggleSponsorblockCategories('edit'))",
            "pdOn('pd-edit-clear-yt', 'click', clearYoutubeChannelUrl)",
            "pdOn('pd-edit-cancel', 'click', closeEditModal)",
            "pdOn('pd-edit-submit', 'click', submitEditFeed)",
            "pdOn('pd-feeds-tbody', 'click', pdFeedRowAction)",
        ] {
            assert!(PODCAST_DOWNLOADS_JS.contains(wiring), "{wiring}");
        }
        for id in [
            "pd-add-feed-btn",
            "pd-search-cancel",
            "pd-add-cancel",
            "pd-edit-clear-yt",
            "pd-edit-cancel",
        ] {
            assert!(INDEX_HTML.contains(&format!(r#"id="{id}""#)), "{id}");
        }
    }

    /// The `${...}` expressions, with their line numbers, of every template literal
    /// in `src` whose own text holds markup (a `<`), wherever on its lines (#34: not
    /// only lines with a `<`). Nested templates are judged on their own text. Outside
    /// templates, quoted strings, comments and regex literals are skipped, since they
    /// may hold a backtick (see `regex_may_start` for when a `/` opens a regex). Panics on an unclosed
    /// template, so a scan that lost its place fails rather than passing quietly.
    fn markup_interpolations(src: &str) -> Vec<(usize, String)> {
        let b = src.as_bytes();
        let line_of = |i: usize| src[..i].matches('\n').count() + 1;
        let mut found = Vec::new();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'\'' | b'"' => i = skip_string(b, i),
                b'/' if b.get(i + 1) == Some(&b'/') => {
                    while i < b.len() && b[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if b.get(i + 1) == Some(&b'*') => {
                    i = src[i + 2..].find("*/").map_or(b.len(), |k| i + 2 + k + 2);
                }
                b'/' if regex_may_start(b, i) => i = skip_regex(b, i),
                b'`' => i = template(src, i + 1, &line_of, &mut found),
                _ => i += 1,
            }
        }
        found.sort();
        found
    }

    /// The index after the quoted string starting at `i` (its quote at `b[i]`).
    fn skip_string(b: &[u8], mut i: usize) -> usize {
        let quote = b[i];
        i += 1;
        while i < b.len() && b[i] != quote && b[i] != b'\n' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        i + 1
    }

    /// Whether a `/` at `i` starts a regex literal rather than a division: the code
    /// before it (ignoring spaces) ends in an operator or opener, an arrow's `>`, or
    /// the keyword `return`, `typeof` or `case` (#34 review).
    fn regex_may_start(b: &[u8], i: usize) -> bool {
        let before = String::from_utf8_lossy(&b[..i]);
        let before = before.trim_end();
        let Some(last) = before.bytes().last() else {
            return true;
        };
        if b"(,=:[!&|?{};>".contains(&last) {
            return true;
        }
        let word: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        matches!(word.as_str(), "return" | "typeof" | "case")
    }

    /// The index after the regex literal starting at `i`, flags included.
    fn skip_regex(b: &[u8], mut i: usize) -> usize {
        i += 1;
        let mut in_class = false;
        while i < b.len() && b[i] != b'\n' {
            match b[i] {
                b'\\' => i += 1,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => break,
                _ => {}
            }
            i += 1;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_alphabetic() {
            i += 1;
        }
        i
    }

    /// Scan one template literal starting after its opening backtick; returns the
    /// index after its closing backtick.
    fn template(
        src: &str,
        mut i: usize,
        line_of: &dyn Fn(usize) -> usize,
        found: &mut Vec<(usize, String)>,
    ) -> usize {
        let b = src.as_bytes();
        let open = i - 1;
        let mut text = String::new();
        let mut exprs = Vec::new();
        loop {
            assert!(i < b.len(), "unclosed template at line {}", line_of(open));
            match b[i] {
                b'\\' => i += 2,
                b'`' => {
                    i += 1;
                    break;
                }
                b'$' if b.get(i + 1) == Some(&b'{') => {
                    let start = i + 2;
                    let mut j = start;
                    let mut depth = 1;
                    while j < b.len() {
                        match b[j] {
                            b'`' => {
                                j = template(src, j + 1, line_of, found);
                                continue;
                            }
                            b'\'' | b'"' => {
                                j = skip_string(b, j);
                                continue;
                            }
                            // Comments and regexes may hold quotes or backticks (#42).
                            b'/' if b.get(j + 1) == Some(&b'/') => {
                                while j < b.len() && b[j] != b'\n' {
                                    j += 1;
                                }
                                continue;
                            }
                            b'/' if b.get(j + 1) == Some(&b'*') => {
                                j = src[j + 2..].find("*/").map_or(b.len(), |k| j + 2 + k + 2);
                                continue;
                            }
                            b'/' if regex_may_start(b, j) => {
                                j = skip_regex(b, j);
                                continue;
                            }
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    exprs.push((line_of(start), src[start..j.min(b.len())].to_string()));
                    i = j + 1;
                }
                c => {
                    text.push(c as char);
                    i += 1;
                }
            }
        }
        if text.contains('<') {
            found.extend(exprs);
        }
        i
    }

    /// #20 review: feed titles reach the page as album names, and any signed-in
    /// person can add a feed, so a raw `${sub.name}` in markup was stored XSS in an
    /// admin's session. Every `${...}` on a markup line of the two scripts must be
    /// escaped (`escapeHtml(`, `pdEsc(`), forced to a number (`Number(`), or one of
    /// the reviewed expressions below, each with its reason. Since #34 the scan covers
    /// every template literal holding markup, on any of its lines. What it does not
    /// catch: string concatenation (`'<b>' + x`); the Content-Security-Policy is the
    /// backstop there.
    #[test]
    fn markup_interpolations_are_escaped() {
        // (expression, why it is safe): each was read where it is built.
        let reviewed_app: &[(&str, &str)] = &[
            ("isSelected ? 'checked' : ''", "fixed literals"),
            (
                "track.album ? ' / ' + escapeHtml(track.album) : ''",
                "escaped inside",
            ),
            ("formatDuration(track.duration)", "digits and colons"),
            ("playlistName", "escapeHtml() where it is built"),
            ("trackCount", "an array length"),
            ("sub.mode === 'latest' ? 'selected' : ''", "fixed literals"),
            (
                "sub.mode === 'all_unplayed' ? 'selected' : ''",
                "fixed literals",
            ),
        ];
        let reviewed_downloads: &[(&str, &str)] = &[
            ("pct", "Math.round of a ratio"),
            ("fid", "Number(feed.id)"),
            ("hasError", "pdEsc() where it is built"),
            ("checkedCell", "pdEsc() or fixed markup with Number()"),
            ("err", "pdEsc() where it is built"),
            ("ep.error_message.length > 60 ? '…' : ''", "fixed literals"),
            (
                "deleteState || `<span class=\"badge badge-${pdEsc(ep.status)} episode-status\">${pdEsc(ep.status)}</span>`",
                "escaped cell, or escaped status",
            ),
            ("sbBadge", "sponsorblockBadge(): fixed markup and numbers"),
            ("error", "pdEsc() where it is built"),
            ("deleteBtn", "fixed markup with Number(ep.id)"),
            ("data.episodes.length", "an array length"),
            ("rows", "joined rows, each checked by this test"),
            ("n", "Number()"),
            ("actions", "fixed markup with fid (a Number)"),
            ("pagination", "fixed markup with a length and Number()"),
        ];
        for (name, src, reviewed) in [
            ("app.js", APP_JS, reviewed_app),
            (
                "podcast_downloads.js",
                PODCAST_DOWNLOADS_JS,
                reviewed_downloads,
            ),
        ] {
            let unsafe_: Vec<String> = markup_interpolations(src)
                .into_iter()
                .filter(|(_, expr)| {
                    !(["escapeHtml(", "pdEsc(", "Number("]
                        .iter()
                        .any(|p| expr.starts_with(p))
                        || reviewed.iter().any(|(r, _)| r == expr)
                        || expr.starts_with("track.is_podcast ? '<button"))
                })
                .map(|(line, expr)| format!("{name}:{line}: `${{{expr}}}`"))
                .collect();
            assert!(
                unsafe_.is_empty(),
                "these go into HTML unescaped; wrap them in escapeHtml()/pdEsc(), or \
                 Number() for a number:\n{}",
                unsafe_.join("\n")
            );
        }
    }

    /// #34: an interpolation on a line with no `<` still lands in markup when its
    /// template literal holds markup elsewhere.
    #[test]
    fn the_scan_finds_an_interpolation_on_a_line_without_markup() {
        let src = "const x = `\n${name}</b>`;";
        assert_eq!(markup_interpolations(src), vec![(2, "name".to_string())]);
        // A template with no markup at all (a URL) is not markup.
        assert!(markup_interpolations("fetch(`/api/x/${id}`);").is_empty());
        // A nested template is judged on its own text.
        let nested = "el.innerHTML = `<b>${ok ? `${a}` : ''}</b>`;";
        assert_eq!(
            markup_interpolations(nested),
            vec![(1, "ok ? `${a}` : ''".to_string())]
        );
    }

    /// #34: quoted strings, block comments and regex literals outside a template
    /// may hold a backtick or quote; the scan must not lose its place.
    #[test]
    fn the_scan_survives_strings_comments_and_regexes() {
        // Three stray backticks: an odd count, so a scan that misreads them is off.
        let src = "const r = /`/g; const s = '`'; /* ` */ \
                   const q = x.replace(/'/g, '&#39;'); el.innerHTML = `<b>${x}</b>`;";
        assert_eq!(markup_interpolations(src), vec![(1, "x".to_string())]);
        // A regex after an arrow or `return` is still a regex (#34 review).
        assert_eq!(
            markup_interpolations("xs.filter(s => /'/.test(s)); el.innerHTML = `<b>${a}</b>`;"),
            vec![(1, "a".to_string())]
        );
        assert_eq!(
            markup_interpolations("function f() { return /\"/; } el.innerHTML = `<b>${b}</b>`;"),
            vec![(1, "b".to_string())]
        );
        // Division is not a regex.
        assert_eq!(
            markup_interpolations("const h = a / b; el.innerHTML = `<i>${y}</i>`; // `"),
            vec![(1, "y".to_string())]
        );
    }

    /// #34: the scan still sees the real scripts' markup (71 interpolations when
    /// this was written); a scan that lost its place would find far fewer.
    #[test]
    fn the_scan_still_sees_the_real_scripts() {
        let n =
            markup_interpolations(APP_JS).len() + markup_interpolations(PODCAST_DOWNLOADS_JS).len();
        assert!(n >= 65, "only {n} interpolations found");
    }

    /// #42: a regex inside `${...}` may hold a quote or a backtick; the scan skips
    /// it rather than losing its place.
    #[test]
    fn the_scan_skips_a_regex_inside_an_interpolation() {
        assert_eq!(
            markup_interpolations(r#"el.innerHTML = `<b>${s.replace(/"/g, '&quot;')}</b>`;"#),
            vec![(1, r#"s.replace(/"/g, '&quot;')"#.to_string())]
        );
    }

    /// #42: a comment inside `${...}` may hold a quote; the scan skips it.
    #[test]
    fn the_scan_skips_a_comment_inside_an_interpolation() {
        assert_eq!(
            markup_interpolations("el.innerHTML = `<b>${x /* it's */}</b>`;"),
            vec![(1, "x /* it's */".to_string())]
        );
        assert_eq!(
            markup_interpolations("el.innerHTML = `<b>${x // a ` tick\n}</b>`;"),
            vec![(1, "x // a ` tick\n".to_string())]
        );
    }

    /// #42 review: the mixer status loader looked up `pm-run-log` and `pm-run-status`,
    /// which the page never had, and read `data.log` where the reply says `last_log`,
    /// so its log branch never ran. Every element it touches must exist.
    #[test]
    fn the_mixer_status_loader_uses_only_real_elements() {
        let body = js_body("async function loadPodcastMixerStatus() {");
        for (i, _) in body.match_indices("getElementById('") {
            let id = body[i + 16..].split('\'').next().unwrap();
            assert!(
                INDEX_HTML.contains(&format!("id=\"{id}\"")),
                "no element {id}"
            );
        }
        assert!(!body.contains("data.log"), "the reply has no log field");
    }

    fn js_body<'a>(start: &str) -> &'a str {
        APP_JS
            .split(start)
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap_or_else(|| panic!("{start} is defined"))
    }

    /// #42: bad input answers `{"errors": [...]}`, other failures `{"error": ...}`; the
    /// page reads both through `errorText`, so a validation message reaches the screen.
    #[test]
    fn error_messages_read_both_shapes() {
        let helper = js_body("function errorText(body, fallback) {");
        let rest = APP_JS.replace(helper, "");
        for (name, code) in [
            ("app.js", rest.as_str()),
            ("podcast_downloads.js", PODCAST_DOWNLOADS_JS),
        ] {
            assert!(!code.contains(".error ||"), "{name} reads only `error`");
        }
        let fetch = PODCAST_DOWNLOADS_JS
            .split("async function pdApiFetch(")
            .nth(1)
            .and_then(|rest| rest.split("\n}\n").next())
            .unwrap();
        assert!(fetch.contains("errorText("), "{fetch}");
    }

    /// #42: `app.js` looked up `pm-mark-played-btn`, which the page never had. Every
    /// element it looks up exists on the page or in markup the scripts build.
    #[test]
    fn every_element_the_page_script_looks_up_exists() {
        // #48: every quoting of the id, in both page scripts.
        for js in [APP_JS, PODCAST_DOWNLOADS_JS] {
            for quote in ['\'', '"', '`'] {
                let open = format!("getElementById({quote}");
                for (i, _) in js.match_indices(&open) {
                    let rest = &js[i + open.len()..];
                    let id = rest.split(quote).next().unwrap();
                    // Built at run time (`${..}` or `'prefix-' + n`): not checkable here.
                    let after = rest[id.len() + 1..].trim_start();
                    if id.contains("${") || after.starts_with('+') {
                        continue;
                    }
                    let markup = format!("id=\"{id}\"");
                    assert!(
                        INDEX_HTML.contains(&markup)
                            || APP_JS.contains(&markup)
                            || PODCAST_DOWNLOADS_JS.contains(&markup),
                        "no element {id}"
                    );
                }
            }
        }
    }

    /// The failed-reply checks of `js` (`if (!response.ok)`, `!resp.ok`, `!res.ok`;
    /// a brace block, or a one-line statement up to its `;`) whose body reads the
    /// reply in a way a body that is not JSON (a proxy's HTML 502) breaks:
    /// `.json()` without `.catch(`, or `.text()` not passed through `errorText` (#48).
    fn unsafe_failed_reply_reads(js: &str) -> Vec<String> {
        let mut found = Vec::new();
        for var in ["response", "resp", "res"] {
            let check = format!("if (!{var}.ok)");
            for (i, _) in js.match_indices(&check) {
                let rest = js[i + check.len()..].trim_start();
                let body = if rest.starts_with('{') {
                    let mut depth = 0;
                    let mut end = rest.len();
                    for (j, c) in rest.char_indices() {
                        match c {
                            '{' => depth += 1,
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    end = j + 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    &rest[..end]
                } else {
                    &rest[..rest.find(';').map_or(rest.len(), |n| n + 1)]
                };
                let json = format!("{var}.json()");
                let bare_json = body
                    .match_indices(&json)
                    .any(|(k, m)| !body[k + m.len()..].starts_with(".catch("));
                let raw_text =
                    body.contains(&format!("{var}.text()")) && !body.contains("errorText(");
                if bare_json || raw_text {
                    found.push(body.to_string());
                }
            }
        }
        found
    }

    /// #48: a failed reply that is not JSON shows the fallback message, never a
    /// SyntaxError or raw HTML.
    #[test]
    fn failed_replies_survive_a_body_that_is_not_json() {
        assert_eq!(
            unsafe_failed_reply_reads("if (!response.ok) { const e = await response.json(); }")
                .len(),
            1
        );
        assert!(unsafe_failed_reply_reads(
            "if (!response.ok) throw new Error(await hideErrorMessage(response, 'x'));"
        )
        .is_empty());
        assert!(unsafe_failed_reply_reads(
            "if (!response.ok) { const e = await response.json().catch(() => ({})); }"
        )
        .is_empty());
        // #48 review: the one-line form, other variable names.
        assert_eq!(
            unsafe_failed_reply_reads(
                "if (!response.ok) throw new Error((await response.json()).error);"
            )
            .len(),
            1
        );
        assert_eq!(
            unsafe_failed_reply_reads("if (!resp.ok) { const t = await resp.text(); }").len(),
            1
        );
        assert_eq!(
            unsafe_failed_reply_reads("if (!res.ok) throw new Error(await res.text());").len(),
            1
        );
        for js in [APP_JS, PODCAST_DOWNLOADS_JS] {
            let found = unsafe_failed_reply_reads(js);
            assert!(found.is_empty(), "{found:#?}");
        }
    }

    /// #42: "Last run" is the selected mix's time, shown in local time.
    #[test]
    fn the_status_loader_asks_for_the_active_mix() {
        let body = js_body("async function loadPodcastMixerStatus() {");
        assert!(body.contains("mix_id="), "{body}");
        assert!(body.contains("activeMixId"), "{body}");
        assert!(body.contains("formatLastRun("), "{body}");
    }

    /// #42 final review: a status reply for a mix that is no longer selected (a quick
    /// switch, or a slow reply) is dropped, and a failed load clears the line, so one
    /// mix's time never shows under another.
    #[test]
    fn the_status_loader_drops_a_reply_for_another_mix() {
        let body = js_body("async function loadPodcastMixerStatus() {");
        assert!(body.contains("const asked = activeMixId;"), "{body}");
        assert!(
            body.contains("if (activeMixId !== asked) return;"),
            "{body}"
        );
        let failure = body.split("} catch (err) {").nth(1).expect("a catch");
        assert!(
            failure.contains("textContent"),
            "a failure clears the line: {failure}"
        );
    }

    /// #42 final review: the status loads only once the mixes are known (through
    /// `renderMixSelector`) or after a run; a call at script load ran before
    /// `activeMixId` existed and threw.
    #[test]
    fn the_status_loads_only_after_the_mixes() {
        let calls = APP_JS.matches("loadPodcastMixerStatus();").count();
        let known = js_body("function renderMixSelector() {")
            .matches("loadPodcastMixerStatus();")
            .count()
            + js_body("async function runPodcastMixer() {")
                .matches("loadPodcastMixerStatus();")
                .count();
        assert_eq!(
            calls, known,
            "a status load outside renderMixSelector or a run"
        );
    }

    /// #42: whenever the selected mix changes, the "Last run" line follows it, so one
    /// mix's time never shows under another. Every change of `activeMixId` reaches
    /// `renderMixSelector` (directly or through `loadMixes`), which reloads the line.
    #[test]
    fn switching_mixes_refreshes_the_last_run_line() {
        assert!(js_body("function renderMixSelector() {").contains("loadPodcastMixerStatus()"));
        assert!(js_body("async function loadMixes() {").contains("renderMixSelector()"));
        let sites: Vec<usize> = APP_JS
            .match_indices("activeMixId = ")
            .map(|(i, _)| i)
            .collect();
        assert!(sites.len() >= 4, "{sites:?}");
        for i in sites {
            let after: String = APP_JS[i..].lines().take(4).collect::<Vec<_>>().join("\n");
            assert!(
                after.contains("renderMixSelector()") || after.contains("loadMixes()"),
                "a mix change that does not refresh: {after}"
            );
        }
    }

    #[test]
    #[should_panic(expected = "unclosed template")]
    fn the_scan_refuses_an_unclosed_template() {
        markup_interpolations("el.innerHTML = `<b>${x}</b>;");
    }

    #[test]
    fn the_scan_finds_a_raw_interpolation() {
        let found = markup_interpolations("row.innerHTML = `<span>${sub.name}</span>`;");
        assert_eq!(found, vec![(1, "sub.name".to_string())]);
    }

    /// escapeHtml output goes inside quoted attributes (`value="..."`), so it
    /// must escape quotes; a textContent/innerHTML round trip does not.
    #[test]
    fn escape_html_escapes_quotes() {
        let body = APP_JS
            .split("function escapeHtml(text) {")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .expect("escapeHtml is defined");
        assert!(body.contains("if (!text) return '';"));
        assert!(body.contains(r#".replace(/"/g, '&quot;')"#));
        assert!(body.contains(r#".replace(/'/g, '&#39;')"#));
        assert!(body.contains(r#".replace(/</g, '&lt;')"#));
        assert!(body.contains(r#".replace(/&/g, '&amp;')"#));
        assert!(!body.contains("innerHTML"));
    }

    /// Artwork URLs come from feeds and directories; only http(s) reaches `img.src`.
    #[test]
    fn artwork_urls_are_http_only() {
        assert!(PODCAST_DOWNLOADS_JS.contains("function pdSafeHttpUrl(url)"));
        assert!(!PODCAST_DOWNLOADS_JS.contains("img.src = r.artwork_url"));
        assert_eq!(
            PODCAST_DOWNLOADS_JS
                .matches("const artwork = pdSafeHttpUrl(r.artwork_url);")
                .count(),
            2
        );
    }

    /// #20: a person hides an episode from their own mixes from the track list,
    /// and brings it back from the hidden list in the settings panel.
    #[test]
    fn episodes_can_be_hidden_and_unhidden() {
        assert!(INDEX_HTML.contains(r#"id="hidden-episodes-list""#));
        assert!(INDEX_HTML.contains("takes effect on the next Update"));
        assert!(APP_JS.contains(r#"class="btn-ghost btn-sm pm-hide-btn""#));
        assert!(APP_JS.contains("track.is_podcast ? '<button"));
        assert!(APP_JS.contains("/api/episode-hides/${encodeURIComponent(id)}"));
        assert!(APP_JS.contains("{ method: 'PUT' }"));
        assert!(APP_JS.contains("{ method: 'DELETE' }"));
        assert!(APP_JS.contains("btn.textContent = 'Unhide'"));
        // The hidden list names each episode from the response; no title cache.
        assert!(APP_JS.contains("hidden.forEach(({ song_id, title })"));
        assert!(!APP_JS.contains("episodeTitles"));
        // Hide gives feedback: a disabled "Hidden" button, or the error.
        assert!(APP_JS.contains("btn.textContent = 'Hidden'"));
        assert!(APP_JS.contains("btn.disabled = true"));
        assert!(APP_JS.contains("alert('Failed to hide episode: ' + err.message)"));
        assert!(APP_JS.contains("alert('Failed to unhide episode: ' + err.message)"));
    }
}
