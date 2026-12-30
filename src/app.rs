pub mod local;
pub mod soundcloud;
mod transport;
pub mod ytm;
pub mod ytm_account;

use self::local::{LocalRow, LocalState};
use self::transport::Transport;
use self::ytm::YtmState;
use crate::config::{
    AppConfig, LibraryOrigin, StartupLibrary, library_cache_path, load_config, normalize_roots,
    resolve_startup_library, suggested_music_folders,
};
use crate::core::art::{ArtLoaded, ArtRequest, CoverRenderer, CoverTexture, spawn_art_worker};
use crate::core::audio::AudioEngine;
use crate::core::audio::shared::list_output_devices;
use crate::core::audio::speed;
use crate::core::fft::AudioAnalyzer;
use crate::core::library::{LibraryEvent, index::deduplicate_roots};
use crate::core::lyrics::{LyricsLoaded, LyricsRequest, LyricsState, spawn_lyrics_worker};
use crate::core::queue::{QueueSource, QueueState};
use crate::core::stream::youtube::{
    ResolveRequest, ResolveResponse, StreamRequest, StreamResult, find_js_runtime, find_yt_dlp,
    spawn_resolver, spawn_stream_worker,
};
use crate::core::types::{
    AudioCommand, AudioEvent, OutputMode, PlaybackSnapshot, PlayerView, RadioStation, RequestId,
    SortDir, SortField, SourceTab, TrackId, TrackMeta, TrackSource, TransportState,
};
use crate::core::ytm::model::{YtmCapabilities, YtmItem};
use crate::core::ytm::worker::{CatalogRequest, CatalogResponse};
use crate::ui::hitboxes::HitboxRegistry;
use crate::ui::settings::SettingsState;
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, Sender};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub struct PendingDevice {
    request_id: RequestId,
    pub device: Option<String>,
    pub mode_only: bool,
    #[cfg(windows)]
    pub mode: OutputMode,
}

#[cfg(test)]
#[derive(Default)]
enum ConfigTestTarget {
    #[default]
    Normal,
    InMemory,
    File(PathBuf),
}

/// Knobs turned by dragging sideways (touch screens have no mouse wheel).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Knob {
    Speed,
    Volume,
}

#[derive(Clone, Copy, Debug)]
pub struct KnobDrag {
    pub knob: Knob,
    pub col: u16,
    pub row: u16,
    pub start: f32,
    pub moved: bool,
}

pub struct App {
    pub config: AppConfig,
    saved_config: AppConfig,
    pub config_save_error: Option<String>,
    pub audio: AudioEngine,
    pub snapshot: PlaybackSnapshot,
    pub analyzer: AudioAnalyzer,
    /// Off while nobody sees a visualizer (the phone app in the background, lists).
    pub analyze: bool,
    /// Afterglow of the waveform visualizers between frames.
    pub vis_glow: crate::ui::scope::DotGlow,
    pub cover: CoverRenderer,
    pub graphics: crate::ui::terminal_graphics::GraphicsManager,
    pub art_req_tx: Sender<ArtRequest>,
    pub art_res_rx: Receiver<ArtLoaded>,
    pub loaded_art_track: Option<TrackId>,

    pub lyrics: LyricsState,
    pub lyrics_req_tx: Sender<LyricsRequest>,
    pub lyrics_res_rx: Receiver<LyricsLoaded>,
    pub loaded_lyrics_track: Option<TrackId>,
    pub lyrics_scroll: usize,
    pub view_mode: PlayerView,
    tab_views: [PlayerView; 4],
    pub zen_hands: bool,

    pub library_rx: Receiver<LibraryEvent>,
    pub scan_cancel: Arc<AtomicBool>,
    pub scanning: bool,
    pub scanned_count: usize,
    pub roots: Vec<PathBuf>,

    pub tracks_by_id: HashMap<TrackId, TrackMeta>,
    pub all_tracks: Vec<TrackMeta>,
    pub visible_ids: Vec<TrackId>,
    pub local_rows: Vec<LocalRow>,
    pub local: LocalState,
    pub selected_idx: usize,
    pub list_scroll: usize,

    pub queue: QueueState,
    transport: Transport,
    /// Where a track broke off, for the next time it is started.
    resume_point: Option<(crate::core::queue::QueueEntryId, u64)>,
    pub ytm: YtmState,
    pub sc: soundcloud::ScState,
    catalog_tx: Sender<CatalogRequest>,
    catalog_rx: Receiver<CatalogResponse>,
    resolve_tx: Sender<ResolveRequest>,
    prefetch_tx: Sender<ResolveRequest>,
    resolve_rx: Receiver<ResolveResponse>,
    pending_stream_meta: Option<TrackMeta>,

    pub active_tab: SourceTab,
    radio_search: TextField,
    pub search_focused: bool,
    /// A finger or mouse held on the speed/volume knob: dragging sideways turns it.
    pub knob_drag: Option<KnobDrag>,
    /// Phone layout (Android): list + mini player, full player on top of it.
    pub mobile: bool,
    /// The full-screen player is open over the list (phone layout).
    pub mobile_player: bool,
    /// Lyrics under the cover in the full-screen player (phone layout).
    pub mobile_lyrics: bool,
    /// When the "previous" button was last tapped: a second tap soon after goes back a track.
    pub mobile_prev_tap: Option<Instant>,
    /// Phone layout: first visible row of the settings page and of the folder browser.
    pub mobile_settings_scroll: usize,
    /// Something only the phone app can do (open the sign-in page), picked up by the host.
    pub platform_request: Option<&'static str>,
    /// Phone: what the updater is doing, told by the host ("0.4.0, последняя").
    pub update_status: String,
    /// YouTube videos being saved and saved in this run (download buttons show it).
    pub yt_downloading: std::collections::HashSet<String>,
    pub yt_downloaded: std::collections::HashSet<String>,
    pub folder_scroll: usize,
    /// Phone folder browser: the folder shown and its subfolders, read once per folder.
    pub folder_cache: Option<(PathBuf, Vec<String>)>,
    pub show_help: bool,
    pub show_settings: bool,
    pub show_folder_picker: bool,
    pub folder_input: TextField,
    pub folder_presets: Vec<(String, PathBuf)>,
    pub folder_preset_idx: usize,
    pub audio_devices: Vec<String>,
    pub settings: SettingsState,
    pub pending_device: Option<PendingDevice>,

    pub stream_req_tx: Sender<StreamRequest>,
    pub stream_res_rx: Receiver<StreamResult>,
    pub radio_stations: Vec<RadioStation>,
    pub radio_selected: usize,
    pub radio_scroll: usize,
    pub radio_busy: bool,
    pub radio_loaded_once: bool,
    pub stream_now_playing: Option<TrackMeta>,

    pub status_msg: Option<(String, Instant)>,
    pub hitboxes: HitboxRegistry,
    pub should_quit: bool,

    next_req_id: RequestId,
    #[cfg(test)]
    test_config: ConfigTestTarget,
}

impl App {
    pub fn new(cli_paths: Vec<PathBuf>) -> Result<Self, String> {
        let mut config = load_config();
        config.playback_speed = speed::clamp_speed(config.playback_speed);
        speed::set_speed(config.playback_speed);
        speed::set_change_pitch(config.speed_changes_pitch);
        let startup = resolve_startup_library(&cli_paths, &config);
        let (roots, persist_roots, show_folder_picker, startup_status) = match startup {
            StartupLibrary::Ready { roots, origin } => {
                (roots, origin != LibraryOrigin::Saved, false, None)
            }
            StartupLibrary::SingleFile(path) => (vec![path], false, false, None),
            StartupLibrary::NeedsPicker(message) => (Vec::new(), false, true, message),
        };
        let (audio, analysis_cons, out_rate) = AudioEngine::start(
            config.volume,
            config.audio_device.clone(),
            config.output_mode,
        )?;
        let mut app = Self::with_audio(config, audio, AudioAnalyzer::new(analysis_cons, out_rate));
        app.ytm.capabilities = YtmCapabilities {
            helper: find_yt_dlp().is_some(),
            runtime: find_js_runtime(),
            lame: crate::core::stream::lame::find_lame().is_some(),
        };
        app.folder_presets = suggested_music_folders();
        app.show_folder_picker = show_folder_picker;
        app.status_msg = startup_status.map(|message| (message, Instant::now()));
        app.roots = deduplicate_roots(roots);
        app.local.cache_path = Some(library_cache_path());
        app.start_library_scan();
        app.restore_ytm_account();
        if persist_roots {
            app.persist_library_roots();
        }
        Ok(app)
    }

    fn with_audio(config: AppConfig, audio: AudioEngine, analyzer: AudioAnalyzer) -> Self {
        let snapshot = audio.snapshot();
        let (art_req_tx, art_res_rx) = spawn_art_worker();
        let (lyrics_req_tx, lyrics_res_rx) = spawn_lyrics_worker();
        let (stream_req_tx, stream_res_rx) = spawn_stream_worker();
        let (catalog_tx, catalog_rx) = crate::core::ytm::worker::spawn();
        let (resolve_results, resolve_rx) = crossbeam_channel::bounded(16);
        let resolve_tx = spawn_resolver("ytm-resolve", resolve_results.clone());
        let prefetch_tx = spawn_resolver("ytm-prefetch", resolve_results);
        Self {
            saved_config: config.clone(),
            zen_hands: config.zen_hands,
            config,
            config_save_error: None,
            audio,
            snapshot,
            analyzer,
            analyze: true,
            vis_glow: Default::default(),
            cover: CoverRenderer::new(),
            graphics: Default::default(),
            art_req_tx,
            art_res_rx,
            loaded_art_track: None,
            lyrics: LyricsState::Idle,
            lyrics_req_tx,
            lyrics_res_rx,
            loaded_lyrics_track: None,
            lyrics_scroll: 0,
            view_mode: PlayerView::Split,
            tab_views: [PlayerView::Split; 4],
            library_rx: crossbeam_channel::never(),
            scan_cancel: Arc::new(AtomicBool::new(false)),
            scanning: false,
            scanned_count: 0,
            roots: Vec::new(),
            tracks_by_id: HashMap::new(),
            all_tracks: Vec::new(),
            visible_ids: Vec::new(),
            local_rows: Vec::new(),
            local: LocalState::default(),
            selected_idx: 0,
            list_scroll: 0,
            queue: QueueState::default(),
            transport: Transport::default(),
            resume_point: None,
            ytm: YtmState::default(),
            sc: soundcloud::ScState::new(),
            catalog_tx,
            catalog_rx,
            resolve_tx,
            prefetch_tx,
            resolve_rx,
            pending_stream_meta: None,
            active_tab: SourceTab::Local,
            radio_search: TextField::default(),
            search_focused: false,
            knob_drag: None,
            mobile: false,
            mobile_player: false,
            mobile_lyrics: true,
            mobile_prev_tap: None,
            mobile_settings_scroll: 0,
            platform_request: None,
            update_status: String::new(),
            yt_downloading: Default::default(),
            yt_downloaded: Default::default(),
            folder_scroll: 0,
            folder_cache: None,
            show_help: false,
            show_settings: false,
            show_folder_picker: false,
            folder_input: TextField::default(),
            folder_presets: Vec::new(),
            folder_preset_idx: 0,
            audio_devices: Vec::new(),
            settings: SettingsState::default(),
            pending_device: None,
            stream_req_tx,
            stream_res_rx,
            radio_stations: Vec::new(),
            radio_selected: 0,
            radio_scroll: 0,
            radio_busy: false,
            radio_loaded_once: false,
            stream_now_playing: None,
            status_msg: None,
            hitboxes: HitboxRegistry::default(),
            should_quit: false,
            next_req_id: 1,
            #[cfg(test)]
            test_config: ConfigTestTarget::Normal,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        config: AppConfig,
    ) -> (Self, Receiver<AudioCommand>, Sender<AudioEvent>) {
        use ringbuf::traits::Split;
        let (audio, commands, events) = AudioEngine::for_test(config.volume);
        let (_, analysis) = ringbuf::HeapRb::new(16384).split();
        let mut app = Self::with_audio(config, audio, AudioAnalyzer::new(analysis, 48_000));
        app.test_config = ConfigTestTarget::InMemory;
        app.catalog_tx = crossbeam_channel::bounded(1).0;
        app.resolve_tx = crossbeam_channel::bounded(1).0;
        app.prefetch_tx = crossbeam_channel::bounded(1).0;
        (app, commands, events)
    }

    fn persist_config(&mut self) {
        let save = || crate::config::save_config_changes(&self.saved_config, &self.config);
        #[cfg(not(test))]
        let result = save();
        #[cfg(test)]
        let result = match &self.test_config {
            ConfigTestTarget::File(path) => {
                crate::config::save_config_changes_for_test(path, &self.saved_config, &self.config)
            }
            ConfigTestTarget::InMemory => Ok(()),
            ConfigTestTarget::Normal => save(),
        };
        match result {
            Ok(()) => {
                self.saved_config = self.config.clone();
                self.config_save_error = None;
            }
            Err(error) => {
                self.config_save_error = Some(format!("Не удалось сохранить настройки: {error}"));
            }
        }
    }

    /// A knob on the phone gives thirty values a second and its loop saves every few seconds
    /// anyway: writing the file each time would hold up the player.
    fn persist_later(&mut self) {
        if !self.mobile {
            self.persist_config();
        }
    }

    fn persist_library_roots(&mut self) {
        self.config.library_roots.clone_from(&self.roots);
        self.persist_config();
    }

    fn alloc_req(&mut self) -> RequestId {
        let id = self.next_req_id;
        self.next_req_id += 1;
        id
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        #[cfg(target_os = "android")]
        android_log(&msg);
        self.status_msg = Some((msg, Instant::now()));
    }

    pub fn current_track(&self) -> Option<&TrackMeta> {
        let tid = self.snapshot.track_id?;
        if let Some(local) = self.local_track(tid) {
            return Some(local);
        }
        if let Some(ref stream) = self.stream_now_playing
            && stream.id == tid
        {
            return Some(stream);
        }
        None
    }

    pub fn tick(&mut self, dt_secs: f32) {
        self.handle_ytm_account();
        self.snapshot = self.audio.snapshot();
        while let Ok(response) = self.catalog_rx.try_recv() {
            self.handle_catalog(response);
        }
        self.poll_soundcloud();
        while let Ok(response) = self.resolve_rx.try_recv() {
            self.handle_resolve(response);
        }

        // Downloads, helper installation and station discovery run on the auxiliary lane.
        let mut refresh_library = false;
        while let Ok(res) = self.stream_res_rx.try_recv() {
            match res {
                StreamResult::YtDownload {
                    generation,
                    video_id,
                    result,
                } => {
                    self.yt_downloading.remove(&video_id);
                    if result.is_ok() {
                        self.yt_downloaded.insert(video_id);
                    }
                    self.hitboxes.invalidate();
                    // A completed download changes the library even if the account changed.
                    if let Ok((_, folder)) = &result {
                        refresh_library |= self.roots.iter().any(|root| folder.starts_with(root));
                    }
                    if generation == self.ytm.session_generation {
                        match result {
                            Ok((title, path)) => {
                                self.set_status(format!("Скачано: {title} → {}", path.display()))
                            }
                            Err(message) => self.set_status(message),
                        }
                    }
                }
                StreamResult::YtHelperInstalled(path) => {
                    self.ytm.helper_installing = false;
                    self.ytm.helper_error = None;
                    self.ytm.capabilities.helper = true;
                    self.ytm.capabilities.runtime = find_js_runtime();
                    self.ytm.playback_error = None;
                    self.set_status(format!("yt-dlp установлен: {}", path.display()));
                }
                StreamResult::RadioSearchDone(stations) => {
                    self.radio_busy = false;
                    self.radio_loaded_once = true;
                    // Put user favorites first, then search results (deduped by uuid)
                    let mut combined = self.config.favorite_stations.clone();
                    let fav_ids: HashSet<String> =
                        combined.iter().map(|s| s.uuid.clone()).collect();
                    for s in stations {
                        if !fav_ids.contains(&s.uuid) {
                            combined.push(s);
                        }
                    }
                    self.radio_stations = combined;
                    self.radio_selected = 0;
                    self.radio_scroll = 0;
                }
                StreamResult::YtHelperFailed(message) => {
                    self.ytm.helper_installing = false;
                    self.ytm.helper_error = Some(message.clone());
                    self.set_status(message);
                }
                StreamResult::LameInstalled(path) => {
                    self.ytm.lame_installing = false;
                    self.ytm.lame_error = None;
                    self.ytm.capabilities.lame = true;
                    self.hitboxes.invalidate();
                    self.set_status(format!("LAME установлен: {}", path.display()));
                }
                StreamResult::LameFailed(message) => {
                    self.ytm.lame_installing = false;
                    self.ytm.lame_error = Some(message.clone());
                    self.hitboxes.invalidate();
                    self.set_status(message);
                }
                StreamResult::RadioSearchFailed(message) => {
                    self.radio_busy = false;
                    self.set_status(message);
                }
            }
        }
        if refresh_library {
            self.start_library_scan();
        }

        if let Some((_, ts)) = &self.status_msg
            && ts.elapsed().as_secs() >= 5
        {
            self.status_msg = None;
        }

        // Drain audio events
        while let Ok(evt) = self.audio.evt_rx.try_recv() {
            match evt {
                AudioEvent::Opened { request_id, .. } => self.handle_opened(request_id),
                AudioEvent::TrackChanged {
                    track_id,
                    transition,
                    ..
                } => {
                    if self.handle_gapless(transition, track_id) {
                        self.prime_next_track();
                    }
                }
                AudioEvent::Ended {
                    track_id,
                    request_id,
                } => self.handle_end_event(request_id, track_id),
                AudioEvent::SourceExpired {
                    network,
                    request_id,
                    track_id,
                    position_ms,
                    autoplay,
                } => {
                    self.handle_expired(request_id, track_id, position_ms, autoplay, network);
                }
                AudioEvent::StreamMetadata { title } => {
                    if let Some(ref mut meta) = self.stream_now_playing
                        && self.snapshot.track_id == Some(meta.id)
                        && matches!(meta.source, TrackSource::LiveStream { .. })
                    {
                        if let Some((a, t)) = title.split_once(" - ") {
                            meta.artist = a.trim().to_string();
                            meta.title = t.trim().to_string();
                        } else {
                            meta.title = title;
                        }
                    }
                }
                AudioEvent::Error { message, .. } => {
                    self.set_status(message);
                }
                AudioEvent::SeekCompleted { request_id, .. } => {
                    self.handle_seek_completed(request_id)
                }
                AudioEvent::TransportChanged(_) => {}
                AudioEvent::DeviceConfirmed {
                    request_id,
                    format,
                    analysis,
                } => {
                    self.finish_device_switch(request_id, Some(format), Some(analysis), None);
                }
                AudioEvent::DeviceFailed {
                    request_id,
                    active,
                    analysis,
                    message,
                } => {
                    self.finish_device_switch(request_id, active, analysis, Some(message));
                }
            }
        }

        // The phone app unpacks Python and yt-dlp in the background after start.
        if cfg!(target_os = "android")
            && !self.ytm.capabilities.helper
            && crate::core::stream::youtube::launcher_ready()
        {
            self.ytm.capabilities.helper = true;
            self.ytm.capabilities.runtime = Some("quickjs");
        }

        if self.pending_device.is_none() && self.audio.take_stream_lost() {
            self.set_status("Аудиовыход пропал, подключаю заново");
            self.apply_selected_device(self.config.audio_device.clone());
        }

        let is_playing = self.snapshot.state == TransportState::Playing;
        self.cover
            .update(dt_secs, is_playing, self.config.cover_mode);

        // Request artwork whenever active track changes
        if let Some(tid) = self.snapshot.track_id
            && self.loaded_art_track != Some(tid)
        {
            self.loaded_art_track = Some(tid);
            if let Some(meta) = self.current_track().cloned() {
                let _ = self.art_req_tx.try_send(ArtRequest {
                    track_id: tid,
                    source: meta.source,
                });
            } else {
                self.cover.set_texture(
                    Arc::new(CoverTexture::procedural(tid)),
                    self.config.transition_particles,
                );
            }
        }

        // Apply loaded artwork if it matches the currently playing track
        while let Ok(loaded) = self.art_res_rx.try_recv() {
            if self.snapshot.track_id == Some(loaded.track_id)
                || self.loaded_art_track == Some(loaded.track_id)
            {
                self.cover
                    .set_texture(loaded.texture, self.config.transition_particles);
            }
        }

        // Request lyrics whenever active track changes
        if let Some(tid) = self.snapshot.track_id
            && self.loaded_lyrics_track != Some(tid)
        {
            self.loaded_lyrics_track = Some(tid);
            self.lyrics_scroll = 0;
            if let Some(meta) = self.current_track().cloned() {
                self.lyrics = LyricsState::Loading { track_id: tid };
                let _ = self.lyrics_req_tx.try_send(LyricsRequest {
                    track_id: tid,
                    source: meta.source,
                    artist: meta.artist,
                    title: meta.title,
                    album: meta.album,
                    duration_ms: meta.duration_ms,
                });
            }
        }

        // Apply loaded lyrics only if they still match the current track
        while let Ok(loaded) = self.lyrics_res_rx.try_recv() {
            if self.loaded_lyrics_track == Some(loaded.track_id) {
                self.lyrics = loaded.state;
            }
        }

        self.refresh_prefetch_near_eof();
        self.prefetch_mix();
        if self.analyze {
            self.analyzer.update(dt_secs, is_playing);
        }

        self.drain_library_events();
    }

    fn drain_library_events(&mut self) {
        let mut dirty = false;
        while let Ok(event) = self.library_rx.try_recv() {
            dirty |= self.apply_library_event(event);
        }
        if dirty {
            self.reindex_library();
        }
    }

    pub fn select_track_in_list(&mut self, id: TrackId) {
        let selected = if let Some(slot) = self.queue.original_slot_for_local(&self.visible_ids)
            && self.visible_ids.get(slot) == Some(&id)
        {
            self.local_rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.track.is_some())
                .nth(slot)
                .map(|(idx, _)| idx)
        } else if self
            .local_rows
            .get(self.selected_idx)
            .is_some_and(|row| row.track == Some(id))
        {
            Some(self.selected_idx)
        } else {
            self.local_rows.iter().position(|row| row.track == Some(id))
        };
        if let Some(idx) = selected {
            self.selected_idx = idx;
        }
    }

    /// Pause or resume without toggling (the phone's audio focus).
    pub fn set_playing(&mut self, playing: bool) {
        match (playing, self.snapshot.state) {
            (false, TransportState::Playing) | (true, TransportState::Paused) => {
                self.toggle_pause()
            }
            // A track still on its way must not start over a call or on the phone's speaker.
            (false, _) => self.hold_opening(),
            // The call is over before the track has even loaded.
            (true, _) => self.release_opening(),
        }
    }

    /// Fades the music to `gain` while another app speaks; 1.0 fades it back.
    pub fn duck(&mut self, gain: f32) {
        let _ = self.audio.cmd_tx.send(AudioCommand::Duck(gain));
    }

    pub fn toggle_pause(&mut self) {
        match self.snapshot.state {
            TransportState::Playing => {
                // The next track may be loading while this one still plays: it waits as well.
                self.hold_opening();
                let _ = self.audio.cmd_tx.send(AudioCommand::SetPaused(true));
            }
            TransportState::Paused => {
                self.release_opening();
                let _ = self.audio.cmd_tx.send(AudioCommand::SetPaused(false));
            }
            TransportState::Stopped => self.play_or_restart_queue(),
            TransportState::Buffering => {}
        }
    }

    pub fn seek_relative_ms(&mut self, delta_ms: i64) {
        if !self.snapshot.seekable {
            return;
        }
        let target = self
            .snapshot
            .position_ms
            .saturating_add_signed(delta_ms)
            .min(self.snapshot.duration_ms.unwrap_or(u64::MAX));
        self.seek_to_ms(target);
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        let next = (self.config.volume + delta).clamp(0.0, 1.0);
        self.config.volume = (next * 100.0).round() / 100.0;
        if self.mobile {
            // Past the queue of commands: a knob fills it while the audio thread waits for the network.
            self.audio.set_volume(self.config.volume);
        } else {
            let _ = self
                .audio
                .cmd_tx
                .send(AudioCommand::SetVolume(self.config.volume));
        }
        self.persist_later();
    }

    pub fn adjust_speed(&mut self, delta: f32) {
        self.set_speed(self.config.playback_speed + delta);
    }

    pub fn set_speed(&mut self, value: f32) {
        self.config.playback_speed = speed::clamp_speed(value);
        speed::set_speed(self.config.playback_speed);
        if self.playing_live_stream() {
            self.set_status("Скорость не меняется для радио: это живой эфир");
        }
        self.persist_later();
    }

    pub fn toggle_speed_pitch(&mut self) {
        self.config.speed_changes_pitch = !self.config.speed_changes_pitch;
        speed::set_change_pitch(self.config.speed_changes_pitch);
        self.hitboxes.invalidate();
        self.persist_config();
    }

    /// Track time → listening time at the current speed, for the clocks in the player
    /// (a 3:00 track at 0.75x lasts 4:00). Radio always plays at 1.0x.
    pub fn shown_ms(&self, track_ms: u64) -> u64 {
        if self.playing_live_stream() {
            return track_ms;
        }
        (track_ms as f64 / f64::from(speed::clamp_speed(self.config.playback_speed))).round() as u64
    }

    /// The other way round: a place on the listener's clock → track time.
    pub fn track_ms(&self, shown_ms: u64) -> u64 {
        if self.playing_live_stream() {
            return shown_ms;
        }
        (shown_ms as f64 * f64::from(speed::clamp_speed(self.config.playback_speed))).round() as u64
    }

    /// The current track streams from YouTube (it can be saved).
    pub fn playing_youtube(&self) -> bool {
        self.current_track()
            .is_some_and(|t| matches!(t.source, TrackSource::HttpVod { .. }))
    }

    fn playing_live_stream(&self) -> bool {
        self.current_track()
            .is_some_and(|t| matches!(t.source, TrackSource::LiveStream { .. }))
    }

    pub fn cycle_cover_mode(&mut self) {
        self.hitboxes.invalidate();
        self.config.cover_mode = self.config.cover_mode.next();
        self.persist_config();
    }

    pub fn cycle_glyph_palette(&mut self) {
        self.hitboxes.invalidate();
        self.config.glyph_palette = self.config.glyph_palette.next();
        self.graphics.invalidate();
        self.persist_config();
    }

    pub fn toggle_zen_hands(&mut self) {
        if !self.view_mode.is_centered_zen() || self.has_modal() {
            return;
        }
        self.zen_hands = !self.zen_hands;
        self.config.zen_hands = self.zen_hands;
        self.hitboxes.invalidate();
        self.graphics.invalidate();
        self.persist_config();
    }

    pub fn cycle_visualizer_mode(&mut self) {
        self.hitboxes.invalidate();
        self.config.visualizer_mode = self.config.visualizer_mode.next();
        self.persist_config();
    }

    pub fn cycle_player_view(&mut self) {
        if self.showing_ytm() {
            self.ytm.expanded = true;
            self.show_split();
            self.hitboxes.invalidate();
            return;
        }
        self.view_mode = self.view_mode.next();
        self.hitboxes.invalidate();
        if let Some(layout) = self.view_mode.zen_layout() {
            self.config.zen_layout = layout;
            self.persist_config();
        }
    }

    pub fn show_split(&mut self) {
        if self.view_mode != PlayerView::Split {
            self.view_mode = PlayerView::Split;
            self.hitboxes.invalidate();
        }
    }

    /// A text field has focus: a phone shows its on-screen keyboard.
    pub fn wants_keyboard(&self) -> bool {
        (self.search_focused && !self.has_modal())
            || (self.show_folder_picker && !self.mobile)
            || self.ytm.account.dialog.is_some()
    }

    pub fn has_modal(&self) -> bool {
        self.show_settings
            || self.show_folder_picker
            || self.show_help
            || self.ytm.account.dialog.is_some()
    }

    pub fn scroll_lyrics(&mut self, delta: isize) {
        if let LyricsState::Plain { lines, .. } = &self.lyrics {
            let max_s = lines.len().saturating_sub(1);
            self.lyrics_scroll =
                (self.lyrics_scroll as isize + delta).clamp(0, max_s as isize) as usize;
        }
    }

    pub fn cycle_sort(&mut self, reverse_dir_only: bool) {
        if reverse_dir_only {
            self.config.sort_dir = self.config.sort_dir.toggle();
        } else {
            self.config.sort_field = self.config.sort_field.next();
            self.config.sort_dir = match self.config.sort_field {
                SortField::DateAdded | SortField::Quality => SortDir::Desc,
                _ => SortDir::Asc,
            };
        }
        self.persist_config();
        self.reindex_library();
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.local_rows.is_empty() {
            self.selected_idx = 0;
            return;
        }
        let max_idx = self.local_rows.len() - 1;
        let next = (self.selected_idx as isize + delta).clamp(0, max_idx as isize) as usize;
        self.selected_idx = next;
    }

    pub fn open_folder_picker(&mut self) {
        self.hitboxes.invalidate();
        self.search_focused = false;
        self.folder_presets = suggested_music_folders();
        let initial_path = self
            .roots
            .first()
            .filter(|root| root.is_dir())
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.folder_input.set(&initial_path);
        self.folder_preset_idx = 0;
        self.folder_scroll = 0;
        self.folder_cache = None;
        self.show_folder_picker = true;
    }

    /// Phone folder browser: the folder it shows, taken from the path field.
    pub fn folder_browse_path(&self) -> PathBuf {
        let raw = self.folder_input.as_str().trim();
        let path = crate::config::expand_user_path(raw);
        if !raw.is_empty() && path.is_dir() {
            return path;
        }
        self.folder_places()
            .into_iter()
            .map(|(_, path)| path)
            .next()
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    /// Phone folder browser: quick places, shown above the list.
    pub fn folder_places(&self) -> Vec<(String, PathBuf)> {
        #[cfg(target_os = "android")]
        let places: Vec<(String, PathBuf)> = {
            let storage = PathBuf::from("/storage/emulated/0");
            vec![
                ("Память".to_owned(), storage.clone()),
                ("Music".to_owned(), storage.join("Music")),
                ("Download".to_owned(), storage.join("Download")),
            ]
        };
        #[cfg(not(target_os = "android"))]
        let places: Vec<(String, PathBuf)> = self
            .folder_presets
            .iter()
            .map(|(_, path)| {
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                (name, path.clone())
            })
            .collect();
        places
            .into_iter()
            .filter(|(_, path)| path.is_dir())
            .collect()
    }

    /// Phone folder browser: subfolders of the shown folder, hidden ones left out.
    pub fn folder_children(&mut self) -> Vec<String> {
        let path = self.folder_browse_path();
        if let Some((cached, dirs)) = &self.folder_cache
            && *cached == path
        {
            return dirs.clone();
        }
        let mut dirs: Vec<String> = std::fs::read_dir(&path)
            .map(|entries| {
                entries
                    .flatten()
                    .filter(|entry| entry.path().is_dir())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| !name.starts_with('.'))
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort_by_key(|name| name.to_lowercase());
        self.folder_cache = Some((path, dirs.clone()));
        dirs
    }

    pub fn folder_go(&mut self, path: PathBuf) {
        self.folder_input.set(&path.display().to_string());
        self.folder_scroll = 0;
        self.hitboxes.invalidate();
    }

    pub fn folder_enter(&mut self, index: usize) {
        if let Some(name) = self.folder_children().get(index) {
            let path = self.folder_browse_path().join(name);
            self.folder_go(path);
        }
    }

    pub fn folder_up(&mut self) {
        let path = self.folder_browse_path();
        if cfg!(target_os = "android") && path == std::path::Path::new("/storage/emulated/0") {
            return;
        }
        if let Some(parent) = path.parent() {
            self.folder_go(parent.to_path_buf());
        }
    }

    pub fn folder_scroll_by(&mut self, delta: isize) {
        let count = self.folder_children().len();
        self.folder_scroll = self
            .folder_scroll
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
        self.hitboxes.invalidate();
    }

    pub fn close_folder_picker(&mut self) {
        self.show_folder_picker = false;
        self.hitboxes.invalidate();
    }

    pub fn set_library_folder(&mut self, path: PathBuf) {
        let roots = match normalize_roots(&[path]) {
            Ok(roots) => roots,
            Err(message) => {
                self.set_status(message);
                return;
            }
        };
        self.roots = roots;
        self.persist_library_roots();
        self.reset_local_library();
        self.close_folder_picker();
        self.close_settings();
        self.start_library_scan();
        self.set_status(format!("Папка библиотеки: {}", self.roots[0].display()));
    }

    pub fn search_field(&self) -> &TextField {
        match self.active_tab {
            SourceTab::Local => self.local.search(),
            SourceTab::YouTube => &self.ytm.search,
            SourceTab::SoundCloud => &self.sc.search,
            SourceTab::Radio => &self.radio_search,
        }
    }

    pub fn search_field_mut(&mut self) -> &mut TextField {
        match self.active_tab {
            SourceTab::Local => self.local.search_mut(),
            SourceTab::YouTube => &mut self.ytm.search,
            SourceTab::SoundCloud => &mut self.sc.search,
            SourceTab::Radio => &mut self.radio_search,
        }
    }

    pub fn switch_tab(&mut self, tab: SourceTab) {
        let previous_tab = self.active_tab;
        self.hitboxes.invalidate();
        self.tab_views[previous_tab as usize] = self.view_mode;
        self.view_mode = self.tab_views[tab as usize];
        self.active_tab = tab;
        self.search_focused = false;
        if tab == SourceTab::YouTube {
            if previous_tab == tab {
                self.ytm.expanded = false;
                self.show_split();
            }
            self.start_ytm_browser();
        }
        if tab == SourceTab::Radio && !self.radio_loaded_once && !self.radio_busy {
            self.radio_busy = true;
            let _ = self.stream_req_tx.try_send(StreamRequest::RadioSearch {
                query: String::new(),
            });
        }
    }

    pub fn submit_search(&mut self) {
        self.search_focused = false;
        match self.active_tab {
            SourceTab::Local => self.play_selected(),
            SourceTab::YouTube => self.submit_ytm_search(),
            SourceTab::SoundCloud => self.submit_sc_search(),
            SourceTab::Radio => {
                let q = self.search_field().as_str().trim().to_string();
                self.radio_busy = true;
                let _ = self
                    .stream_req_tx
                    .try_send(StreamRequest::RadioSearch { query: q });
            }
        }
    }

    pub fn play_current_tab_selection(&mut self) {
        match self.active_tab {
            SourceTab::Local => self.play_selected(),
            SourceTab::YouTube => self.ytm_activate(),
            SourceTab::SoundCloud => self.sc_play_selected(),
            SourceTab::Radio => {
                if let Some(st) = self.radio_stations.get(self.radio_selected).cloned() {
                    let tid = hash_str(&format!("radio:{}", st.uuid));
                    let meta = TrackMeta {
                        id: tid,
                        source: TrackSource::LiveStream {
                            url: st.url_resolved.clone(),
                            station_name: st.name.clone(),
                            station_uuid: Some(st.uuid.clone()),
                        },
                        file_name: st.name.clone(),
                        title: st.name.clone(),
                        artist: format!("RADIO · {}", st.country),
                        album: "Radio".to_string(),
                        album_artist: None,
                        track_number: None,
                        disc_number: None,
                        duration_ms: None,
                        container: "live".to_string(),
                        codec: st.codec.clone(),
                        sample_rate: None,
                        channels: Some(2),
                        bit_depth: None,
                        bitrate_kbps: if st.bitrate > 0 {
                            Some(st.bitrate)
                        } else {
                            None
                        },
                        file_size: 0,
                        mtime_secs: 0,
                        first_seen_secs: 0,
                        search_haystack: String::new(),
                    };
                    self.set_status(format!("Подключение к радио: {}…", st.name));
                    self.start_queue(
                        vec![(tid, QueueSource::Radio(Box::new(meta)))],
                        0,
                        true,
                        None,
                        false,
                    );
                }
            }
        }
    }

    /// `D`: downloads the YouTube track that is playing now (from any tab or view); with nothing
    /// from YouTube playing, falls back to the card selected in the YouTube tab.
    pub fn download_selected_yt(&mut self) {
        // The SoundCloud list saves the row it points at. On the phone the button is in the
        // player and means the track that plays.
        if self.active_tab == SourceTab::SoundCloud
            && self.view_mode == PlayerView::Split
            && !self.mobile
        {
            self.sc_download_selected();
            return;
        }
        let playing = self
            .queue
            .current()
            .filter(|entry| self.snapshot.track_id == Some(entry.track_id))
            .and_then(|entry| match &entry.source {
                QueueSource::Ytm(item) => Some(item.clone()),
                _ => None,
            });
        let item = match playing {
            Some(item) => item,
            None if self.active_tab == SourceTab::YouTube => {
                let Some(YtmItem::Track { item, .. }) = self.ytm.selected().cloned() else {
                    return;
                };
                item
            }
            None => {
                self.set_status(
                    "Сейчас не играет трек с YouTube или SoundCloud — нечего скачивать",
                );
                return;
            }
        };
        self.download_yt_item(item);
    }

    /// Saves one YouTube track into the library folder (the phone's per-track button).
    pub fn download_yt_item(&mut self, item: crate::core::types::YtTrackItem) {
        if self.yt_downloading.contains(&item.id) {
            return;
        }
        // Android downloads the player's own stream: no yt-dlp there; SoundCloud needs none.
        if !self.ytm.capabilities.helper
            && !cfg!(target_os = "android")
            && !crate::core::soundcloud::is_soundcloud(&item)
        {
            self.set_status("Для скачивания нужен yt-dlp: открой вкладку YouTube (2) и нажми I");
            return;
        }
        let Some(dest) = self.roots.first().cloned() else {
            self.set_status("Сначала выбери папку библиотеки (O → C)");
            return;
        };
        if self.config.download_mp3 && !self.ytm.capabilities.lame {
            self.set_status(
                "Для mp3 нужен LAME: Настройки (O) → L, или переключи формат на opus (F)",
            );
            return;
        }
        self.set_status(format!("Скачиваю «{}» в {}...", item.title, dest.display()));
        self.yt_downloading.insert(item.id.clone());
        self.hitboxes.invalidate();
        let _ = self.stream_req_tx.try_send(StreamRequest::YtDownload {
            session: self.ytm.account.session.clone(),
            generation: self.ytm.session_generation,
            item,
            dest_dir: dest,
            mp3: self.config.download_mp3,
        });
    }

    /// Rescans the library folders so newly added or downloaded files show up without a restart.
    pub fn refresh_local_library(&mut self) {
        if self.roots.is_empty() {
            self.set_status("Папка библиотеки не выбрана (O → C)");
            return;
        }
        self.start_library_scan();
        self.set_status("Обновляю список треков…");
    }

    pub fn install_lame(&mut self) {
        if self.ytm.lame_installing || self.ytm.capabilities.lame {
            return;
        }
        self.ytm.lame_error = None;
        if self
            .stream_req_tx
            .try_send(StreamRequest::InstallLame)
            .is_ok()
        {
            self.ytm.lame_installing = true;
            self.hitboxes.invalidate();
            self.set_status("Скачиваю mp3-кодировщик LAME с GitHub…");
        } else {
            self.ytm.lame_error = Some("Установщик занят. Попробуй ещё раз".into());
        }
    }

    /// `L` or the switch: covers ↔ text on the YouTube and SoundCloud tabs.
    pub fn toggle_stream_view(&mut self) {
        self.config.stream_view = self.config.stream_view.toggle();
        self.hitboxes.invalidate();
        self.persist_config();
    }

    pub fn toggle_download_format(&mut self) {
        self.config.download_mp3 = !self.config.download_mp3;
        self.hitboxes.invalidate();
        self.persist_config();
    }

    /// Phone: the host checks GitHub and installs; switching it on checks at once.
    pub fn toggle_auto_update(&mut self) {
        self.config.auto_update = !self.config.auto_update;
        if self.config.auto_update {
            self.platform_request = Some("update-auto");
        }
        self.hitboxes.invalidate();
        self.persist_config();
    }

    pub fn set_theme(&mut self, theme: &str) {
        self.config.theme = theme.to_owned();
        self.platform_request = Some("theme");
        self.show_settings = false;
        self.hitboxes.invalidate();
        self.persist_config();
    }

    pub fn set_palette(&mut self, palette: &str) {
        self.config.palette = palette.to_owned();
        self.persist_config();
    }

    pub fn toggle_ui_sounds(&mut self) {
        self.config.ui_sounds = !self.config.ui_sounds;
        self.persist_config();
    }

    pub fn install_yt_dlp(&mut self) {
        if self.ytm.helper_installing || self.ytm.capabilities.helper {
            return;
        }
        self.ytm.playback_error = None;
        self.ytm.helper_error = None;
        if self
            .stream_req_tx
            .try_send(StreamRequest::YtInstallHelper)
            .is_ok()
        {
            self.ytm.helper_installing = true;
            self.set_status("Скачиваю официальный yt-dlp с GitHub…");
        } else {
            self.ytm.helper_error = Some("Установщик yt-dlp занят. Попробуй ещё раз".into());
        }
    }

    pub fn toggle_favorite_radio(&mut self) {
        if self.active_tab != SourceTab::Radio {
            return;
        }
        let Some(st) = self.radio_stations.get(self.radio_selected).cloned() else {
            return;
        };
        if let Some(pos) = self
            .config
            .favorite_stations
            .iter()
            .position(|f| f.uuid == st.uuid)
        {
            self.config.favorite_stations.remove(pos);
            self.set_status(format!("Убрано из избранного: {}", st.name));
        } else {
            self.config.favorite_stations.push(st.clone());
            self.set_status(format!("Добавлено в избранное ★: {}", st.name));
        }
        self.persist_config();
    }

    pub fn refresh_devices(&mut self) {
        self.audio_devices = list_output_devices();
        self.audio_devices.sort();
        self.audio_devices.dedup();
    }

    pub fn open_settings(&mut self) {
        self.refresh_devices();
        self.mobile_settings_scroll = 0;
        self.show_settings = true;
        self.hitboxes.invalidate();
    }

    pub fn close_settings(&mut self) {
        self.show_settings = false;
        self.hitboxes.invalidate();
    }

    pub fn active_device_selection(&self) -> Option<&str> {
        self.config.audio_device.as_deref().filter(|name| {
            self.snapshot
                .output_format
                .as_ref()
                .is_none_or(|output| output.device_name == *name)
        })
    }

    pub fn apply_selected_device(&mut self, device: Option<String>) {
        let mode = self
            .snapshot
            .output_format
            .as_ref()
            .map_or(self.config.output_mode, |out| out.mode);
        self.request_device(device, mode, false);
    }

    #[cfg(windows)]
    pub fn toggle_output_mode(&mut self) {
        let mode = match self
            .snapshot
            .output_format
            .as_ref()
            .map_or(self.config.output_mode, |out| out.mode)
        {
            OutputMode::Shared => OutputMode::Exclusive,
            OutputMode::Exclusive => OutputMode::Shared,
        };
        self.request_device(
            self.active_device_selection().map(str::to_owned),
            mode,
            true,
        );
    }

    fn request_device(&mut self, device: Option<String>, mode: OutputMode, mode_only: bool) {
        if self.pending_device.is_some() {
            self.set_status("Дождись завершения смены аудиовыхода");
            return;
        }
        let request_id = self.alloc_req();
        if let Err(error) = self.audio.cmd_tx.try_send(AudioCommand::SetDevice {
            request_id,
            device_name: device.clone(),
            mode,
        }) {
            self.set_status(format!("Не удалось запросить смену аудиовыхода: {error}"));
            return;
        }
        self.pending_device = Some(PendingDevice {
            request_id,
            device,
            mode_only,
            #[cfg(windows)]
            mode,
        });
        self.set_status("Переключаю аудиовыход…");
    }

    fn finish_device_switch(
        &mut self,
        request_id: RequestId,
        format: Option<crate::core::types::OutputFormatInfo>,
        analysis: Option<crate::core::types::AnalysisConsumer>,
        failure: Option<String>,
    ) {
        let Some(pending) = self
            .pending_device
            .take_if(|pending| pending.request_id == request_id)
        else {
            return;
        };
        if let (Some(format), Some(analysis)) = (&format, analysis) {
            self.analyzer = AudioAnalyzer::new(analysis, format.sample_rate);
        }
        self.snapshot.output_format = format.clone();

        if let Some(message) = failure {
            self.set_status(format!("Ошибка смены аудиовыхода: {message}"));
        } else if let Some(format) = format {
            // None continues to follow the system default on the next launch.
            self.config.audio_device = pending.device.map(|_| format.device_name.clone());
            self.config.output_mode = format.mode;
            self.persist_config();
            self.set_status(format!(
                "Вывод: {} · {:?} · {} Гц",
                format.device_name, format.mode, format.sample_rate
            ));
            self.refresh_prime_after_output_change();
        }
    }

    pub fn move_active_list(&mut self, delta: isize) {
        self.hitboxes.invalidate();
        match self.active_tab {
            SourceTab::Local => self.move_selection(delta),
            SourceTab::YouTube => self.ytm_move_grid(0, delta),
            SourceTab::SoundCloud => self.sc_move_rows(delta),
            SourceTab::Radio => {
                if !self.radio_stations.is_empty() {
                    let max_i = self.radio_stations.len() - 1;
                    self.radio_selected =
                        (self.radio_selected as isize + delta).clamp(0, max_i as isize) as usize;
                }
            }
        }
    }

    /// Phone layout: a swipe moves the list itself, not the selection.
    pub fn scroll_mobile_list(&mut self, delta: isize) {
        self.hitboxes.invalidate();
        let len = match self.active_tab {
            SourceTab::Local => self.local_rows.len(),
            SourceTab::Radio => self.radio_stations.len(),
            SourceTab::SoundCloud => self.sc.tracks.len(),
            SourceTab::YouTube => {
                self.ytm_move_grid(0, delta);
                return;
            }
        };
        let scroll = match self.active_tab {
            SourceTab::Local => &mut self.list_scroll,
            SourceTab::SoundCloud => &mut self.sc.scroll,
            _ => &mut self.radio_scroll,
        };
        *scroll = scroll
            .saturating_add_signed(delta)
            .min(len.saturating_sub(1));
        if self.active_tab == SourceTab::SoundCloud && self.sc.scroll + 24 >= len {
            self.sc_load_more();
        }
    }

    pub fn click_active_list_row(&mut self, row: usize) {
        match self.active_tab {
            SourceTab::Local => {
                let idx = self.list_scroll + row;
                if idx < self.local_rows.len() {
                    self.selected_idx = idx;
                    self.play_selected();
                }
            }
            SourceTab::YouTube => {}
            SourceTab::SoundCloud => {
                let idx = self.sc.scroll + row;
                if idx < self.sc.tracks.len() {
                    self.sc.selected = idx;
                    self.sc_play_selected();
                }
            }
            SourceTab::Radio => {
                let idx = self.radio_scroll + row;
                if idx < self.radio_stations.len() {
                    self.radio_selected = idx;
                    self.play_current_tab_selection();
                }
            }
        }
    }

    pub fn toggle_icon_set(&mut self) {
        self.config.icon_set = self.config.icon_set.toggle();
        self.persist_config();
    }

    /// Writes changed settings to disk now (the Android app may be killed without a shutdown).
    pub fn save_config(&mut self) {
        self.persist_config();
    }

    pub fn shutdown(&mut self) -> Option<&str> {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.persist_config();
        self.audio.shutdown();
        self.config_save_error.as_deref()
    }
}

fn hash_str(s: &str) -> TrackId {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::fft::FFT_SIZE;
    use crate::core::types::{AnalysisConsumer, GlyphPalette, OutputFormatInfo};
    use ringbuf::traits::{Producer, Split};
    use std::fs;

    struct TestConfigFile(PathBuf);

    impl TestConfigFile {
        fn create(config: &AppConfig) -> Self {
            let time = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join(format!(
                "device-config-{}-{}.json",
                std::process::id(),
                time.as_nanos()
            ));
            fs::write(&path, serde_json::to_vec(config).unwrap()).unwrap();
            Self(path)
        }

        fn read(&self) -> AppConfig {
            serde_json::from_slice(&fs::read(&self.0).unwrap()).unwrap()
        }
    }

    impl Drop for TestConfigFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
            let _ = fs::remove_file(self.0.with_extension("lock"));
        }
    }

    fn output(name: &str, sample_rate: u32, mode: OutputMode) -> OutputFormatInfo {
        OutputFormatInfo {
            device_name: name.into(),
            sample_rate,
            channels: 2,
            mode,
        }
    }

    fn analysis_tone(rate: u32) -> AnalysisConsumer {
        let (mut producer, consumer) = ringbuf::HeapRb::new(FFT_SIZE).split();
        for index in 0..FFT_SIZE {
            let sample = (std::f32::consts::TAU * 1300.0 * index as f32 / rate as f32).sin() * 0.6;
            producer.try_push((sample, sample)).unwrap();
        }
        consumer
    }

    #[test]
    fn zen_hands_defaults_off_and_persists_both_toggle_states() {
        let config: AppConfig = serde_json::from_str(r#"{"glyph_palette":"HalfBlock"}"#).unwrap();
        assert!(!config.zen_hands);
        assert_eq!(config.glyph_palette, GlyphPalette::HalfBlock);
        let file = TestConfigFile::create(&config);
        let (mut app, _, _) = App::for_test(config);
        app.test_config = ConfigTestTarget::File(file.0.clone());
        app.view_mode = PlayerView::CoverLyrics;
        app.toggle_zen_hands();
        let saved = file.read();
        assert!(saved.zen_hands);
        assert_eq!(saved.glyph_palette, GlyphPalette::HalfBlock);
        let (restored, _, _) = App::for_test(saved);
        assert!(restored.zen_hands);
        app.toggle_zen_hands();
        assert!(!file.read().zen_hands);
    }

    #[test]
    fn only_a_matching_confirmation_persists_actual_device_and_mode_and_reattaches_fft() {
        let mut config = AppConfig::default();
        config.audio_device = Some("Previous".into());
        let file = TestConfigFile::create(&config);
        let (mut app, commands, events) = App::for_test(config.clone());
        app.test_config = ConfigTestTarget::File(file.0.clone());
        app.audio.set_test_state(TransportState::Playing);

        app.apply_selected_device(Some("Requested".into()));
        let AudioCommand::SetDevice { request_id, .. } = commands.try_recv().unwrap() else {
            panic!("expected SetDevice")
        };
        assert_eq!(file.read(), config);

        let actual = output("Opened", 96_000, OutputMode::Exclusive);
        events
            .send(AudioEvent::DeviceConfirmed {
                request_id: request_id + 1,
                format: actual.clone(),
                analysis: analysis_tone(actual.sample_rate),
            })
            .unwrap();
        app.tick(0.1);
        assert!(app.pending_device.is_some());
        assert_eq!(file.read(), config);
        assert_eq!(app.analyzer.frame().energy, 0.0);

        events
            .send(AudioEvent::DeviceConfirmed {
                request_id,
                format: actual.clone(),
                analysis: analysis_tone(actual.sample_rate),
            })
            .unwrap();
        app.tick(0.1);
        assert!(app.pending_device.is_none());
        assert!(app.analyzer.frame().energy > 0.01);
        let mut expected =
            AudioAnalyzer::new(analysis_tone(actual.sample_rate), actual.sample_rate);
        assert_eq!(app.analyzer.frame().bands, expected.update(0.1, true).bands);
        assert_eq!(file.read().audio_device.as_deref(), Some("Opened"));
        assert_eq!(file.read().output_mode, OutputMode::Exclusive);
        assert_eq!(
            app.snapshot.output_format.as_ref().unwrap().sample_rate,
            96_000
        );
        assert!(matches!(
            commands.try_recv().unwrap(),
            AudioCommand::PrimeNext { .. }
        ));

        let confirmed = file.read();
        app.apply_selected_device(Some("Failed".into()));
        let AudioCommand::SetDevice {
            request_id, mode, ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected SetDevice")
        };
        assert_eq!(mode, OutputMode::Exclusive);
        events
            .send(AudioEvent::DeviceFailed {
                request_id,
                active: Some(actual),
                analysis: None,
                message: "устройство занято".into(),
            })
            .unwrap();
        app.tick(0.03);
        assert!(app.pending_device.is_none());
        assert_eq!(file.read(), confirmed);
        assert_eq!(app.config, confirmed);
        let active = app.snapshot.output_format.as_ref().unwrap();
        assert_eq!(active.device_name, "Opened");
        assert_eq!(active.mode, OutputMode::Exclusive);
        assert!(
            app.status_msg
                .as_ref()
                .unwrap()
                .0
                .contains("устройство занято")
        );
    }

    #[test]
    fn confirmed_system_default_keeps_following_the_default_device() {
        let mut config = AppConfig::default();
        config.audio_device = Some("Previous".into());
        let (mut app, commands, events) = App::for_test(config);
        app.apply_selected_device(None);
        let AudioCommand::SetDevice {
            request_id,
            device_name: None,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected system default request")
        };
        events
            .send(AudioEvent::DeviceConfirmed {
                request_id,
                format: output("Current default", 48_000, OutputMode::Shared),
                analysis: analysis_tone(48_000),
            })
            .unwrap();
        app.tick(0.03);
        assert_eq!(app.saved_config.audio_device, None);
        assert_eq!(
            app.snapshot.output_format.unwrap().device_name,
            "Current default"
        );
    }
}

/// Status messages also go to logcat (tag "music"), so problems can be read over adb.
#[cfg(test)]
mod stream_loss_tests {
    use super::*;
    use crate::config::AppConfig;

    #[test]
    fn a_lost_output_stream_is_reopened_on_the_selected_device() {
        let (mut app, commands, _events) = App::for_test(AppConfig::default());
        while commands.try_recv().is_ok() {}
        app.audio.lose_stream();
        app.tick(0.1);
        let reopened = std::iter::from_fn(|| commands.try_recv().ok()).any(|command| {
            matches!(
                command,
                AudioCommand::SetDevice {
                    device_name: None,
                    ..
                }
            )
        });
        assert!(reopened);
        assert!(app.pending_device.is_some());
        app.tick(0.1);
        assert!(!app.audio.take_stream_lost());
    }
}

#[cfg(target_os = "android")]
pub(crate) fn android_log(message: &str) {
    #[link(name = "log")]
    unsafe extern "C" {
        fn __android_log_write(
            priority: std::ffi::c_int,
            tag: *const std::ffi::c_char,
            text: *const std::ffi::c_char,
        ) -> std::ffi::c_int;
    }
    if let Ok(text) = std::ffi::CString::new(message) {
        // 4 = ANDROID_LOG_INFO.
        unsafe { __android_log_write(4, c"music".as_ptr(), text.as_ptr()) };
    }
}
