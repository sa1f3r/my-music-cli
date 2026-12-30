//! The SoundCloud tab: search or a pasted link fills a track list; Enter plays from the
//! selected track on (streamed, like YouTube), D saves the selected track.

use super::App;
use crate::core::queue::{QueueSource, ytm_track_id};
use crate::core::soundcloud::{self, ScPage, ScQuery, ScRequest, ScResponse, ScTrack};
use crate::ui::text_input::TextField;
use crossbeam_channel::{Receiver, Sender};

/// Rows left below the selection before the next page is fetched.
const PREFETCH_ROWS: usize = 8;

pub struct ScState {
    pub search: TextField,
    pub tracks: Vec<ScTrack>,
    pub selected: usize,
    pub scroll: usize,
    /// What the list shows: "Поиск: …", a playlist or a profile.
    pub title: String,
    pub busy: bool,
    pub error: Option<String>,
    /// Cards per row in the covers view (1 in the text view); set while drawing.
    pub columns: usize,
    /// First visible row of cards in the covers view.
    pub grid_scroll: usize,
    pub thumbnails: crate::core::ytm::thumbnails::ThumbnailLoader,
    next: Option<String>,
    generation: u64,
    tx: Sender<ScRequest>,
    rx: Receiver<ScResponse>,
}

impl Default for ScState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScState {
    pub fn new() -> Self {
        let (tx, rx) = soundcloud::spawn_worker();
        Self {
            search: TextField::default(),
            tracks: Vec::new(),
            selected: 0,
            scroll: 0,
            title: String::new(),
            busy: false,
            error: None,
            columns: 1,
            grid_scroll: 0,
            thumbnails: Default::default(),
            next: None,
            generation: 0,
            tx,
            rx,
        }
    }

    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }

    pub fn selected_track(&self) -> Option<&ScTrack> {
        self.tracks.get(self.selected)
    }

    fn send(&mut self, query: ScQuery) {
        self.generation += 1;
        self.error = None;
        self.busy = self
            .tx
            .try_send(ScRequest {
                generation: self.generation,
                query,
            })
            .is_ok();
        if !self.busy {
            self.error = Some("SoundCloud занят. Повтори запрос".into());
        }
    }

    fn apply(&mut self, page: ScPage) {
        self.next = page.next;
        if page.append {
            let known: std::collections::HashSet<u64> = self.tracks.iter().map(|t| t.id).collect();
            self.tracks
                .extend(page.tracks.into_iter().filter(|t| !known.contains(&t.id)));
        } else {
            self.title = page.title;
            self.tracks = page.tracks;
            self.selected = 0;
            self.scroll = 0;
            self.grid_scroll = 0;
            if self.tracks.is_empty() {
                self.error = Some("Ничего не найдено".into());
            }
        }
    }
}

impl App {
    pub(super) fn poll_soundcloud(&mut self) {
        while let Ok(response) = self.sc.rx.try_recv() {
            if response.generation != self.sc.generation {
                continue;
            }
            self.sc.busy = false;
            self.hitboxes.invalidate();
            match response.result {
                Ok(page) => self.sc.apply(page),
                Err(message) => {
                    self.set_status(message.clone());
                    self.sc.error = Some(message);
                }
            }
        }
    }

    /// Enter in the search field: a soundcloud.com link opens it, other text is searched.
    pub fn submit_sc_search(&mut self) {
        let text = self.sc.search.as_str().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let query = if soundcloud::is_soundcloud_url(&text) {
            ScQuery::Link(text)
        } else {
            ScQuery::Search(text)
        };
        self.sc.send(query);
        self.hitboxes.invalidate();
    }

    /// Up / down: a row of cards in the covers view, a line in the text view.
    pub fn sc_move_rows(&mut self, rows: isize) {
        self.sc_move(rows * self.sc.columns.max(1) as isize);
    }

    pub fn sc_move(&mut self, delta: isize) {
        if self.sc.tracks.is_empty() {
            return;
        }
        let last = self.sc.tracks.len() - 1;
        self.sc.selected = (self.sc.selected as isize + delta).clamp(0, last as isize) as usize;
        self.sc_load_more_if_near_end();
    }

    pub fn sc_select_last(&mut self) {
        self.sc.selected = self.sc.tracks.len().saturating_sub(1);
        self.sc_load_more_if_near_end();
    }

    fn sc_load_more_if_near_end(&mut self) {
        if self.sc.selected + PREFETCH_ROWS >= self.sc.tracks.len() {
            self.sc_load_more();
        }
    }

    /// The next page of the list, if there is one and nothing is loading.
    pub fn sc_load_more(&mut self) {
        if self.sc.busy {
            return;
        }
        if let Some(next) = self.sc.next.clone() {
            self.sc.send(ScQuery::More(next));
        }
    }

    /// Plays the list from the selected track on; full tracks only (previews are 30 s cuts).
    pub fn sc_play_selected(&mut self) {
        let Some((selected_id, preview)) = self.sc.selected_track().map(|t| (t.id, t.preview_only))
        else {
            return;
        };
        if preview {
            self.set_status("Это превью на 30 секунд: полный трек только с подпиской Go+");
        }
        let playable: Vec<&ScTrack> = self
            .sc
            .tracks
            .iter()
            .filter(|t| !t.preview_only || t.id == selected_id)
            .collect();
        let start = playable
            .iter()
            .position(|t| t.id == selected_id)
            .unwrap_or(0);
        let entries = playable
            .into_iter()
            .map(|track| {
                let item = track.queue_item();
                (ytm_track_id(&item.id), QueueSource::Ytm(item))
            })
            .collect();
        self.start_queue(entries, start, false, None, false);
    }

    pub fn sc_download_selected(&mut self) {
        if let Some(track) = self.sc.selected_track() {
            let item = track.queue_item();
            self.download_yt_item(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::types::{AudioCommand, SourceTab, TrackSource};
    use std::time::{Duration, Instant};

    fn wait(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
        let started = Instant::now();
        while !done(app) {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "timed out: {what}"
            );
            app.tick(0.05);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `cargo test soundcloud_tab_live -- --ignored`: search in the tab, Enter, and the audio
    /// engine is asked to open the track's HLS stream.
    #[test]
    #[ignore = "network"]
    fn soundcloud_tab_live_search_and_play() {
        let (mut app, commands, _events) = App::for_test(AppConfig::default());
        let (tx, rx) = crossbeam_channel::bounded(8);
        app.resolve_tx = crate::core::stream::youtube::spawn_resolver("sc-test", tx);
        app.resolve_rx = rx;

        app.switch_tab(SourceTab::SoundCloud);
        app.search_field_mut().set("deep house");
        app.submit_search();
        wait(&mut app, "search", |app| !app.sc.busy);
        assert!(app.sc.tracks.len() > 10, "{:?}", app.sc.error);
        assert!(app.sc.has_more());

        app.move_active_list(app.sc.tracks.len() as isize);
        assert!(app.sc.busy, "the end of the list fetches the next page");
        let first_page = app.sc.tracks.len();
        wait(&mut app, "next page", |app| !app.sc.busy);
        assert!(app.sc.tracks.len() > first_page);

        app.sc.selected = 0;
        app.play_current_tab_selection();
        let started = Instant::now();
        let playable = loop {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "no Open command"
            );
            app.tick(0.05);
            if let Ok(AudioCommand::Open { playable, .. }) = commands.try_recv() {
                break playable;
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let TrackSource::HttpVod { ext, url, .. } = &playable.source else {
            panic!("not a stream: {:?}", playable.source);
        };
        assert_eq!(ext, soundcloud::HLS_EXT);
        assert!(url.contains(".m3u8"), "{url}");
        assert_eq!(
            app.queue.current().map(|e| e.track_id),
            Some(playable.track_id)
        );
    }
}
