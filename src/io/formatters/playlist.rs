//! Playlist formatting functions

use serde_json::Value;

use crate::io::common::{extract_artist_names, format_number};

/// Render a playlist export payload as an extended M3U playlist.
///
/// Expected payload shape:
/// `{ "name": "...", "tracks": [{ "name": "...", "artists": ["..."], "duration_ms": 1234, "uri": "spotify:track:..." }] }`
pub fn render_m3u(payload: &Value) -> String {
    let mut output = String::from("#EXTM3U\n");

    if let Some(name) = payload.get("name").and_then(Value::as_str) {
        let name = sanitize_m3u_text(name);
        if !name.is_empty() {
            output.push_str(&format!("#PLAYLIST:{}\n", name));
        }
    }

    let tracks = payload
        .get("tracks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();

    for track in tracks {
        let Some(uri) = track.get("uri").and_then(Value::as_str) else {
            continue;
        };

        let title = track
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Unknown");
        let artists = track
            .get("artists")
            .and_then(Value::as_array)
            .map(|artists| {
                artists
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let label = if artists.is_empty() {
            sanitize_m3u_text(title)
        } else {
            sanitize_m3u_text(&format!("{} - {}", artists, title))
        };

        let duration_secs = track
            .get("duration_ms")
            .and_then(Value::as_u64)
            .map_or(-1, |ms| (ms / 1000) as i64);

        output.push_str(&format!("#EXTINF:{},{}\n", duration_secs, label));
        output.push_str(uri);
        output.push('\n');
    }

    output
}

/// Print a playlist export payload as an M3U playlist (no extra decoration).
pub fn format_playlist_export(payload: &Value) {
    print!("{}", render_m3u(payload));
}

/// Keep M3U directives on one line and trim surrounding whitespace.
fn sanitize_m3u_text(value: &str) -> String {
    value.replace(['\r', '\n'], " ").trim().to_string()
}

pub fn format_playlists(items: &[Value]) {
    println!("Your Playlists:");
    for (i, item) in items.iter().enumerate() {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown");
        let tracks = item
            .get("tracks")
            .and_then(|t| t.get("total"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let owner = item
            .get("owner")
            .and_then(|o| o.get("display_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown");

        println!("  {}. {} ({} tracks) - {}", i + 1, name, tracks, owner);
    }
}

pub fn format_playlist_detail(payload: &Value) {
    let name = payload
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");
    let owner = payload
        .get("owner")
        .and_then(|o| o.get("display_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("Unknown");
    let description = payload
        .get("description")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let total = payload
        .get("tracks")
        .and_then(|t| t.get("total"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let followers = payload
        .get("followers")
        .and_then(|f| f.get("total"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    println!("{}", name);
    println!(
        "  by {} | {} tracks | {} followers",
        owner,
        total,
        format_number(followers)
    );
    if let Some(desc) = description {
        println!("  {}", desc);
    }

    // Show first few tracks if available
    if let Some(tracks) = payload
        .get("tracks")
        .and_then(|t| t.get("items"))
        .and_then(|i| i.as_array())
        && !tracks.is_empty()
    {
        println!("\nTracks:");
        for (i, item) in tracks.iter().take(10).enumerate() {
            if let Some(track) = item.get("track") {
                let track_name = track
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown");
                let artists = extract_artist_names(track);
                println!("  {}. {} - {}", i + 1, track_name, artists);
            }
        }
        if tracks.len() > 10 {
            println!("  ... and {} more", total as usize - 10);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_playlists_with_items() {
        let items = vec![
            json!({
                "name": "My Playlist",
                "tracks": { "total": 50 },
                "owner": { "display_name": "user123" }
            }),
            json!({
                "name": "Another Playlist",
                "tracks": { "total": 100 },
                "owner": { "display_name": "user456" }
            }),
        ];
        format_playlists(&items);
    }

    #[test]
    fn format_playlists_empty() {
        let items: Vec<Value> = vec![];
        format_playlists(&items);
    }

    #[test]
    fn format_playlists_minimal_data() {
        let items = vec![json!({})];
        format_playlists(&items);
    }

    #[test]
    fn format_playlist_detail_full() {
        let payload = json!({
            "name": "Test Playlist",
            "owner": { "display_name": "Test User" },
            "description": "A great playlist for testing",
            "tracks": {
                "total": 25,
                "items": [
                    { "track": { "name": "Track 1", "artists": [{ "name": "Artist 1" }] } },
                    { "track": { "name": "Track 2", "artists": [{ "name": "Artist 2" }] } }
                ]
            },
            "followers": { "total": 5000 }
        });
        format_playlist_detail(&payload);
    }

    #[test]
    fn format_playlist_detail_minimal() {
        let payload = json!({});
        format_playlist_detail(&payload);
    }

    #[test]
    fn format_playlist_detail_empty_description() {
        let payload = json!({
            "name": "Playlist",
            "description": "",
            "owner": { "display_name": "User" }
        });
        format_playlist_detail(&payload);
    }

    #[test]
    fn format_playlist_detail_many_tracks() {
        let tracks: Vec<Value> = (0..15)
            .map(|i| json!({ "track": { "name": format!("Track {}", i), "artists": [{ "name": "Artist" }] } }))
            .collect();
        let payload = json!({
            "name": "Big Playlist",
            "owner": { "display_name": "User" },
            "tracks": { "total": 100, "items": tracks },
            "followers": { "total": 1000000 }
        });
        format_playlist_detail(&payload);
    }

    #[test]
    fn format_playlist_detail_no_tracks() {
        let payload = json!({
            "name": "Empty Playlist",
            "owner": { "display_name": "User" },
            "tracks": { "total": 0, "items": [] }
        });
        format_playlist_detail(&payload);
    }

    #[test]
    fn render_m3u_full_playlist() {
        let payload = json!({
            "name": "Road Trip",
            "tracks": [
                {
                    "name": "Song One",
                    "artists": ["Artist A", "Artist B"],
                    "duration_ms": 215000,
                    "uri": "spotify:track:abc"
                },
                {
                    "name": "Song Two",
                    "artists": ["Artist C"],
                    "duration_ms": 61000,
                    "uri": "spotify:track:def"
                }
            ]
        });

        assert_eq!(
            render_m3u(&payload),
            "#EXTM3U\n#PLAYLIST:Road Trip\n\
             #EXTINF:215,Artist A, Artist B - Song One\nspotify:track:abc\n\
             #EXTINF:61,Artist C - Song Two\nspotify:track:def\n"
        );
    }

    #[test]
    fn render_m3u_empty_playlist() {
        let payload = json!({ "name": "Empty", "tracks": [] });
        assert_eq!(render_m3u(&payload), "#EXTM3U\n#PLAYLIST:Empty\n");
    }

    #[test]
    fn render_m3u_missing_duration_uses_minus_one() {
        let payload = json!({
            "name": "P",
            "tracks": [{ "name": "Local", "artists": [], "uri": "spotify:local:a:b:c:1" }]
        });
        assert!(render_m3u(&payload).contains("#EXTINF:-1,Local\n"));
    }

    #[test]
    fn render_m3u_skips_tracks_without_uri() {
        let payload = json!({
            "name": "P",
            "tracks": [{ "name": "Gone", "artists": ["A"], "duration_ms": 1000 }]
        });
        assert_eq!(render_m3u(&payload), "#EXTM3U\n#PLAYLIST:P\n");
    }

    #[test]
    fn render_m3u_sanitizes_newlines() {
        let payload = json!({
            "name": "Line\nBreak",
            "tracks": [{
                "name": "Na\nme",
                "artists": ["Art\nist"],
                "duration_ms": 1000,
                "uri": "spotify:track:x"
            }]
        });
        assert_eq!(
            render_m3u(&payload),
            "#EXTM3U\n#PLAYLIST:Line Break\n#EXTINF:1,Art ist - Na me\nspotify:track:x\n"
        );
    }

    #[test]
    fn render_m3u_without_name_or_tracks() {
        assert_eq!(render_m3u(&json!({})), "#EXTM3U\n");
    }
}
