//! Interlude's SQL never names one of Resonance's music tables (#33): before the two products
//! get separate databases, Interlude must already work without them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const SQL_KEYWORDS: [&str; 4] = ["from", "join", "into", "update"];

/// Every table Resonance's migrations 001 to 042 create whose name does not start with
/// `podcast_`, as they stood when the products split (Resonance #33). Interlude's own
/// migrations no longer create them, so the list is written down here.
const MUSIC_TABLES: [&str; 27] = [
    "concierge_conversations",
    "concierge_draft_tracks",
    "concierge_drafts",
    "concierge_messages",
    "concierge_pending_actions",
    "daemon_heartbeat",
    "embed_run_metrics",
    "expedition_tracks",
    "expeditions",
    "library_sync_state",
    "map_artist_links",
    "map_artists",
    "map_labels",
    "map_layouts",
    "navidrome_albums",
    "navidrome_artists",
    "navidrome_tracks",
    "playlist_provenance",
    "playlist_provenance_seeds",
    "playlist_provenance_tracks",
    "playlist_templates",
    "scrobbles",
    "sync_checkpoints",
    "track_audio_tags",
    "track_embedding_failures",
    "track_embeddings",
    "track_map_positions",
];

fn music_tables() -> BTreeSet<String> {
    MUSIC_TABLES.iter().map(|t| t.to_string()).collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "(),\";".contains(c))
        .filter(|w| !w.is_empty())
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Each `KEYWORD table` pair in the production part of `source` whose table is in
/// `tables`. The production part ends at the inline test module (a `#[cfg(test)]` line
/// followed by `mod name {`); a one-line `#[cfg(test)] mod x;` does not end it. Comment
/// lines are skipped.
fn offending_pairs(source: &str, tables: &BTreeSet<String>) -> Vec<(String, String)> {
    let lines: Vec<&str> = source.lines().collect();
    let end = (0..lines.len())
        .find(|&i| {
            let next = lines.get(i + 1).map(|l| l.trim()).unwrap_or("");
            lines[i].trim() == "#[cfg(test)]" && next.starts_with("mod ") && next.ends_with('{')
        })
        .unwrap_or(lines.len());
    let code: String = lines[..end]
        .iter()
        .filter(|l| !l.trim_start().starts_with("//"))
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let words: Vec<String> = words(&code).map(str::to_lowercase).collect();
    words
        .windows(2)
        .filter(|w| SQL_KEYWORDS.contains(&w[0].as_str()) && tables.contains(&w[1]))
        .map(|w| (w[0].clone(), w[1].clone()))
        .collect()
}

#[test]
fn interlude_sql_never_names_a_music_table() {
    let tables = music_tables();

    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);
    let mut offences = Vec::new();
    for file in files.iter().filter(|f| !f.ends_with("no_music_tables.rs")) {
        let source = std::fs::read_to_string(file).unwrap();
        for (keyword, table) in offending_pairs(&source, &tables) {
            offences.push(format!("{}: {keyword} {table}", file.display()));
        }
    }
    assert!(
        offences.is_empty(),
        "Interlude SQL names Resonance music tables:\n{}",
        offences.join("\n")
    );
}

#[test]
fn a_cfg_test_line_near_the_top_does_not_hide_the_rest_of_the_file() {
    let tables = BTreeSet::from(["navidrome_tracks".to_string()]);
    let source = "#[cfg(test)]\nmod db_tests;\n\nconst Q: &str = \"SELECT id FROM navidrome_tracks\";\n\n#[cfg(test)]\nmod tests {\n    const T: &str = \"SELECT 1 FROM navidrome_tracks\";\n}\n";
    assert_eq!(
        offending_pairs(source, &tables),
        vec![("from".to_string(), "navidrome_tracks".to_string())]
    );
}
