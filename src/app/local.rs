use super::App;
use crate::core::library::index::{
    AlbumKey, ArtistKey, FolderNode, LibraryIndex, deduplicated_track_ids, path_label,
};
use crate::core::library::playlists::{self, EntryId, EntrySource, PlaylistEntry};
use crate::core::library::{
    LibraryEvent, ScanUpdate, inspect_file, real_directory, regular_file, sanitize_text,
    search_fold, sort_tracks, spawn_library_scan, stable_track_id,
};
use crate::core::types::{SourceTab, TrackId, TrackMeta, TrackSource};
use crate::ui::text_input::TextField;
use crossbeam_channel::bounded;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocalView {
    #[default]
    Tracks,
    Albums,
    Artists,
    Folders,
}

impl LocalView {
    pub const ALL: [Self; 4] = [Self::Tracks, Self::Albums, Self::Artists, Self::Folders];

    pub fn label(self) -> &'static str {
        match self {
            Self::Tracks => "все треки",
            Self::Albums => "Альбомы",
            Self::Artists => "Исполнители",
            Self::Folders => "плейлисты",
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalLocation {
    Folder(PathBuf),
    Album(AlbumKey),
    Artist(ArtistKey),
    Imported(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalRowKey {
    Back,
    Open(LocalLocation),
    Track(TrackId),
    Entry(EntryId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStatus {
    Missing,
    Unsupported,
}

pub struct LocalRow {
    pub key: LocalRowKey,
    pub label: String,
    pub track: Option<TrackId>,
    pub status: Option<EntryStatus>,
}

impl LocalRow {
    fn open(location: LocalLocation, label: String) -> Self {
        Self {
            key: LocalRowKey::Open(location),
            label,
            track: None,
            status: None,
        }
    }

    fn track(id: TrackId) -> Self {
        Self {
            key: LocalRowKey::Track(id),
            label: String::new(),
            track: Some(id),
            status: None,
        }
    }
}

/// A row of the themed screens.
pub(crate) struct SkinRow {
    pub kind: &'static str,
    pub cover: Option<TrackId>,
    pub title: String,
    pub subtitle: String,
    pub duration_ms: Option<u64>,
    /// Position in `local_rows`.
    pub index: usize,
}

/// "1 трек", "3 трека", "12 треков".
fn counted(n: usize) -> String {
    let word = match (n % 10, n % 100) {
        (1, tail) if tail != 11 => "трек",
        (2..=4, tail) if !(12..=14).contains(&tail) => "трека",
        _ => "треков",
    };
    format!("{n} {word}")
}

fn matches_folded(text: &str, term: &str) -> bool {
    text.contains(term) || (text.contains(' ') && text.replace(' ', "").contains(term))
}

fn track_matches(track: &TrackMeta, terms: &[&str]) -> bool {
    let fields = [
        track.title.as_str(),
        &track.artist,
        track.album_artist.as_deref().unwrap_or(""),
        &track.album,
        &track.file_name,
    ]
    // Cached haystacks can predate the current normalization.
    .map(search_fold);
    terms
        .iter()
        .all(|term| fields.iter().any(|field| matches_folded(field, term)))
}

struct LocalFrame {
    location: LocalLocation,
    search: TextField,
}

#[derive(Default)]
pub struct LocalState {
    pub view: LocalView,
    search: [TextField; 4],
    navigation: Vec<LocalFrame>,
    index: LibraryIndex,
    directories: BTreeSet<PathBuf>,
    playlist_files: BTreeSet<PathBuf>,
    imported: Vec<PlaylistEntry>,
    external_tracks: HashMap<TrackId, TrackMeta>,
    scan_ids: HashSet<TrackId>,
    generation: u64,
    /// Changes whenever the listed rows are rebuilt.
    revision: u64,
    pub(super) cache_path: Option<PathBuf>,
}

impl LocalState {
    pub fn location(&self) -> Option<&LocalLocation> {
        self.navigation.last().map(|frame| &frame.location)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn depth(&self) -> usize {
        self.navigation.len()
    }

    pub fn search(&self) -> &TextField {
        self.navigation
            .last()
            .map_or(&self.search[self.view.index()], |frame| &frame.search)
    }

    pub fn search_mut(&mut self) -> &mut TextField {
        self.navigation
            .last_mut()
            .map_or(&mut self.search[self.view.index()], |frame| {
                &mut frame.search
            })
    }
}

impl App {
    pub(super) fn reset_local_library(&mut self) {
        self.tracks_by_id.clear();
        self.local.directories.clear();
        self.local.playlist_files.clear();
        self.local.navigation.clear();
        self.local.imported.clear();
        self.local_rows.clear();
        self.selected_idx = 0;
        self.list_scroll = 0;
    }

    pub(super) fn start_library_scan(&mut self) {
        self.scan_cancel.store(true, Ordering::Relaxed);
        self.scan_cancel = Arc::new(AtomicBool::new(false));
        self.local.generation += 1;
        self.local.scan_ids.clear();
        self.scanned_count = 0;
        self.scanning = !self.roots.is_empty();
        self.reindex_library();
        if self.scanning {
            let (tx, rx) = bounded(128);
            self.library_rx = rx;
            if let Err(error) = spawn_library_scan(
                self.roots.clone(),
                self.local.generation,
                self.local.cache_path.clone(),
                tx,
                self.scan_cancel.clone(),
            ) {
                self.scanning = false;
                self.set_status(format!("Не удалось запустить сканирование ({error})"));
            }
        }
    }

    pub(super) fn apply_library_event(&mut self, event: LibraryEvent) -> bool {
        if event.generation != self.local.generation {
            return false;
        }
        match event.update {
            ScanUpdate::CacheLoaded(tracks) => {
                for track in tracks {
                    self.tracks_by_id.entry(track.id).or_insert(track);
                }
            }
            ScanUpdate::Batch(batch) => {
                for track in batch.tracks {
                    self.local.scan_ids.insert(track.id);
                    self.tracks_by_id.insert(track.id, track);
                }
                self.local.directories.extend(batch.directories);
                self.local.playlist_files.extend(batch.playlists);
                self.scanned_count = self.local.scan_ids.len();
            }
            ScanUpdate::Finished { errors, cacheable } => {
                self.tracks_by_id.retain(|id, track| {
                    self.local.scan_ids.contains(id)
                        && matches!(&track.source, TrackSource::Local(path) if regular_file(path))
                });
                self.local.directories.retain(|path| real_directory(path));
                self.local.playlist_files.retain(|path| regular_file(path));
                self.local.scan_ids.clear();
                self.scanned_count = self.tracks_by_id.len();
                self.scanning = false;
                // Only the app can publish the accepted generation to the cache.
                if cacheable && let Some(path) = &self.local.cache_path {
                    crate::core::library::save_cache_at(path, self.tracks_by_id.values().cloned());
                }
                if errors > 0 {
                    self.set_status(format!(
                        "Сканирование завершено: {} треков ({errors} пропущено)",
                        self.scanned_count
                    ));
                }
            }
        }
        true
    }

    pub(super) fn reindex_library(&mut self) {
        self.all_tracks = self.tracks_by_id.values().cloned().collect();
        sort_tracks(
            &mut self.all_tracks,
            self.config.sort_field,
            self.config.sort_dir,
        );
        self.local.index = LibraryIndex::build(
            &self.roots,
            &self.local.directories,
            &self.local.playlist_files,
            &self.all_tracks,
        );
        let unique = deduplicated_track_ids(&self.roots, &self.all_tracks);
        self.all_tracks.retain(|track| unique.contains(&track.id));
        self.rebuild_library_view();
    }

    pub fn switch_local_view(&mut self, view: LocalView) {
        if view != self.local.view {
            self.local.view = view;
            self.local.navigation.clear();
            self.local.imported.clear();
            self.reset_local_selection();
        }
    }

    fn reset_local_selection(&mut self) {
        self.selected_idx = 0;
        self.list_scroll = 0;
        self.local_rows.clear();
        self.rebuild_library_view();
    }

    pub fn local_track(&self, id: TrackId) -> Option<&TrackMeta> {
        self.tracks_by_id
            .get(&id)
            .or_else(|| self.local.external_tracks.get(&id))
    }

    fn folder_rows(folder: &FolderNode) -> impl Iterator<Item = LocalRow> + '_ {
        folder
            .children
            .iter()
            .map(|path| LocalRow::open(LocalLocation::Folder(path.clone()), path_label(path)))
            .chain(folder.playlists.iter().map(|path| {
                LocalRow::open(LocalLocation::Imported(path.clone()), path_label(path))
            }))
    }

    pub fn rebuild_library_view(&mut self) {
        self.hitboxes.invalidate();
        let selection = self
            .local_rows
            .get(self.selected_idx)
            .map(|row| row.key.clone());
        let index = &self.local.index;
        let mut rows = Vec::new();
        let location = self.local.location().cloned();
        if location.is_some() {
            rows.push(LocalRow {
                key: LocalRowKey::Back,
                label: "..".into(),
                track: None,
                status: None,
            });
        }
        let album_row = |key: &AlbumKey, count: usize| {
            let album = &index.albums[key];
            let label = if album.artist.is_empty() {
                format!("{} · {count} тр.", album.title)
            } else {
                format!("{} — {} · {count} тр.", album.title, album.artist)
            };
            LocalRow::open(LocalLocation::Album(key.clone()), label)
        };
        match location.as_ref() {
            None => match self.local.view {
                LocalView::Tracks => rows.extend(
                    self.all_tracks
                        .iter()
                        .map(|track| LocalRow::track(track.id)),
                ),
                LocalView::Albums => rows.extend(
                    index
                        .albums
                        .iter()
                        .map(|(key, album)| album_row(key, album.tracks.len())),
                ),
                LocalView::Artists => rows.extend(index.artists.iter().map(|(key, artist)| {
                    LocalRow::open(LocalLocation::Artist(key.clone()), artist.name.clone())
                })),
                LocalView::Folders => {
                    if let [root] = index.roots.as_slice() {
                        let folder = &index.folders[root];
                        rows.extend(Self::folder_rows(folder));
                        rows.extend(folder.tracks.iter().copied().map(LocalRow::track));
                    } else {
                        rows.extend(index.roots.iter().map(|path| {
                            LocalRow::open(
                                LocalLocation::Folder(path.clone()),
                                sanitize_text(&path.to_string_lossy()),
                            )
                        }));
                    }
                }
            },
            Some(LocalLocation::Folder(path)) => {
                if let Some(folder) = index.folders.get(path) {
                    rows.extend(Self::folder_rows(folder));
                    rows.extend(folder.tracks.iter().copied().map(LocalRow::track));
                }
            }
            Some(LocalLocation::Album(key)) => {
                let tracks = match self
                    .local
                    .navigation
                    .iter()
                    .rev()
                    .nth(1)
                    .map(|frame| &frame.location)
                {
                    Some(LocalLocation::Artist(artist)) => index
                        .artists
                        .get(artist)
                        .and_then(|artist| artist.albums.get(key)),
                    _ => index.albums.get(key).map(|album| &album.tracks),
                };
                if let Some(tracks) = tracks {
                    rows.extend(tracks.iter().copied().map(LocalRow::track));
                }
            }
            Some(LocalLocation::Artist(key)) => {
                if let Some(artist) = index.artists.get(key) {
                    rows.extend(
                        artist
                            .albums
                            .iter()
                            .map(|(key, tracks)| album_row(key, tracks.len())),
                    );
                    rows.extend(artist.loose.iter().copied().map(LocalRow::track));
                }
            }
            Some(LocalLocation::Imported(_)) => {
                rows.extend(Self::playlist_rows(
                    &self.local.imported,
                    &self.tracks_by_id,
                    &mut self.local.external_tracks,
                ));
            }
        }

        let query = search_fold(self.local.search().as_str());
        let terms: Vec<_> = query.split_whitespace().collect();
        if !terms.is_empty() {
            rows.retain(|row| {
                if row.key == LocalRowKey::Back {
                    return true;
                }
                let label = search_fold(&row.label);
                let remaining: Vec<_> = terms
                    .iter()
                    .copied()
                    .filter(|term| !matches_folded(&label, term))
                    .collect();
                if remaining.is_empty() {
                    return true;
                }
                let matches_track = |id| {
                    self.local_track(id)
                        .is_some_and(|track| track_matches(track, &remaining))
                };
                match &row.key {
                    LocalRowKey::Open(LocalLocation::Album(key)) => {
                        let tracks = match &location {
                            Some(LocalLocation::Artist(artist)) => {
                                &index.artists[artist].albums[key]
                            }
                            _ => &index.albums[key].tracks,
                        };
                        tracks.iter().copied().any(matches_track)
                    }
                    LocalRowKey::Open(LocalLocation::Artist(key)) => {
                        let artist = &index.artists[key];
                        artist
                            .loose
                            .iter()
                            .chain(artist.albums.values().flatten())
                            .copied()
                            .any(matches_track)
                    }
                    _ => row.track.is_some_and(matches_track),
                }
            });
        }
        self.local.revision += 1;
        self.visible_ids = rows.iter().filter_map(|row| row.track).collect();
        self.selected_idx = selection
            .and_then(|key| rows.iter().position(|row| row.key == key))
            .unwrap_or_else(|| self.selected_idx.min(rows.len().saturating_sub(1)));
        self.local_rows = rows;
    }

    fn playlist_rows(
        entries: &[PlaylistEntry],
        scanned: &HashMap<TrackId, TrackMeta>,
        external: &mut HashMap<TrackId, TrackMeta>,
    ) -> Vec<LocalRow> {
        let empty_cache = HashMap::new();
        entries
            .iter()
            .map(|entry| {
                let track = entry.playable_path().and_then(|path| {
                    let id = stable_track_id(path);
                    if !scanned.contains_key(&id) && !external.contains_key(&id) {
                        external.insert(id, inspect_file(path, &empty_cache)?);
                    }
                    Some(id)
                });
                let status = match (&entry.source, track) {
                    (EntrySource::Unsupported(_), _) => Some(EntryStatus::Unsupported),
                    (_, None) => Some(EntryStatus::Missing),
                    _ => None,
                };
                LocalRow {
                    key: LocalRowKey::Entry(entry.id),
                    label: entry.label(),
                    track,
                    status,
                }
            })
            .collect()
    }

    pub fn local_breadcrumbs(&self) -> Vec<String> {
        std::iter::once(self.local.view.label().to_owned())
            .chain(self.local.navigation.iter().map(|frame| {
                match &frame.location {
                    LocalLocation::Folder(path) | LocalLocation::Imported(path) => path_label(path),
                    LocalLocation::Album(key) => self
                        .local
                        .index
                        .albums
                        .get(key)
                        .map(|album| album.title.clone())
                        .unwrap_or_default(),
                    LocalLocation::Artist(key) => self
                        .local
                        .index
                        .artists
                        .get(key)
                        .map(|artist| artist.name.clone())
                        .unwrap_or_default(),
                }
            }))
            .collect()
    }

    pub fn go_to_local_depth(&mut self, depth: usize) {
        if depth >= self.local.depth() {
            return;
        }
        let key = LocalRowKey::Open(self.local.navigation[depth].location.clone());
        self.local.navigation.truncate(depth);
        self.local.imported.clear();
        self.reset_local_selection();
        if let Some(idx) = self.local_rows.iter().position(|row| row.key == key) {
            self.selected_idx = idx;
        }
    }

    pub fn go_up_local(&mut self) {
        self.go_to_local_depth(self.local.depth().saturating_sub(1));
    }

    fn enter_local(&mut self, location: LocalLocation) {
        if let LocalLocation::Imported(path) = &location {
            match playlists::import(path) {
                Ok(entries) => self.local.imported = entries,
                Err(error) => {
                    self.set_status(format!("Не удалось открыть плейлист ({error})"));
                    return;
                }
            }
        }
        self.local.navigation.push(LocalFrame {
            location,
            search: TextField::default(),
        });
        self.reset_local_selection();
        self.selected_idx = usize::from(self.local_rows.len() > 1);
    }

    pub fn play_selected(&mut self) {
        if self
            .local_rows
            .get(self.selected_idx)
            .is_some_and(|row| matches!(row.key, LocalRowKey::Entry(_)))
        {
            self.rebuild_library_view();
        }
        let Some(row) = self.local_rows.get(self.selected_idx) else {
            return;
        };
        match &row.key {
            LocalRowKey::Back => self.go_up_local(),
            LocalRowKey::Open(location) => self.enter_local(location.clone()),
            LocalRowKey::Track(_) | LocalRowKey::Entry(_) => {
                if row.track.is_some() {
                    let pos = self.local_rows[..self.selected_idx]
                        .iter()
                        .filter(|row| row.track.is_some())
                        .count();
                    let ordered = matches!(row.key, LocalRowKey::Entry(_));
                    self.start_local_queue(self.visible_ids.clone(), pos, ordered);
                }
            }
        }
    }

    /// "Play all" of the themed screens: the open folder with its subfolders, or the listed tracks.
    pub fn play_all_rows(&mut self) {
        if matches!(self.local.location(), Some(LocalLocation::Folder(_))) {
            self.play_local_folder();
        } else if let Some(first) = self.local_rows.iter().position(|row| row.track.is_some()) {
            self.selected_idx = first;
            self.play_selected();
        }
    }

    /// The listed rows for the themed screens, without the ".." row.
    pub(crate) fn skin_rows(&self) -> Vec<SkinRow> {
        let index = &self.local.index;
        let artist_here = match self.local.location() {
            Some(LocalLocation::Artist(key)) => index.artists.get(key),
            _ => None,
        };
        let playable = |id: &TrackId| self.local_track(*id).is_some();
        self.local_rows
            .iter()
            .enumerate()
            .filter_map(|(position, row)| {
                let mut out = SkinRow {
                    kind: "track",
                    cover: row.track,
                    title: row.label.clone(),
                    subtitle: String::new(),
                    duration_ms: None,
                    index: position,
                };
                match &row.key {
                    LocalRowKey::Back => return None,
                    LocalRowKey::Track(_) | LocalRowKey::Entry(_) => {
                        if let Some(track) = row.track.and_then(|id| self.local_track(id)) {
                            out.title = track.title.clone();
                            out.subtitle = [track.artist.as_str(), track.album.as_str()]
                                .into_iter()
                                .filter(|part| !part.is_empty())
                                .collect::<Vec<_>>()
                                .join(" · ");
                            out.duration_ms = track.duration_ms;
                        } else {
                            out.kind = "missing";
                            out.subtitle = match row.status {
                                Some(EntryStatus::Unsupported) => "формат не поддерживается",
                                _ => "нет файла",
                            }
                            .into();
                        }
                    }
                    LocalRowKey::Open(LocalLocation::Album(key)) => {
                        let album = index.albums.get(key)?;
                        let tracks = artist_here
                            .and_then(|artist| artist.albums.get(key))
                            .unwrap_or(&album.tracks);
                        out.kind = "album";
                        out.title = album.title.clone();
                        out.subtitle = if album.artist.is_empty() {
                            counted(tracks.len())
                        } else {
                            format!("{} · {}", album.artist, counted(tracks.len()))
                        };
                        out.cover = tracks.iter().copied().find(playable);
                    }
                    LocalRowKey::Open(LocalLocation::Artist(key)) => {
                        let artist = index.artists.get(key)?;
                        let tracks = || artist.albums.values().flatten().chain(&artist.loose);
                        out.kind = "artist";
                        out.title = artist.name.clone();
                        out.subtitle = counted(tracks().count());
                        out.cover = tracks().copied().find(playable);
                    }
                    LocalRowKey::Open(LocalLocation::Folder(path)) => {
                        out.kind = "folder";
                        if let Some(folder) = index.folders.get(path) {
                            out.cover = folder.tracks.iter().copied().find(playable);
                        }
                        out.subtitle = "папка".into();
                    }
                    LocalRowKey::Open(LocalLocation::Imported(_)) => {
                        out.kind = "playlist";
                        out.subtitle = "плейлист".into();
                    }
                }
                Some(out)
            })
            .collect()
    }

    /// The open album, artist or folder for its page's header.
    pub(crate) fn skin_place(&self) -> Option<serde_json::Value> {
        let index = &self.local.index;
        let (kind, subtitle) = match self.local.location()? {
            LocalLocation::Album(key) => ("album", index.albums.get(key)?.artist.clone()),
            LocalLocation::Artist(_) => ("artist", String::new()),
            LocalLocation::Folder(_) => ("folder", String::new()),
            LocalLocation::Imported(_) => ("playlist", String::new()),
        };
        let tracks: Vec<_> = self
            .visible_ids
            .iter()
            .filter_map(|id| self.local_track(*id))
            .collect();
        Some(serde_json::json!({
            "kind": kind,
            "title": self.local_breadcrumbs().pop(),
            "subtitle": subtitle,
            "tracks": counted(tracks.len()),
            "cover": tracks.first().map(|track| track.id.to_string()),
            "duration": tracks.iter().filter_map(|track| track.duration_ms).sum::<u64>(),
        }))
    }

    pub fn play_local_folder(&mut self) {
        if self.active_tab != SourceTab::Local {
            return;
        }
        let Some(LocalLocation::Folder(path)) = self.local.location() else {
            return;
        };
        let mut queue = self.local.index.recursive_queue(path, &self.tracks_by_id);
        queue.retain(|id| {
            matches!(&self.tracks_by_id[id].source, TrackSource::Local(path) if regular_file(path))
        });
        if queue.is_empty() {
            self.set_status("В папке нет треков");
        } else {
            self.start_local_queue(queue, 0, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::library::{ScanBatch, tests::TestLibrary};
    use std::fs;

    #[test]
    fn finished_youtube_download_refreshes_the_library_without_leaving_the_current_folder() {
        let fixture = TestLibrary::new();
        let existing = fixture.track("Mix/Existing.mp3");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        app.tracks_by_id.insert(existing.id, existing.clone());
        app.reindex_library();
        app.switch_local_view(LocalView::Folders);
        app.enter_local(LocalLocation::Folder(fixture.0.join("Mix")));

        app.switch_tab(SourceTab::YouTube);
        let downloaded = fixture.track("Downloaded.m4a");
        let also_downloaded = fixture.track("Also downloaded.webm");
        let (results, receiver) = bounded(2);
        app.stream_res_rx = receiver;
        for (generation, track) in [
            (app.ytm.session_generation, &downloaded),
            (app.ytm.session_generation - 1, &also_downloaded),
        ] {
            results
                .send(crate::core::stream::youtube::StreamResult::YtDownload {
                    generation,
                    video_id: String::new(),
                    result: Ok((track.title.clone(), fixture.0.clone())),
                })
                .unwrap();
        }
        app.switch_tab(SourceTab::Local);
        app.tick(0.0);
        assert_eq!(app.local.generation, 1);
        while app.scanning {
            let event = app
                .library_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("library scan should finish");
            assert!(app.apply_library_event(event));
            app.reindex_library();
        }

        assert_eq!(app.local.depth(), 1);
        assert_eq!(app.visible_ids, [existing.id]);
        app.go_up_local();
        assert!(app.visible_ids.contains(&downloaded.id));
        assert!(app.visible_ids.contains(&also_downloaded.id));
    }

    fn finish_scan(app: &mut App) {
        while app.scanning {
            let event = app
                .library_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("library scan should finish");
            app.apply_library_event(event);
            app.reindex_library();
        }
    }

    #[test]
    fn refresh_key_picks_up_files_added_while_running() {
        let fixture = TestLibrary::new();
        let first = fixture.track("First.mp3");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        app.start_library_scan();
        finish_scan(&mut app);
        assert!(app.visible_ids.contains(&first.id));

        let added = fixture.track("Added later.mp3");
        assert!(!app.visible_ids.contains(&added.id));
        crate::ui::input::handle_event(
            &mut app,
            crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('г'), // u on the Russian layout
                crossterm::event::KeyModifiers::NONE,
            )),
        );
        finish_scan(&mut app);
        assert!(app.visible_ids.contains(&first.id));
        assert!(app.visible_ids.contains(&added.id));
    }

    #[test]
    fn d_downloads_the_playing_youtube_track_into_the_library_from_any_tab() {
        use crate::core::queue::QueueSource;
        use crate::core::stream::youtube::StreamRequest;
        use crate::core::ytm::model::{YtmItem, track};
        let fixture = TestLibrary::new();
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        let (requests, received) = bounded(4);
        app.stream_req_tx = requests;
        let YtmItem::Track { item, .. } = track(
            "PlayingID01",
            "Song".into(),
            "Artist".into(),
            None,
            None,
            None,
        ) else {
            unreachable!()
        };
        let tid = crate::core::queue::ytm_track_id(&item.id);
        app.queue
            .replace(vec![(tid, QueueSource::Ytm(item.clone()))], 0, false);
        app.snapshot.track_id = Some(tid);

        // Without yt-dlp nothing is requested.
        app.download_selected_yt();
        assert!(received.try_recv().is_err());

        app.ytm.capabilities.helper = true;
        for tab in [SourceTab::Local, SourceTab::Radio, SourceTab::YouTube] {
            app.switch_tab(tab);
            // One download per track at a time: forget the previous round's.
            app.yt_downloading.clear();
            app.download_selected_yt();
            // Opening the radio tab also queues a station search; skip it.
            let (got, dest_dir) = received
                .try_iter()
                .find_map(|request| match request {
                    StreamRequest::YtDownload { item, dest_dir, .. } => Some((item, dest_dir)),
                    _ => None,
                })
                .expect("expected a download request");
            assert_eq!(got.id, item.id);
            assert_eq!(dest_dir, fixture.0);
        }

        // Nothing from YouTube playing and not on the YouTube tab: nothing to download.
        app.snapshot.track_id = None;
        app.switch_tab(SourceTab::Local);
        app.download_selected_yt();
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn all_tracks_deduplication_does_not_hide_folder_playlist_copies() {
        let fixture = TestLibrary::new();
        let root = fixture.track("Song.mp3");
        let copy = fixture.track("Mix/song.mp3");
        let extra = fixture.track("Mix/Extra.flac");
        let nested = fixture.track("Mix/Nested/Song.mp3");
        let mut config = AppConfig::default();
        config.sort_field = crate::core::types::SortField::Title;
        config.sort_dir = crate::core::types::SortDir::Asc;
        config.shuffle = false;
        let (mut app, audio, _) = App::for_test(config);
        app.roots = vec![fixture.0.clone()];
        app.tracks_by_id
            .extend([&root, &copy, &extra, &nested].map(|track| (track.id, track.clone())));
        app.reindex_library();
        assert_eq!(app.visible_ids, [extra.id, root.id]);

        app.local.search_mut().set("sOnG");
        app.rebuild_library_view();
        assert_eq!(app.visible_ids, [root.id]);
        app.play_selected();
        assert_eq!(app.queue.track_ids(), [root.id]);
        assert!(matches!(
            audio.try_recv().unwrap(),
            crate::core::types::AudioCommand::Open { playable, .. } if playable.source == root.source
        ));

        app.switch_local_view(LocalView::Folders);
        assert_eq!(app.local_rows.len(), 2);
        assert_eq!(app.local_rows[0].label, "Mix");
        app.local.search_mut().set("son");
        app.rebuild_library_view();
        assert_eq!(app.visible_ids, [root.id]);
        app.local.search_mut().set("");
        app.rebuild_library_view();
        app.selected_idx = 0;
        app.play_selected();
        assert_eq!(app.visible_ids, [extra.id, copy.id]);
        assert_eq!(app.local_rows[0].key, LocalRowKey::Back);
        assert_eq!(app.local_rows[1].label, "Nested");
        app.play_local_folder();
        assert_eq!(app.queue.track_ids(), [extra.id, nested.id, copy.id]);
        app.selected_idx = 1;
        app.play_selected();
        assert_eq!(app.visible_ids, [nested.id]);
    }

    #[test]
    fn partial_search_uses_track_tags_in_all_local_views_with_old_cache() {
        let fixture = TestLibrary::new();
        let mut track = fixture.track("Мой-микс/live_take.mp3");
        track.title = "Don’t Stop (Ёлка)".into();
        track.artist = "AC/DC".into();
        track.album = "Back–in Black".into();
        track.album_artist = Some("The Band".into());
        track.search_haystack = "obsolete cached text".into();
        let other = fixture.track("Other.flac");
        let playlist = fixture.file("Вечерний_плейлист.m3u", b"");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        app.roots = vec![fixture.0.clone()];
        app.local.playlist_files.insert(playlist.clone());
        app.tracks_by_id
            .extend([track.clone(), other].map(|track| (track.id, track)));
        app.reindex_library();

        for query in [
            "don",
            "dont",
            "doN'T",
            "елка",
            "acdc",
            "ac dc",
            "ack-in",
            "live take",
            "the ban",
            "dont acdc елк",
        ] {
            app.local.search_mut().set(query);
            app.rebuild_library_view();
            assert_eq!(app.visible_ids, [track.id], "{query}");
        }

        app.switch_local_view(LocalView::Albums);
        app.local.search_mut().set("dont елк");
        app.rebuild_library_view();
        assert_eq!(app.local_rows.len(), 1);
        assert!(app.local_rows[0].label.starts_with("Back–in Black"));
        app.play_selected();
        assert_eq!(app.visible_ids, [track.id]);

        app.switch_local_view(LocalView::Artists);
        for query in ["back in", "dont елк"] {
            app.local.search_mut().set(query);
            app.rebuild_library_view();
            assert!(
                app.local_rows.iter().any(|row| row.label == "AC/DC"),
                "{query}"
            );
        }
        app.play_selected();
        app.local.search_mut().set("dont");
        app.rebuild_library_view();
        assert!(
            app.local_rows
                .iter()
                .any(|row| row.label.starts_with("Back–in Black"))
        );

        app.switch_local_view(LocalView::Folders);
        app.local.search_mut().set("вечер плей");
        app.rebuild_library_view();
        assert_eq!(app.local_rows.len(), 1);
        assert_eq!(
            app.local_rows[0].key,
            LocalRowKey::Open(LocalLocation::Imported(playlist))
        );
        app.local.search_mut().set("мой мик");
        app.rebuild_library_view();
        assert_eq!(app.local_rows.len(), 1);
        app.play_selected();
        app.local.search_mut().set("stop елк");
        app.rebuild_library_view();
        assert_eq!(app.visible_ids, [track.id]);
    }

    #[test]
    fn finish_prunes_cached_and_midscan_deletions_and_stale_generation_cannot_publish() {
        let fixture = TestLibrary::new();
        let cached = fixture.track("old/cached.mp3");
        let deleted = fixture.track("new/deleted.mp3");
        let retained = fixture.track("new/retained.mp3");
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let cache = fixture.0.join("library_cache.json");
        app.local.cache_path = Some(cache.clone());
        app.set_library_folder(fixture.0.join("old"));
        let obsolete = app.local.generation;
        app.set_library_folder(fixture.0.join("new"));
        let active = app.local.generation;
        assert_ne!(obsolete, active);
        let (tx, rx) = bounded(12);
        app.library_rx = rx;
        tx.send(LibraryEvent {
            generation: active,
            update: ScanUpdate::CacheLoaded(vec![cached.clone()]),
        })
        .unwrap();
        tx.send(LibraryEvent {
            generation: active,
            update: ScanUpdate::Batch(ScanBatch {
                tracks: vec![deleted.clone(), retained.clone()],
                ..ScanBatch::default()
            }),
        })
        .unwrap();
        app.drain_library_events();
        assert_eq!(app.local_rows.len(), 3);

        let TrackSource::Local(deleted_path) = deleted.source else {
            unreachable!()
        };
        fs::remove_file(deleted_path).unwrap();
        let finish = || ScanUpdate::Finished {
            errors: 0,
            cacheable: true,
        };
        for generation in [obsolete, active] {
            tx.send(LibraryEvent {
                generation,
                update: finish(),
            })
            .unwrap();
        }
        app.drain_library_events();
        let saved = fs::read(&cache).unwrap();
        assert_eq!(app.visible_ids, [retained.id]);
        assert!(!app.scanning);
        assert_eq!(app.scanned_count, 1);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&saved).unwrap()["tracks"][0]["id"],
            retained.id
        );
        tx.send(LibraryEvent {
            generation: obsolete,
            update: ScanUpdate::Batch(ScanBatch {
                tracks: vec![cached],
                ..ScanBatch::default()
            }),
        })
        .unwrap();
        tx.send(LibraryEvent {
            generation: obsolete,
            update: finish(),
        })
        .unwrap();
        app.drain_library_events();
        assert_eq!(app.visible_ids, [retained.id]);
        assert_eq!(fs::read(&cache).unwrap(), saved);
    }
}
