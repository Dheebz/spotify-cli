use crate::endpoints::playlists::{
    add_items_to_playlist, change_playlist_details, create_playlist, follow_playlist,
    get_current_user_playlists, get_playlist, get_playlist_cover_image, get_playlist_items,
    get_users_playlists, remove_items_from_playlist, unfollow_playlist, update_playlist_items,
};
use crate::endpoints::user::get_current_user;
use crate::io::output::{ErrorKind, PayloadKind, Response};
use crate::storage::pins::{PinStore, ResourceType};
use std::collections::HashSet;
use std::path::Path;

use super::{extract_id, now_playing, with_client};

/// Resolve a playlist identifier to a Spotify ID
/// Accepts: ID, URL, or pin alias
fn resolve_playlist_id(input: &str) -> Result<String, Response> {
    if let Ok(store) = PinStore::new()
        && let Some(pin) = store.find_by_alias(input)
        && pin.resource_type == ResourceType::Playlist
    {
        return Ok(pin.id.clone());
    }
    Ok(extract_id(input))
}

/// Resolve a playlist identifier to a Spotify ID (async version with name lookup)
/// Accepts: ID, URL, pin alias, or playlist name
async fn resolve_playlist_id_async(
    client: &crate::http::api::SpotifyApi,
    input: &str,
) -> Result<String, Response> {
    // First try pin alias
    if let Ok(store) = PinStore::new()
        && let Some(pin) = store.find_by_alias(input)
        && pin.resource_type == ResourceType::Playlist
    {
        return Ok(pin.id.clone());
    }

    // Check if it looks like a valid ID or URL (no spaces, valid base62 chars)
    let extracted = extract_id(input);
    if !input.contains(' ') && extracted.chars().all(|c| c.is_alphanumeric()) {
        return Ok(extracted);
    }

    // Otherwise, search user's playlists by name
    let mut offset = 0u32;
    let limit = 50u8;
    let search_name = input.to_lowercase();

    loop {
        match get_current_user_playlists::get_current_user_playlists(
            client,
            Some(limit),
            Some(offset),
        )
        .await
        {
            Ok(Some(page)) => {
                if let Some(items) = page.get("items").and_then(|i| i.as_array()) {
                    // Look for exact match first, then partial match
                    for playlist in items {
                        if let Some(name) = playlist.get("name").and_then(|n| n.as_str())
                            && name.to_lowercase() == search_name
                            && let Some(id) = playlist.get("id").and_then(|i| i.as_str())
                        {
                            return Ok(id.to_string());
                        }
                    }

                    // Check if there are more pages
                    let total = page.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
                    offset += limit as u32;
                    if offset >= total as u32 || items.is_empty() {
                        break;
                    }
                } else {
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return Err(Response::from_http_error(&e, "Failed to search playlists")),
        }
    }

    Err(Response::err(
        404,
        format!(
            "Playlist '{}' not found. Use playlist ID, URL, or exact name.",
            input
        ),
        ErrorKind::NotFound,
    ))
}

pub async fn playlist_list(limit: u8, offset: u32) -> Response {
    with_client(|client| async move {
        match get_current_user_playlists::get_current_user_playlists(
            &client,
            Some(limit),
            Some(offset),
        )
        .await
        {
            Ok(Some(payload)) => Response::success_with_payload(200, "Your playlists", payload),
            Ok(None) => Response::success_with_payload(
                200,
                "No playlists",
                serde_json::json!({ "items": [] }),
            ),
            Err(e) => Response::from_http_error(&e, "Failed to get playlists"),
        }
    })
    .await
}

pub async fn playlist_get(playlist: &str) -> Response {
    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };

    with_client(|client| async move {
        match get_playlist::get_playlist(&client, &playlist_id).await {
            Ok(Some(payload)) => Response::success_with_payload(200, "Playlist details", payload),
            Ok(None) => Response::err(404, "Playlist not found", ErrorKind::NotFound),
            Err(e) => Response::from_http_error(&e, "Failed to get playlist"),
        }
    })
    .await
}

/// Export a playlist as an extended M3U playlist.
///
/// With `all`, exports every playlist in the user's library to `output_dir`.
pub async fn playlist_export(
    playlist: Option<&str>,
    all: bool,
    output: Option<&str>,
    output_dir: Option<&str>,
) -> Response {
    if all {
        let Some(output_dir) = output_dir else {
            return Response::err(
                400,
                "--output-dir is required when exporting all playlists",
                ErrorKind::Validation,
            );
        };
        return playlist_export_all(output_dir).await;
    }

    if output_dir.is_some() {
        return Response::err(
            400,
            "--output-dir can only be used with --all",
            ErrorKind::Validation,
        );
    }

    let Some(playlist) = playlist else {
        return Response::err(
            400,
            "Provide a playlist or use --all",
            ErrorKind::Validation,
        );
    };

    playlist_export_one(playlist, output).await
}

/// Export a single playlist to stdout or a file.
async fn playlist_export_one(playlist: &str, output: Option<&str>) -> Response {
    let playlist_input = playlist.to_string();
    let output_path = output.map(str::to_string);

    with_client(|client| async move {
        let playlist_id = match resolve_playlist_id_async(&client, &playlist_input).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        let payload = match fetch_playlist_export(&client, &playlist_id, None).await {
            Ok(payload) => payload,
            Err(e) => return e,
        };

        let track_count = exported_track_count(&payload);

        if let Some(path) = output_path {
            return write_export_file(Path::new(&path), &payload, track_count);
        }

        Response::success_typed(
            200,
            "Exported playlist",
            PayloadKind::PlaylistExport,
            payload,
        )
    })
    .await
}

/// Export every playlist in the user's library to a directory.
async fn playlist_export_all(output_dir: &str) -> Response {
    let output_dir = output_dir.to_string();

    with_client(|client| async move {
        let dir = Path::new(&output_dir);
        if let Err(e) = std::fs::create_dir_all(dir) {
            return Response::err_with_details(
                500,
                format!("Failed to create '{}'", dir.display()),
                ErrorKind::Storage,
                e.to_string(),
            );
        }

        let mut exported: Vec<serde_json::Value> = Vec::new();
        let mut failed: Vec<serde_json::Value> = Vec::new();
        let mut used_names: HashSet<String> = HashSet::new();
        let mut offset = 0u32;
        let limit = 50u8;

        loop {
            match get_current_user_playlists::get_current_user_playlists(
                &client,
                Some(limit),
                Some(offset),
            )
            .await
            {
                Ok(Some(page)) => match page.get("items").and_then(|i| i.as_array()) {
                    Some(items) if !items.is_empty() => {
                        for item in items {
                            let Some(id) = item.get("id").and_then(|i| i.as_str()) else {
                                continue;
                            };
                            let name = item
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or("Playlist");

                            match fetch_playlist_export(&client, id, Some(name)).await {
                                Ok(payload) => {
                                    let file_name =
                                        unique_export_filename(name, id, &mut used_names);
                                    let path = dir.join(&file_name);
                                    let content = crate::io::formatters::render_m3u(&payload);

                                    match std::fs::write(&path, content) {
                                        Ok(()) => exported.push(serde_json::json!({
                                            "id": id,
                                            "name": name,
                                            "path": path.display().to_string(),
                                            "track_count": exported_track_count(&payload),
                                        })),
                                        Err(e) => failed.push(serde_json::json!({
                                            "id": id,
                                            "name": name,
                                            "error": e.to_string(),
                                        })),
                                    }
                                }
                                Err(e) => failed.push(serde_json::json!({
                                    "id": id,
                                    "name": name,
                                    "error": e.message,
                                })),
                            }
                        }

                        let total = page.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
                        offset += limit as u32;
                        if offset >= total as u32 {
                            break;
                        }
                    }
                    _ => break,
                },
                Ok(None) => break,
                Err(e) => return Response::from_http_error(&e, "Failed to list playlists"),
            }
        }

        let succeeded = exported.len();
        let failed_count = failed.len();
        let total = succeeded + failed_count;

        if total > 0 && succeeded == 0 {
            let details = failed
                .iter()
                .filter_map(|failure| {
                    let name = failure.get("name")?.as_str()?;
                    let error = failure.get("error")?.as_str()?;
                    Some(format!("{}: {}", name, error))
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Response::err_with_details(
                500,
                format!("Failed to export {} playlist(s)", failed_count),
                ErrorKind::Api,
                details,
            );
        }

        let message = if failed_count == 0 {
            format!("Exported {} playlist(s) to {}", succeeded, dir.display())
        } else {
            format!(
                "Exported {} of {} playlist(s) to {} ({} failed)",
                succeeded,
                total,
                dir.display(),
                failed_count
            )
        };

        Response::success_with_payload(
            200,
            message,
            serde_json::json!({
                "output_dir": dir.display().to_string(),
                "exported": exported,
                "failed": failed,
            }),
        )
    })
    .await
}

/// Fetch a playlist's name (unless known) and tracks, building an export payload.
async fn fetch_playlist_export(
    client: &crate::http::api::SpotifyApi,
    playlist_id: &str,
    playlist_name: Option<&str>,
) -> Result<serde_json::Value, Response> {
    let playlist_name = match playlist_name {
        Some(name) => name.to_string(),
        None => match get_playlist::get_playlist(client, playlist_id).await {
            Ok(Some(payload)) => payload
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("Playlist")
                .to_string(),
            Ok(None) => {
                return Err(Response::err(
                    404,
                    "Playlist not found",
                    ErrorKind::NotFound,
                ));
            }
            Err(e) => return Err(Response::from_http_error(&e, "Failed to get playlist")),
        },
    };

    // Fetch all tracks with pagination
    let mut tracks: Vec<serde_json::Value> = Vec::new();
    let mut offset = 0u32;
    let limit = 50u8;

    loop {
        match get_playlist_items::get_playlist_items_current(
            client,
            playlist_id,
            Some(limit),
            Some(offset),
        )
        .await
        {
            Ok(Some(page)) => match page.get("items").and_then(|i| i.as_array()) {
                Some(items) if !items.is_empty() => {
                    for item in items {
                        let Some(track) = playlist_item_track(item) else {
                            continue;
                        };
                        let Some(uri) = track.get("uri").and_then(|u| u.as_str()) else {
                            continue;
                        };
                        let artists: Vec<&str> = track
                            .get("artists")
                            .and_then(|a| a.as_array())
                            .map(|artists| {
                                artists
                                    .iter()
                                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                                    .collect()
                            })
                            .unwrap_or_default();

                        tracks.push(serde_json::json!({
                            "name": track
                                .get("name")
                                .and_then(|n| n.as_str())
                                .unwrap_or("Unknown"),
                            "artists": artists,
                            "duration_ms": track
                                .get("duration_ms")
                                .and_then(|d| d.as_u64()),
                            "uri": uri,
                        }));
                    }

                    let total = page.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
                    offset += limit as u32;
                    if offset >= total as u32 {
                        break;
                    }
                }
                _ => break,
            },
            Ok(None) => break,
            Err(e) => {
                return Err(Response::from_http_error(
                    &e,
                    "Failed to fetch playlist tracks",
                ));
            }
        }
    }

    let track_count = tracks.len();
    Ok(serde_json::json!({
        "name": playlist_name,
        "track_count": track_count,
        "tracks": tracks,
    }))
}

/// Find the track or episode object inside a playlist item.
///
/// Spotify renamed `track` to `item` in February 2026. Accept both so cached
/// responses and older fixtures keep working.
fn playlist_item_track(item: &serde_json::Value) -> Option<&serde_json::Value> {
    item.get("item")
        .filter(|value| !value.is_null())
        .or_else(|| item.get("track").filter(|value| !value.is_null()))
}

/// Write an export payload as an M3U file.
fn write_export_file(path: &Path, payload: &serde_json::Value, track_count: u64) -> Response {
    let content = crate::io::formatters::render_m3u(payload);
    if let Err(e) = std::fs::write(path, content) {
        return Response::err_with_details(
            500,
            format!("Failed to write '{}'", path.display()),
            ErrorKind::Storage,
            e.to_string(),
        );
    }

    Response::success_with_payload(
        200,
        format!("Exported {} track(s) to {}", track_count, path.display()),
        serde_json::json!({ "path": path.display().to_string(), "track_count": track_count }),
    )
}

/// Track count from an export payload.
fn exported_track_count(payload: &serde_json::Value) -> u64 {
    payload
        .get("track_count")
        .and_then(|count| count.as_u64())
        .unwrap_or(0)
}

/// Build a filesystem-safe M3U filename, disambiguating duplicates with the playlist ID.
fn unique_export_filename(name: &str, id: &str, used: &mut HashSet<String>) -> String {
    let base = sanitize_filename(name);
    let base = if base.is_empty() {
        sanitize_filename(id)
    } else {
        base
    };

    let candidate = format!("{}.m3u", base);
    if used.insert(candidate.clone()) {
        return candidate;
    }

    let candidate = format!("{} ({}).m3u", base, id);
    used.insert(candidate.clone());
    candidate
}

/// Keep only characters that are safe in filenames across common platforms.
fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .chars()
        .take(100)
        .collect::<String>()
        .trim()
        .to_string()
}

pub async fn playlist_create(name: &str, description: Option<&str>, public: bool) -> Response {
    let name = name.to_string();
    let description = description.map(|s| s.to_string());

    with_client(|client| async move {
        let user_id = match get_current_user::get_current_user(&client).await {
            Ok(Some(user)) => match user.get("id").and_then(|v| v.as_str()) {
                Some(id) => id.to_string(),
                None => return Response::err(500, "Could not get user ID", ErrorKind::Api),
            },
            Ok(None) => return Response::err(500, "Could not get user info", ErrorKind::Api),
            Err(e) => return Response::from_http_error(&e, "Failed to get user info"),
        };

        match create_playlist::create_playlist(
            &client,
            &user_id,
            &name,
            description.as_deref(),
            public,
        )
        .await
        {
            Ok(Some(payload)) => Response::success_with_payload(201, "Playlist created", payload),
            Ok(None) => Response::err(500, "Failed to create playlist", ErrorKind::Api),
            Err(e) => Response::from_http_error(&e, "Failed to create playlist"),
        }
    })
    .await
}

pub async fn playlist_add(
    playlist: &str,
    uris: &[String],
    now_playing_flag: bool,
    position: Option<u32>,
    dry_run: bool,
) -> Response {
    if uris.is_empty() && !now_playing_flag {
        return Response::err(
            400,
            "Provide track URIs or use --now-playing",
            ErrorKind::Validation,
        );
    }

    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let explicit_uris = uris.to_vec();

    with_client(|client| async move {
        let mut all_uris = explicit_uris;

        if now_playing_flag {
            match now_playing::get_track_uri(&client).await {
                Ok(uri) => all_uris.push(uri),
                Err(e) => return e,
            }
        }

        let uri_count = all_uris.len();

        if dry_run {
            return Response::success_with_payload(
                200,
                format!(
                    "[DRY RUN] Would add {} track(s) to playlist {}",
                    uri_count, playlist_id
                ),
                serde_json::json!({
                    "dry_run": true,
                    "action": "add",
                    "playlist_id": playlist_id,
                    "uris": all_uris,
                    "position": position
                }),
            );
        }

        match add_items_to_playlist::add_items_to_playlist(
            &client,
            &playlist_id,
            &all_uris,
            position,
        )
        .await
        {
            Ok(Some(payload)) => Response::success_with_payload(
                201,
                format!("Added {} track(s)", uri_count),
                payload,
            ),
            Ok(None) => Response::success(201, format!("Added {} track(s)", uri_count)),
            Err(e) => Response::from_http_error(&e, "Failed to add tracks"),
        }
    })
    .await
}

pub async fn playlist_remove(playlist: &str, uris: &[String], dry_run: bool) -> Response {
    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let uris = uris.to_vec();
    let uri_count = uris.len();

    if dry_run {
        return Response::success_with_payload(
            200,
            format!(
                "[DRY RUN] Would remove {} track(s) from playlist {}",
                uri_count, playlist_id
            ),
            serde_json::json!({
                "dry_run": true,
                "action": "remove",
                "playlist_id": playlist_id,
                "uris": uris
            }),
        );
    }

    with_client(|client| async move {
        match remove_items_from_playlist::remove_items_from_playlist(&client, &playlist_id, &uris)
            .await
        {
            Ok(Some(payload)) => Response::success_with_payload(
                200,
                format!("Removed {} track(s)", uri_count),
                payload,
            ),
            Ok(None) => Response::success(200, format!("Removed {} track(s)", uri_count)),
            Err(e) => Response::from_http_error(&e, "Failed to remove tracks"),
        }
    })
    .await
}

pub async fn playlist_edit(
    playlist: &str,
    name: Option<&str>,
    description: Option<&str>,
    public: Option<bool>,
) -> Response {
    if name.is_none() && description.is_none() && public.is_none() {
        return Response::err(
            400,
            "No changes specified. Use --name, --description, --public, or --private",
            ErrorKind::Validation,
        );
    }

    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let name = name.map(|s| s.to_string());
    let description = description.map(|s| s.to_string());

    with_client(|client| async move {
        match change_playlist_details::change_playlist_details(
            &client,
            &playlist_id,
            name.as_deref(),
            description.as_deref(),
            public,
        )
        .await
        {
            Ok(_) => Response::success(200, "Playlist updated"),
            Err(e) => Response::from_http_error(&e, "Failed to update playlist"),
        }
    })
    .await
}

pub async fn playlist_reorder(playlist: &str, from: u32, to: u32, count: u32) -> Response {
    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };

    with_client(|client| async move {
        match update_playlist_items::reorder_playlist_items(
            &client,
            &playlist_id,
            from,
            to,
            Some(count),
        )
        .await
        {
            Ok(_) => Response::success(
                200,
                format!("Moved {} track(s) from position {} to {}", count, from, to),
            ),
            Err(e) => Response::from_http_error(&e, "Failed to reorder tracks"),
        }
    })
    .await
}

pub async fn playlist_follow(playlist: &str, public: bool) -> Response {
    let playlist_id = extract_id(playlist);

    with_client(|client| async move {
        match follow_playlist::follow_playlist(&client, &playlist_id, Some(public)).await {
            Ok(_) => Response::success(200, "Following playlist"),
            Err(e) => Response::from_http_error(&e, "Failed to follow playlist"),
        }
    })
    .await
}

pub async fn playlist_unfollow(playlist: &str) -> Response {
    let playlist_id = extract_id(playlist);

    with_client(|client| async move {
        match unfollow_playlist::unfollow_playlist(&client, &playlist_id).await {
            Ok(_) => Response::success(200, "Unfollowed playlist"),
            Err(e) => Response::from_http_error(&e, "Failed to unfollow playlist"),
        }
    })
    .await
}

pub async fn playlist_duplicate(playlist: &str, new_name: Option<&str>) -> Response {
    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let new_name = new_name.map(|s| s.to_string());

    with_client(|client| async move {
        // Get the source playlist
        let source = match get_playlist::get_playlist(&client, &playlist_id).await {
            Ok(Some(p)) => p,
            Ok(None) => return Response::err(404, "Playlist not found", ErrorKind::NotFound),
            Err(e) => return Response::from_http_error(&e, "Failed to get playlist"),
        };

        // Get source details
        let source_name = source
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("Playlist");
        let default_name = format!("{} (Copy)", source_name);
        let name = new_name.as_deref().unwrap_or(&default_name);
        let description = source.get("description").and_then(|v| v.as_str());

        // Get current user ID
        let user = match get_current_user::get_current_user(&client).await {
            Ok(Some(u)) => u,
            Ok(None) => return Response::err(500, "Failed to get user info", ErrorKind::Api),
            Err(e) => return Response::from_http_error(&e, "Failed to get user info"),
        };
        let user_id = match user.get("id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return Response::err(500, "Failed to get user ID", ErrorKind::Api),
        };

        // Create new playlist
        let new_playlist = match create_playlist::create_playlist(
            &client,
            user_id,
            name,
            description,
            false,
        )
        .await
        {
            Ok(Some(p)) => p,
            Ok(None) => return Response::err(500, "Failed to create playlist", ErrorKind::Api),
            Err(e) => return Response::from_http_error(&e, "Failed to create playlist"),
        };

        let new_playlist_id = match new_playlist.get("id").and_then(|v| v.as_str()) {
            Some(id) => id,
            None => return Response::err(500, "Failed to get new playlist ID", ErrorKind::Api),
        };

        // Get tracks from source and add to new playlist
        if let Some(tracks) = source
            .get("tracks")
            .and_then(|t| t.get("items"))
            .and_then(|i| i.as_array())
        {
            let uris: Vec<String> = tracks
                .iter()
                .filter_map(|item| {
                    item.get("track")
                        .and_then(|t| t.get("uri"))
                        .and_then(|u| u.as_str())
                        .map(|s| s.to_string())
                })
                .collect();

            if !uris.is_empty()
                && let Err(e) = add_items_to_playlist::add_items_to_playlist(
                    &client,
                    new_playlist_id,
                    &uris,
                    None,
                )
                .await
            {
                return Response::from_http_error(&e, "Created playlist but failed to copy tracks");
            }
        }

        Response::success_with_payload(
            200,
            format!("Duplicated playlist as '{}'", name),
            new_playlist,
        )
    })
    .await
}

/// Get playlist cover image URL
pub async fn playlist_cover(playlist: &str) -> Response {
    let playlist_id = match resolve_playlist_id(playlist) {
        Ok(id) => id,
        Err(e) => return e,
    };

    with_client(|client| async move {
        match get_playlist_cover_image::get_playlist_cover_image(&client, &playlist_id).await {
            Ok(Some(payload)) => {
                Response::success_with_payload(200, "Playlist cover image", payload)
            }
            Ok(None) => Response::err(404, "No cover image found", ErrorKind::NotFound),
            Err(e) => Response::from_http_error(&e, "Failed to get playlist cover"),
        }
    })
    .await
}

/// Get another user's playlists
pub async fn playlist_user(user_id: &str) -> Response {
    let user_id = user_id.to_string();

    with_client(|client| async move {
        match get_users_playlists::get_users_playlists(&client, &user_id).await {
            Ok(Some(payload)) => Response::success_with_payload(
                200,
                format!("Playlists for user {}", user_id),
                payload,
            ),
            Ok(None) => Response::success_with_payload(
                200,
                "No playlists found",
                serde_json::json!({ "items": [] }),
            ),
            Err(e) => Response::from_http_error(&e, "Failed to get user's playlists"),
        }
    })
    .await
}

/// Remove duplicate tracks from a playlist (keeps first occurrence)
pub async fn playlist_deduplicate(playlist: &str, dry_run: bool) -> Response {
    let playlist_input = playlist.to_string();

    with_client(|client| async move {
        // Resolve playlist (supports ID, URL, pin alias, or name)
        let playlist_id = match resolve_playlist_id_async(&client, &playlist_input).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        // Fetch all tracks with pagination
        let mut all_tracks: Vec<serde_json::Value> = Vec::new();
        let mut offset = 0u32;
        let limit = 50u8;

        loop {
            match get_playlist_items::get_playlist_items(
                &client,
                &playlist_id,
                Some(limit),
                Some(offset),
            )
            .await
            {
                Ok(Some(page)) => {
                    let items = page.get("items").and_then(|i| i.as_array());
                    match items {
                        Some(tracks) if !tracks.is_empty() => {
                            all_tracks.extend(tracks.iter().cloned());
                            let total = page.get("total").and_then(|t| t.as_u64()).unwrap_or(0);
                            offset += limit as u32;
                            if offset >= total as u32 {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                Ok(None) => break,
                Err(e) => return Response::from_http_error(&e, "Failed to fetch playlist tracks"),
            }
        }

        if all_tracks.is_empty() {
            return Response::success(200, "Playlist is empty, nothing to deduplicate");
        }

        // Find unique tracks (first occurrence) and duplicates
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut unique_uris: Vec<String> = Vec::new();
        let mut duplicate_names: Vec<String> = Vec::new();

        for item in all_tracks.iter() {
            if let Some(track) = item.get("track") {
                let id = track.get("id").and_then(|i| i.as_str()).unwrap_or("");
                let uri = track.get("uri").and_then(|u| u.as_str()).unwrap_or("");
                let name = track
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("Unknown");

                if !id.is_empty() && !uri.is_empty() {
                    if seen_ids.contains(id) {
                        duplicate_names.push(name.to_string());
                    } else {
                        seen_ids.insert(id.to_string());
                        unique_uris.push(uri.to_string());
                    }
                }
            }
        }

        if duplicate_names.is_empty() {
            return Response::success(200, "No duplicates found");
        }

        let duplicate_count = duplicate_names.len();

        if dry_run {
            return Response::success_with_payload(
                200,
                format!(
                    "[DRY RUN] Would remove {} duplicate(s) from playlist",
                    duplicate_count
                ),
                serde_json::json!({
                    "dry_run": true,
                    "action": "deduplicate",
                    "playlist_id": playlist_id,
                    "duplicate_count": duplicate_count,
                    "duplicates": duplicate_names,
                    "unique_count": unique_uris.len()
                }),
            );
        }

        // Strategy: Clear playlist and re-add only unique tracks
        // This works around Spotify API's position-based removal issues

        // Step 1: Get all current URIs to remove
        let all_uris: Vec<String> = all_tracks
            .iter()
            .filter_map(|item| {
                item.get("track")
                    .and_then(|t| t.get("uri"))
                    .and_then(|u| u.as_str())
                    .map(String::from)
            })
            .collect();

        // Step 2: Remove all tracks
        if let Err(e) =
            remove_items_from_playlist::remove_items_from_playlist(&client, &playlist_id, &all_uris)
                .await
        {
            return Response::from_http_error(&e, "Failed to clear playlist");
        }

        // Step 3: Re-add only unique tracks
        if !unique_uris.is_empty()
            && let Err(e) = add_items_to_playlist::add_items_to_playlist(
                &client,
                &playlist_id,
                &unique_uris,
                None,
            )
            .await
        {
            return Response::from_http_error(&e, "Failed to restore unique tracks");
        }

        Response::success_with_payload(
            200,
            format!(
                "Removed {} duplicate(s), {} unique track(s) remain",
                duplicate_count,
                unique_uris.len()
            ),
            serde_json::json!({
                "removed_count": duplicate_count,
                "removed": duplicate_names,
                "remaining_count": unique_uris.len()
            }),
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_replaces_unsafe_characters() {
        assert_eq!(sanitize_filename("AC/DC: Live?"), "AC_DC_ Live_");
    }

    #[test]
    fn sanitize_filename_trims_dots_and_spaces() {
        assert_eq!(sanitize_filename("  .hidden.  "), "hidden");
    }

    #[test]
    fn sanitize_filename_limits_length() {
        assert_eq!(sanitize_filename(&"a".repeat(150)).len(), 100);
    }

    #[test]
    fn unique_export_filename_uses_name() {
        let mut used = HashSet::new();
        assert_eq!(
            unique_export_filename("Road Trip", "abc", &mut used),
            "Road Trip.m3u"
        );
    }

    #[test]
    fn unique_export_filename_disambiguates_duplicates() {
        let mut used = HashSet::new();
        assert_eq!(
            unique_export_filename("Chill", "first", &mut used),
            "Chill.m3u"
        );
        assert_eq!(
            unique_export_filename("Chill", "second", &mut used),
            "Chill (second).m3u"
        );
    }

    #[test]
    fn unique_export_filename_falls_back_to_id() {
        let mut used = HashSet::new();
        assert_eq!(
            unique_export_filename("..", "abc123", &mut used),
            "abc123.m3u"
        );
    }

    #[test]
    fn playlist_item_track_reads_current_item_field() {
        let item = serde_json::json!({
            "item": { "uri": "spotify:track:new" }
        });
        assert_eq!(
            playlist_item_track(&item)
                .and_then(|track| track.get("uri"))
                .and_then(|uri| uri.as_str()),
            Some("spotify:track:new")
        );
    }

    #[test]
    fn playlist_item_track_falls_back_to_legacy_track_field() {
        let item = serde_json::json!({
            "track": { "uri": "spotify:track:old" }
        });
        assert_eq!(
            playlist_item_track(&item)
                .and_then(|track| track.get("uri"))
                .and_then(|uri| uri.as_str()),
            Some("spotify:track:old")
        );
    }

    #[test]
    fn playlist_item_track_ignores_null_item() {
        let item = serde_json::json!({
            "item": null,
            "track": { "uri": "spotify:track:old" }
        });
        assert_eq!(
            playlist_item_track(&item)
                .and_then(|track| track.get("uri"))
                .and_then(|uri| uri.as_str()),
            Some("spotify:track:old")
        );
    }

    #[tokio::test]
    async fn export_all_requires_output_dir() {
        let response = playlist_export(None, true, None, None).await;
        assert_eq!(response.code, 400);
    }

    #[tokio::test]
    async fn export_rejects_output_dir_without_all() {
        let response = playlist_export(Some("abc"), false, None, Some("exports")).await;
        assert_eq!(response.code, 400);
    }

    #[tokio::test]
    async fn export_requires_playlist() {
        let response = playlist_export(None, false, None, None).await;
        assert_eq!(response.code, 400);
    }
}
