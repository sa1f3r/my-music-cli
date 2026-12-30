//! The phone's themed screens (android/app/src/main/assets/skin): what they show, as JSON, and
//! the commands they send back. The player itself is the same [`App`] the terminal view draws;
//! nothing here decides how anything looks.

use crate::app::App;
use crate::app::local::LocalView;
use crate::app::ytm_account::AccountAction;
use crate::core::art;
use crate::core::lyrics::LyricsState;
use crate::core::queue::QueueSource;
use crate::core::types::{
    CoverMode, GlyphPalette, RepeatMode, SourceTab, StreamView, TrackId, TrackSource,
    TransportState, VisualizerMode,
};
use crate::core::ytm::model::{BrowseTarget, YtmItem, YtmShelfStatus};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The look drawn by the terminal view instead of the themed screens.
pub const TERMINAL: &str = "terminal";

/// Where the covers of the listed tracks come from: the web view asks for them by id.
static COVERS: LazyLock<Mutex<HashMap<TrackId, TrackSource>>> = LazyLock::new(Default::default);

/// JPEG or PNG of a listed track's cover, `side` pixels square.
pub fn cover(id: TrackId, side: u32) -> Option<Vec<u8>> {
    let source = COVERS.lock().ok()?.get(&id).cloned()?;
    Some(art::cover_file(id, &source, side.clamp(32, 1000)))
}

/// The screens ask ten times a second; this long without a question means nobody looks.
const UNWATCHED: Duration = Duration::from_secs(2);
const PLAYER_EVERY: Duration = Duration::from_millis(100);
const LISTS_EVERY: Duration = Duration::from_millis(250);

/// The latest JSON of every part of the screen, with the revision it changed at.
#[derive(Default)]
pub struct Skin {
    rev: u64,
    parts: Vec<(&'static str, u64, String)>,
    /// When the screens last asked for news: with the app in the background nothing is prepared.
    asked: Option<Instant>,
    /// When a visualizer last took the sound.
    heard: Option<Instant>,
    /// Bands, waveform and stereo samples of the current moment, one byte each.
    pub sound: Vec<u8>,
}

impl Skin {
    fn put(&mut self, name: &'static str, value: &Value) {
        let text = value.to_string();
        match self.parts.iter_mut().find(|part| part.0 == name) {
            Some(part) if part.2 == text => {}
            Some(part) => {
                self.rev += 1;
                (part.1, part.2) = (self.rev, text);
            }
            None => {
                self.rev += 1;
                self.parts.push((name, self.rev, text));
            }
        }
    }

    /// `{"rev":N,"player":{…},…}` with the parts newer than `after`, or nothing new.
    /// The sound of this moment for a visualizer on screen.
    pub fn listen(&mut self) -> Vec<u8> {
        self.heard = Some(Instant::now());
        self.sound.clone()
    }

    /// A visualizer is on screen: without one the spectrum is not worked out at all.
    pub fn listened(&self) -> bool {
        self.heard
            .is_some_and(|at| at.elapsed() < Duration::from_millis(500))
    }

    pub fn since(&mut self, after: u64) -> Option<String> {
        self.asked = Some(Instant::now());
        // After a restart the web view may hold a revision from the previous engine.
        let after = if after > self.rev { 0 } else { after };
        if self.rev == after {
            return None;
        }
        let mut out = format!("{{\"rev\":{}", self.rev);
        for (name, rev, text) in &self.parts {
            if *rev > after {
                out.push_str(&format!(",\"{name}\":{text}"));
            }
        }
        out.push('}');
        Some(out)
    }
}

/// Decides when to look at which part again.
#[derive(Default)]
pub struct Exporter {
    player_at: Option<Instant>,
    lists_at: Option<Instant>,
    local_rev: Option<u64>,
    lyrics_of: Option<(Option<TrackId>, u8)>,
}

impl Exporter {
    /// A command was handled: show its effect with the next frame.
    pub fn hurry(&mut self) {
        self.player_at = None;
        self.lists_at = None;
    }

    pub fn export(&mut self, app: &mut App, skin: &Mutex<Skin>) {
        let now = Instant::now();
        let due = |at: Option<Instant>, every| at.is_none_or(|at| now.duration_since(at) >= every);
        let Ok(mut skin) = skin.lock() else { return };
        if skin
            .asked
            .is_some_and(|at| now.duration_since(at) > UNWATCHED)
        {
            return;
        }
        sound(app, &mut skin.sound);
        if due(self.player_at, PLAYER_EVERY) {
            self.player_at = Some(now);
            skin.put("player", &player(app));
            let state = match &app.lyrics {
                LyricsState::Idle => 0,
                LyricsState::Loading { .. } => 1,
                LyricsState::Synced { .. } => 2,
                LyricsState::Plain { .. } => 3,
                LyricsState::Instrumental => 4,
                LyricsState::Unavailable => 5,
            };
            let of = (app.loaded_lyrics_track, state);
            if self.lyrics_of != Some(of) {
                self.lyrics_of = Some(of);
                skin.put("lyrics", &lyrics(app));
            }
        }
        if due(self.lists_at, LISTS_EVERY) {
            self.lists_at = Some(now);
            // A library can hold thousands of rows: only when it has been rebuilt.
            if self.local_rev != Some(app.local.revision()) {
                self.local_rev = Some(app.local.revision());
                skin.put("rows", &rows(app));
            }
            skin.put("local", &local(app));
            if app.active_tab == SourceTab::YouTube {
                skin.put("youtube", &youtube(app));
            }
            if app.active_tab == SourceTab::SoundCloud {
                skin.put("soundcloud", &soundcloud(app));
            }
            if app.active_tab == SourceTab::Radio {
                skin.put("radio", &radio(app));
            }
            skin.put("settings", &settings(app));
        }
    }
}

/// 32 bands, 256 waveform points and 512 stereo pairs, one byte each.
fn sound(app: &App, out: &mut Vec<u8>) {
    let frame = app.analyzer.frame();
    let unit = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
    let signed = |v: f32| ((v.clamp(-1.0, 1.0) + 1.0) * 127.5) as u8;
    out.clear();
    out.extend(frame.bands.iter().map(|v| unit(*v)));
    out.extend(frame.scope.iter().map(|v| signed(*v)));
    out.extend(frame.xy.iter().flat_map(|(l, r)| [signed(*l), signed(*r)]));
}

fn tab_name(tab: SourceTab) -> &'static str {
    match tab {
        SourceTab::Local => "local",
        SourceTab::YouTube => "youtube",
        SourceTab::SoundCloud => "soundcloud",
        SourceTab::Radio => "radio",
    }
}

fn remember_cover(id: TrackId, source: &TrackSource) {
    if let Ok(mut covers) = COVERS.lock() {
        covers.entry(id).or_insert_with(|| source.clone());
    }
}

fn player(app: &App) -> Value {
    let track = app.current_track();
    if let Some(track) = track {
        remember_cover(track.id, &track.source);
    }
    let live = track.is_some_and(|t| matches!(t.source, TrackSource::LiveStream { .. }));
    let entry = app
        .queue
        .current()
        .filter(|entry| app.snapshot.track_id == Some(entry.track_id));
    let download = match entry.map(|entry| &entry.source) {
        Some(QueueSource::Ytm(item)) if app.yt_downloading.contains(&item.id) => "busy",
        Some(QueueSource::Ytm(item)) if app.yt_downloaded.contains(&item.id) => "done",
        Some(QueueSource::Ytm(_)) => "ready",
        _ => "none",
    };
    json!({
        "tab": tab_name(app.active_tab),
        // u64 ids do not fit a JavaScript number.
        "id": track.map(|t| t.id.to_string()),
        "title": track.map_or("", |t| &t.title),
        "artist": track.map_or("", |t| &t.artist),
        "album": track.map_or("", |t| &t.album),
        "quality": track.map(|t| t.quality_badge()).unwrap_or_default(),
        "place": app.queue.place(),
        "live": live,
        "state": match app.snapshot.state {
            TransportState::Playing => "playing",
            TransportState::Paused => "paused",
            TransportState::Buffering => "buffering",
            TransportState::Stopped => "stopped",
        },
        "pos": app.snapshot.position_ms,
        "dur": app.snapshot.duration_ms.or(track.and_then(|t| t.duration_ms)),
        "seekable": app.snapshot.seekable,
        "volume": (app.config.volume * 100.0).round(),
        "speed": (app.config.playback_speed * 100.0).round(),
        "shuffle": app.config.shuffle,
        "repeat": match app.config.repeat {
            RepeatMode::Off => 0,
            RepeatMode::All => 1,
            RepeatMode::One => 2,
        },
        "cover": match app.config.cover_mode {
            CoverMode::Disc => 0,
            CoverMode::Spin3D => 1,
            CoverMode::StaticGlow => 2,
        },
        "glyph": match app.config.glyph_palette {
            GlyphPalette::Ascii => 0,
            GlyphPalette::HalfBlock => 1,
            GlyphPalette::Pixel => 2,
        },
        "visualizer": match app.config.visualizer_mode {
            VisualizerMode::Bars => 0,
            VisualizerMode::Perimeter => 1,
            VisualizerMode::Scope => 2,
            VisualizerMode::RingWave => 3,
            VisualizerMode::Vectorscope => 4,
            VisualizerMode::Off => 5,
        },
        "showLyrics": app.mobile_lyrics,
        "download": download,
        "status": app.status_msg.as_ref().map(|(text, _)| text),
    })
}

fn lyrics(app: &App) -> Value {
    match &app.lyrics {
        LyricsState::Synced { lines, .. } => json!({
            "kind": "synced",
            "lines": lines.iter().map(|l| json!([l.time_ms, l.text.trim()])).collect::<Vec<_>>(),
        }),
        LyricsState::Plain { lines, .. } => json!({
            "kind": "plain",
            "lines": lines.iter().map(|l| json!([0, l.trim()])).collect::<Vec<_>>(),
        }),
        LyricsState::Loading { .. } => json!({ "kind": "loading", "lines": [] }),
        _ => json!({ "kind": "none", "lines": [] }),
    }
}

/// `[kind, cover id, title, subtitle, duration ms, playable]` per row.
fn rows(app: &App) -> Value {
    let rows = app.skin_rows();
    if let Ok(mut covers) = COVERS.lock() {
        for id in rows.iter().filter_map(|row| row.cover) {
            if let Some(track) = app.local_track(id) {
                covers.entry(id).or_insert_with(|| track.source.clone());
            }
        }
    }
    Value::Array(
        rows.into_iter()
            .map(|row| {
                json!([
                    row.kind,
                    row.cover.map(|id| id.to_string()),
                    row.title,
                    row.subtitle,
                    row.duration_ms,
                    row.index
                ])
            })
            .collect(),
    )
}

fn local(app: &App) -> Value {
    json!({
        "view": app.local.view.index(),
        "crumbs": app.local_breadcrumbs(),
        "place": app.skin_place(),
        "search": app.local.search().as_str(),
        "sort": app.config.sort_field.label(),
        "sortDown": app.config.sort_dir == crate::core::types::SortDir::Desc,
        "scanning": app.scanning,
        "scanned": app.scanned_count,
        "folder": app.roots.first().map(|root| root.display().to_string()),
    })
}

fn youtube(app: &App) -> Value {
    let page = &app.ytm.current;
    let section = |target: &BrowseTarget| match target {
        BrowseTarget::Home => "home",
        BrowseTarget::Explore => "explore",
        BrowseTarget::Library => "library",
        BrowseTarget::Likes => "likes",
        _ => "",
    };
    let signed_in = app.ytm.account.session.cookies().is_some();
    let message = app
        .ytm
        .playback_error
        .as_deref()
        .or_else(|| page.status.message())
        .or((page.target.needs_account() && !signed_in).then_some("Нужен вход в YouTube"));
    // Signing in is offered only where it helps, not next to every error.
    let wants_sign_in = !signed_in
        && match app.ytm.playback_error.as_deref() {
            Some(error) => error.contains("без входа"),
            None => page.target.needs_account() || page.status == YtmShelfStatus::AccessDenied,
        };
    json!({
        "title": page.page.title,
        "wantsSignIn": wants_sign_in,
        "section": section(&page.section),
        "root": !section(&page.target).is_empty(),
        "back": app.ytm.can_go_back(),
        "message": message,
        "signedIn": signed_in,
        "covers": app.config.stream_view == StreamView::Covers,
        "moods": app.ytm.moods().iter()
            .map(|chip| json!([chip.label, page.mood.as_ref() == Some(&chip.target)]))
            .collect::<Vec<_>>(),
        "shelves": page.page.shelves.iter().map(|shelf| json!({
            "title": shelf.title,
            "more": shelf.continuation.is_some(),
            "items": shelf.items.iter().map(|item| {
                let (id, duration, saved) = match item {
                    YtmItem::Track { video_id, item, .. } => (
                        Some(crate::core::queue::ytm_track_id(video_id).to_string()),
                        item.duration_ms,
                        app.yt_downloaded.contains(video_id),
                    ),
                    YtmItem::Collection { .. } => (None, None, false),
                };
                json!([id, item.title(), item.subtitle(), item.thumbnail_url(), duration, saved])
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

/// `[id, title, artist, cover, duration ms, state]` per track; the state is "", "busy", "done"
/// or "preview" (a 30-second cut of a Go+ track).
fn soundcloud(app: &App) -> Value {
    let sc = &app.sc;
    json!({
        "title": sc.title,
        "search": sc.search.as_str(),
        "busy": sc.busy,
        "error": sc.error,
        "more": sc.has_more(),
        "covers": app.config.stream_view == StreamView::Covers,
        "items": sc.tracks.iter().map(|track| {
            let id = track.queue_id();
            let state = if track.preview_only {
                "preview"
            } else if app.yt_downloading.contains(&id) {
                "busy"
            } else if app.yt_downloaded.contains(&id) {
                "done"
            } else {
                ""
            };
            json!([
                crate::core::queue::ytm_track_id(&id).to_string(),
                track.title,
                track.artist,
                track.artwork,
                track.duration_ms,
                state
            ])
        }).collect::<Vec<_>>(),
    })
}

fn radio(app: &App) -> Value {
    let playing = match app.current_track().map(|track| &track.source) {
        Some(TrackSource::LiveStream { station_uuid, .. }) => station_uuid.as_deref(),
        _ => None,
    };
    json!({
        "busy": app.radio_busy,
        "stations": app.radio_stations.iter().map(|station| json!({
            "name": station.name.trim(),
            "info": station_info(station),
            "rate": if station.bitrate > 0 { format!("{}k", station.bitrate) } else { String::new() },
            "favorite": app.config.favorite_stations.iter().any(|f| f.uuid == station.uuid),
            "playing": playing == Some(station.uuid.as_str()),
        })).collect::<Vec<_>>(),
    })
}

/// "Germany · ambient"
fn station_info(station: &crate::core::types::RadioStation) -> String {
    let tag = station.tags.split(',').next().unwrap_or("");
    [station.country.trim(), tag.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn settings(app: &mut App) -> Value {
    let folder = app.show_folder_picker.then(|| {
        json!({
            "path": app.folder_browse_path().display().to_string(),
            "children": app.folder_children(),
            "places": app.folder_places().into_iter()
                .map(|(name, path)| json!([name, path.display().to_string()]))
                .collect::<Vec<_>>(),
        })
    });
    let label = app.ytm.account.session.label();
    json!({
        "theme": app.config.theme,
        "palette": app.config.palette,
        "sounds": app.config.ui_sounds,
        "autoUpdate": app.config.auto_update,
        "update": app.update_status,
        "keepPitch": !app.config.speed_changes_pitch,
        "mp3": app.config.download_mp3,
        "folder": app.roots.first().map(|root| root.display().to_string()),
        "picker": folder,
        "signedIn": label != "Гость",
        "account": label.rsplit(" · ").next(),
        "accountNote": app.ytm.account.status,
        "device": app.config.audio_device,
        "devices": app.audio_devices,
    })
}

/// Handles one command of the themed screens: `{"do":"seek","value":1234}`.
pub fn command(app: &mut App, text: &str) {
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let value = &message["value"];
    let number = value.as_f64().unwrap_or(0.0);
    let index = value.as_u64().unwrap_or(0) as usize;
    let string = value.as_str().unwrap_or("");
    match message["do"].as_str().unwrap_or("") {
        "toggle" => app.toggle_pause(),
        // From the lock screen or a headset: never pauses.
        "play" if app.snapshot.state != TransportState::Playing => app.toggle_pause(),
        "play" => {}
        // In the time the listener sees, which the speed stretches.
        "seekShown" => app.seek_to_ms(app.track_ms(number as u64)),
        "next" => app.next_track(),
        "previous" => app.tap_previous(),
        "seek" => {
            if app.snapshot.seekable {
                app.seek_to_ms(number.max(0.0) as u64);
            }
        }
        "skip" => app.seek_relative_ms(number as i64),
        "volume" => app.adjust_volume(number as f32 / 100.0 - app.config.volume),
        "speed" => app.set_speed(number as f32 / 100.0),
        "shuffle" => app.toggle_shuffle(),
        "repeat" => app.cycle_repeat(),
        "cover" => step(
            app,
            index,
            |app| app.config.cover_mode as usize,
            App::cycle_cover_mode,
        ),
        "glyph" => step(
            app,
            index,
            |app| app.config.glyph_palette as usize,
            App::cycle_glyph_palette,
        ),
        "visualizer" => app.cycle_visualizer_mode(),
        "lyrics" => app.mobile_lyrics = !app.mobile_lyrics,
        "download" => app.download_selected_yt(),

        "tab" => {
            let tab = match string {
                "youtube" => SourceTab::YouTube,
                "soundcloud" => SourceTab::SoundCloud,
                "radio" => SourceTab::Radio,
                _ => SourceTab::Local,
            };
            if app.active_tab != tab {
                app.switch_tab(tab);
            }
        }
        "search" => {
            app.search_field_mut().set(string);
            if app.active_tab == SourceTab::Local {
                app.rebuild_library_view();
            }
        }
        "submit" if app.active_tab != SourceTab::Local => app.submit_search(),

        "view" => app.switch_local_view(*LocalView::ALL.get(index).unwrap_or(&LocalView::Tracks)),
        "row" if index < app.local_rows.len() => {
            app.selected_idx = index;
            app.play_selected();
        }
        "up" => app.go_up_local(),
        "playAll" => app.play_all_rows(),
        "sort" => app.cycle_sort(false),
        "sortDown" => app.cycle_sort(true),
        "rescan" => app.refresh_local_library(),

        "ytOpen" => {
            app.ytm_focus_card(index, message["card"].as_u64().unwrap_or(0) as usize);
            app.ytm_activate();
        }
        "ytMore" => app.ytm_load_more(index),
        "ytWave" => app.ytm_play_wave(),
        "ytBack" => app.ytm_back(),
        "ytMood" => app.ytm_mood(index),
        "ytSection" => app.ytm_section(match string {
            "explore" => BrowseTarget::Explore,
            "library" => BrowseTarget::Library,
            "likes" => BrowseTarget::Likes,
            _ => BrowseTarget::Home,
        }),
        "scOpen" if index < app.sc.tracks.len() => {
            app.sc.selected = index;
            app.sc_play_selected();
        }
        "scMore" => app.sc_load_more(),
        "streamView" => app.toggle_stream_view(),

        "station" if index < app.radio_stations.len() => {
            app.radio_selected = index;
            app.play_current_tab_selection();
        }
        "favorite" if index < app.radio_stations.len() => {
            app.radio_selected = index;
            app.toggle_favorite_radio();
        }

        // Only the list for the page: the terminal's own settings would swallow every key,
        // the headset's among them.
        "settings" => app.refresh_devices(),
        "theme" => app.set_theme(string),
        "palette" => app.set_palette(string),
        "sounds" => app.toggle_ui_sounds(),
        "keepPitch" => app.toggle_speed_pitch(),
        "format" => app.toggle_download_format(),
        "autoUpdate" => app.toggle_auto_update(),
        "update" => app.platform_request = Some("update"),
        "device" => app.apply_selected_device((!string.is_empty()).then(|| string.to_owned())),
        "signIn" => app.ytm_account_action(AccountAction::SignIn),
        "signOut" => app.ytm_account_action(AccountAction::Logout),
        "folder" => app.open_folder_picker(),
        "folderEnter" => app.folder_enter(index),
        "folderGo" => app.folder_go(PathBuf::from(string)),
        "folderUp" => app.folder_up(),
        "folderClose" => app.close_folder_picker(),
        "folderChoose" => {
            let path = app.folder_browse_path();
            app.set_library_folder(path);
        }
        _ => {}
    }
}

/// Cycles a three-way switch until it shows `wanted`.
fn step(app: &mut App, wanted: usize, now: fn(&App) -> usize, next: fn(&mut App)) {
    for _ in 0..3 {
        if now(app) == wanted {
            break;
        }
        next(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::tests::TestLibrary;

    fn app() -> App {
        let (mut app, _commands, _events) = App::for_test(AppConfig::default());
        app.mobile = true;
        app
    }

    fn part(skin: &Mutex<Skin>, name: &str) -> Value {
        let all = skin.lock().unwrap().since(0).unwrap();
        serde_json::from_str::<Value>(&all).unwrap()[name].clone()
    }

    #[test]
    fn only_changed_parts_are_sent_again() {
        let mut app = app();
        let skin = Mutex::new(Skin::default());
        let mut exporter = Exporter::default();
        exporter.export(&mut app, &skin);
        let first: Value = serde_json::from_str(&skin.lock().unwrap().since(0).unwrap()).unwrap();
        let rev = first["rev"].as_u64().unwrap();
        assert!(first["player"].is_object() && first["settings"].is_object());
        assert_eq!(skin.lock().unwrap().since(rev), None);
        assert_eq!(skin.lock().unwrap().sound.len(), 32 + 256 + 1024);

        command(&mut app, r#"{"do":"shuffle"}"#);
        exporter.hurry();
        exporter.export(&mut app, &skin);
        let next: Value = serde_json::from_str(&skin.lock().unwrap().since(rev).unwrap()).unwrap();
        assert_eq!(next["player"]["shuffle"], true);
        assert!(next.get("settings").is_none());
        // A web view that outlived the engine starts over.
        assert!(skin.lock().unwrap().since(rev + 1000).is_some());
    }

    #[test]
    fn opening_the_settings_page_leaves_the_keys_alone() {
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.mobile = true;
        command(&mut app, r#"{"do":"settings"}"#);
        assert!(!app.has_modal());
        app.config.playback_speed = 0.5;
        assert_eq!(app.track_ms(app.shown_ms(90_000)), 90_000);
    }

    #[test]
    fn library_rows_open_and_search() {
        let mut app = app();
        let fixture = TestLibrary::new();
        for (i, artist) in ["А", "Б"].iter().enumerate() {
            let mut track = fixture.track(&format!("t{i}.mp3"));
            track.title = format!("Песня {i}");
            track.artist = (*artist).into();
            track.album = format!("Альбом {i}");
            app.tracks_by_id.insert(track.id, track);
        }
        app.cycle_sort(true);
        app.cycle_sort(true);
        let skin = Mutex::new(Skin::default());
        let mut exporter = Exporter::default();
        exporter.export(&mut app, &skin);
        assert_eq!(part(&skin, "rows").as_array().unwrap().len(), 2);
        assert_eq!(part(&skin, "rows")[0][0], "track");

        command(&mut app, r#"{"do":"search","value":"песня 1"}"#);
        exporter.hurry();
        exporter.export(&mut app, &skin);
        let rows = part(&skin, "rows");
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0][2], "Песня 1");
        command(&mut app, r#"{"do":"search","value":""}"#);

        command(&mut app, r#"{"do":"view","value":1}"#);
        exporter.hurry();
        exporter.export(&mut app, &skin);
        let rows = part(&skin, "rows");
        assert_eq!(rows[0][0], "album");
        assert_eq!(rows[0][2], "Альбом 0");
        assert!(rows[0][1].is_string(), "an album borrows a track's cover");

        command(
            &mut app,
            &format!(r#"{{"do":"row","value":{}}}"#, rows[0][5]),
        );
        exporter.hurry();
        exporter.export(&mut app, &skin);
        assert_eq!(part(&skin, "local")["place"]["kind"], "album");
        assert_eq!(part(&skin, "rows")[0][0], "track", "no \"..\" row");
        command(&mut app, r#"{"do":"up"}"#);
        assert!(app.local.location().is_none());
    }

    #[test]
    fn soundcloud_lists_tracks_and_plays_the_tapped_one() {
        let mut app = app();
        command(&mut app, r#"{"do":"tab","value":"soundcloud"}"#);
        assert_eq!(app.active_tab, SourceTab::SoundCloud);
        app.sc.title = "Поиск: ночь".into();
        app.sc.tracks = (1..4)
            .map(|id| crate::core::soundcloud::ScTrack {
                title: format!("Песня {id}"),
                artist: "Автор".into(),
                preview_only: id == 1,
                ..crate::core::soundcloud::ScTrack::sample(id)
            })
            .collect();
        app.yt_downloaded.insert("sc:3".into());
        let skin = Mutex::new(Skin::default());
        Exporter::default().export(&mut app, &skin);
        assert_eq!(part(&skin, "player")["tab"], "soundcloud");
        let page = part(&skin, "soundcloud");
        assert_eq!(page["title"], "Поиск: ночь");
        assert_eq!(page["items"][1][1], "Песня 2");
        let states: Vec<_> = (0..3).map(|i| page["items"][i][5].clone()).collect();
        assert_eq!(states, ["preview", "", "done"]);

        command(&mut app, r#"{"do":"scOpen","value":1}"#);
        let entry = app.queue.current().unwrap();
        assert_eq!(page["items"][1][0], entry.track_id.to_string());
        command(&mut app, r#"{"do":"scOpen","value":99}"#);
        command(&mut app, r#"{"do":"search","value":"lofi"}"#);
        assert_eq!(app.sc.search.as_str(), "lofi");
    }

    #[test]
    fn signing_in_is_offered_only_where_it_helps() {
        let mut app = app();
        assert_eq!(youtube(&app)["wantsSignIn"], false);
        app.ytm.playback_error = Some("Связь пропала".into());
        assert_eq!(youtube(&app)["wantsSignIn"], false);
        let refusal = json!({"playabilityStatus": {
            "status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you're not a bot"
        }});
        app.ytm.playback_error = Some(crate::core::ytm::innertube::unplayable_reason(&refusal));
        assert_eq!(youtube(&app)["wantsSignIn"], true);
    }

    #[test]
    fn switches_reach_the_wanted_position_and_bad_input_is_ignored() {
        let mut app = app();
        command(&mut app, r#"{"do":"cover","value":2}"#);
        assert_eq!(app.config.cover_mode, CoverMode::StaticGlow);
        command(&mut app, r#"{"do":"glyph","value":1}"#);
        assert_eq!(app.config.glyph_palette, GlyphPalette::HalfBlock);
        command(&mut app, r#"{"do":"theme","value":"pixel"}"#);
        assert_eq!(app.config.theme, "pixel");
        command(&mut app, r#"{"do":"palette","value":"evening"}"#);
        assert_eq!(app.config.palette, "evening");
        for bad in [
            "",
            "{",
            "[]",
            r#"{"do":"row","value":99}"#,
            r#"{"do":"nope"}"#,
        ] {
            command(&mut app, bad);
        }
    }
}
