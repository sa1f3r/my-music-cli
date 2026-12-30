use super::App;
use crate::core::queue::{
    QueueEntry, QueueEntryId, QueueSource, QueueTransition, RadioContinuation, ResolveKey,
};
use crate::core::stream::http_source::EXPIRED_URL;
use crate::core::stream::youtube::{
    ResolveRequest, ResolveResponse, ResolvedSource, cached_resolved, invalidate_resolved,
    resolves_cheaply,
};
use crate::core::types::*;
use std::time::{Duration, Instant};

const PREFETCH_TTL: Duration = Duration::from_secs(120);
/// On a phone yt-dlp takes many seconds of CPU per track: with it the next one is prepared
/// this close to the end, so it never competes with the track the user just started.
const PHONE_PREFETCH_LEAD_MS: u64 = 75_000;
/// ...or once the current one has played this long: Next is then ready as well.
const PHONE_PREFETCH_AFTER_MS: u64 = 8_000;
/// A track that could not be prepared is not asked for again sooner than this.
const PREFETCH_RETRY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
struct OpenIntent {
    autoplay: bool,
    resume_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct Transport {
    active_open: Option<(RequestId, QueueEntryId)>,
    resolving: Option<(ResolveKey, OpenIntent)>,
    prefetch: Option<ResolveKey>,
    prefetched: Option<(ResolveKey, ResolvedSource, Instant)>,
    prefetch_failed: Option<(QueueEntryId, Instant)>,
    /// With one track on repeat: the one Next leads to, whose link was asked for as well.
    after_repeat: Option<QueueEntryId>,
    primed: Option<QueueTransition>,
    /// The source of this track was asked for again at this moment.
    retried: Option<Instant>,
    pending_seek: Option<RequestId>,
}

impl App {
    /// Stops YouTube playback (the account changed); SoundCloud plays on.
    pub(super) fn discard_ytm_playback(&mut self) {
        if self.queue.current().is_some_and(|entry| {
            matches!(&entry.source, QueueSource::Ytm(item) if !crate::core::soundcloud::is_soundcloud(item))
        })
        {
            self.revoke_prime();
            self.queue.replace(Vec::new(), 0, false);
            self.queue.is_mix = false;
            self.audio.set_queue_revision(self.queue.revision);
            self.transport = Transport::default();
            self.pending_stream_meta = None;
            self.stream_now_playing = None;
            self.lyrics = crate::core::lyrics::LyricsState::Idle;
            self.loaded_lyrics_track = None;
            self.loaded_art_track = None;
            self.cover = crate::core::art::CoverRenderer::new();
            self.graphics.invalidate();
            let _ = self.audio.cmd_tx.send(AudioCommand::Stop);
        }
    }

    pub(super) fn start_local_queue(&mut self, order: Vec<TrackId>, start: usize, ordered: bool) {
        let entries = order
            .into_iter()
            .map(|id| (id, QueueSource::Local))
            .collect();
        self.start_queue(entries, start, ordered, None, false);
    }

    pub(super) fn start_queue(
        &mut self,
        entries: Vec<(TrackId, QueueSource)>,
        start: usize,
        ordered: bool,
        continuation: Option<RadioContinuation>,
        mix: bool,
    ) {
        if start >= entries.len() {
            return;
        }
        self.revoke_prime();
        self.queue
            .replace(entries, start, self.config.shuffle && !ordered);
        self.queue.continuation = continuation;
        self.queue.is_mix = mix;
        self.ytm.reset_mix();
        self.audio.set_queue_revision(self.queue.revision);
        if matches!(
            self.queue.current().map(|entry| &entry.source),
            Some(QueueSource::Radio(_))
        ) {
            self.send_prime(None, None);
        }
        self.open_current(None);
    }

    /// Paused from outside before the track has started: it opens, but waits.
    pub(super) fn hold_opening(&mut self) {
        if let Some((_, intent)) = &mut self.transport.resolving {
            intent.autoplay = false;
        }
        if self.snapshot.state == TransportState::Buffering {
            let _ = self.audio.cmd_tx.send(AudioCommand::SetPaused(true));
        }
    }

    pub(super) fn release_opening(&mut self) {
        if let Some((_, intent)) = &mut self.transport.resolving {
            intent.autoplay = true;
        }
    }

    /// A track is on its way and will start by itself.
    pub(crate) fn opening(&self) -> bool {
        self.transport
            .resolving
            .is_some_and(|(_, intent)| intent.autoplay)
            || self.snapshot.state == TransportState::Buffering
    }

    fn send_prime(&self, playable: Option<Playable>, transition: Option<QueueTransition>) {
        let _ = self.audio.cmd_tx.send(AudioCommand::PrimeNext {
            playable,
            transition,
        });
    }

    fn send_playable(&mut self, entry: &QueueEntry, playable: Playable, intent: OpenIntent) {
        let request_id = self.alloc_req();
        self.transport.active_open = Some((request_id, entry.id));
        let _ = self.audio.cmd_tx.send(AudioCommand::Open {
            playable,
            autoplay: intent.autoplay,
            resume_ms: intent.resume_ms,
            request_id,
        });
    }

    fn open_current(&mut self, prepared: Option<ResolvedSource>) {
        self.transport = Transport::default();
        let Some(entry) = self.queue.current().cloned() else {
            return;
        };
        self.pending_stream_meta = None;
        let intent = OpenIntent {
            autoplay: true,
            resume_ms: self
                .resume_point
                .take()
                .filter(|(id, _)| *id == entry.id)
                .map(|(_, position)| position),
        };
        match &entry.source {
            QueueSource::Local => {
                self.select_track_in_list(entry.track_id);
                if let Some(playable) = self.local_track(entry.track_id).map(Playable::from) {
                    self.send_playable(&entry, playable, intent);
                }
            }
            QueueSource::Radio(meta) => {
                let playable = Playable::from(meta.as_ref());
                self.pending_stream_meta = Some(meta.as_ref().clone());
                self.send_playable(&entry, playable, intent);
            }
            QueueSource::Ytm(_) => {
                if let Some(resolved) = prepared {
                    self.open_resolved(&entry, resolved, intent);
                } else {
                    self.resolve_current(&entry, intent);
                }
            }
        }
        self.prefetch_mix();
    }

    fn resolve_key(&mut self, entry_id: QueueEntryId) -> ResolveKey {
        ResolveKey {
            request_id: self.alloc_req(),
            entry_id,
            queue_revision: self.queue.revision,
            session_generation: self.ytm.session_generation,
        }
    }

    fn resolve_current(&mut self, entry: &QueueEntry, intent: OpenIntent) {
        let QueueSource::Ytm(item) = &entry.source else {
            return;
        };
        let force_refresh = self.transport.retried.is_some();
        if !force_refresh {
            if let Some(resolved) = cached_resolved(&self.ytm.account.session, item) {
                self.transport.resolving = None;
                self.open_resolved(entry, resolved, intent);
                return;
            }
            self.set_status(format!("Загрузка потока: {}…", item.title));
        }
        let key = self.resolve_key(entry.id);
        self.transport.active_open = None;
        self.transport.resolving = Some((key, intent));
        if self
            .resolve_tx
            .try_send(ResolveRequest {
                session: self.ytm.account.session.clone(),
                key,
                item: item.clone(),
                force_refresh,
                ahead: false,
            })
            .is_err()
        {
            self.transport.resolving = None;
            self.playback_error("Resolver YouTube занят. Повтори запуск трека");
        }
    }

    fn open_resolved(&mut self, entry: &QueueEntry, resolved: ResolvedSource, intent: OpenIntent) {
        let ResolvedSource {
            item,
            source,
            duration_ms,
        } = resolved;
        let soundcloud = crate::core::soundcloud::is_soundcloud(&item);
        let container = match &source {
            TrackSource::HttpVod { ext, .. } if ext == crate::core::soundcloud::HLS_EXT => {
                "m4a".into()
            }
            TrackSource::HttpVod { ext, .. } => ext.clone(),
            _ => String::new(),
        };
        let meta = TrackMeta {
            id: entry.track_id,
            source,
            file_name: item.title.clone(),
            title: item.title,
            artist: item.artist,
            album: if soundcloud {
                "SoundCloud"
            } else {
                "YouTube Music"
            }
            .into(),
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms,
            container,
            codec: String::new(),
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps: None,
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack: String::new(),
        };
        let playable = Playable::from(&meta);
        self.pending_stream_meta = Some(meta);
        self.send_playable(entry, playable, intent);
    }

    pub(super) fn handle_resolve(&mut self, response: ResolveResponse) {
        let key = response.key;
        if key.queue_revision != self.queue.revision
            || key.session_generation != self.ytm.session_generation
        {
            return;
        }
        if let Some((_, intent)) = self
            .transport
            .resolving
            .filter(|(pending, _)| *pending == key)
        {
            let Some(entry) = self
                .queue
                .current()
                .filter(|entry| entry.id == key.entry_id)
                .cloned()
            else {
                return;
            };
            self.transport.resolving = None;
            match response.result {
                Ok(resolved) => self.open_resolved(&entry, resolved, intent),
                Err(message) => self.playback_error(&message),
            }
        } else if self.transport.prefetch == Some(key) {
            self.transport.prefetch = None;
            if response.result.is_err() {
                self.transport.prefetch_failed = Some((key.entry_id, Instant::now()));
            }
            if self
                .queue
                .next(self.config.repeat, true)
                .and_then(|pos| self.queue.entry(pos))
                .map(|entry| entry.id)
                == Some(key.entry_id)
                && let Ok(resolved) = response.result
            {
                self.transport.prefetched = Some((key, resolved, Instant::now()));
            }
        }
    }

    fn playback_error(&mut self, message: &str) {
        self.ytm.playback_error = Some(message.into());
        self.set_status(message);
    }

    fn current_audio_request(&self, request_id: RequestId) -> bool {
        self.queue
            .current()
            .is_some_and(|entry| self.transport.active_open == Some((request_id, entry.id)))
    }

    /// Phone: preparing the next track would compete with the one that has just started.
    fn phone_prefetch_waits(&self, next: &YtTrackItem) -> bool {
        cfg!(target_os = "android")
            && !resolves_cheaply(next)
            && self.snapshot.position_ms < PHONE_PREFETCH_AFTER_MS
            && self.snapshot.duration_ms.is_none_or(|duration| {
                duration.saturating_sub(self.snapshot.position_ms) > PHONE_PREFETCH_LEAD_MS
            })
    }

    fn prefetch_failed_lately(&self, entry: QueueEntryId) -> bool {
        self.transport
            .prefetch_failed
            .is_some_and(|(id, at)| id == entry && at.elapsed() < PREFETCH_RETRY)
    }

    /// One track on repeat: what plays at its end is that track, but Next leads to another one.
    /// Its link goes to the resolver's cache and its beginning is loaded, so that it starts at
    /// once; the answer itself is of no use here.
    fn prepare_next_behind_repeat(&mut self) {
        if self.config.repeat != RepeatMode::One
            || self.snapshot.state != TransportState::Playing
            || self.transport.active_open.is_none()
        {
            return;
        }
        // The resolver drops waiting work for newer work, so the repeated track comes first.
        if self.transport.prefetch.is_some()
            || self.transport.prefetched.is_none()
                && self.queue.current().is_some_and(|now| {
                    matches!(now.source, QueueSource::Ytm(_)) && !self.prefetch_failed_lately(now.id)
                })
        {
            return;
        }
        let Some(QueueEntry {
            id,
            source: QueueSource::Ytm(item),
            ..
        }) = self
            .queue
            .next(self.config.repeat, false)
            .and_then(|pos| self.queue.entry(pos))
            .filter(|entry| self.queue.current().is_some_and(|now| now.id != entry.id))
            .cloned()
        else {
            return;
        };
        if self.transport.after_repeat == Some(id) || self.phone_prefetch_waits(&item) {
            return;
        }
        let request = ResolveRequest {
            session: self.ytm.account.session.clone(),
            key: self.resolve_key(id),
            force_refresh: false,
            // SoundCloud keeps one opened stream, and the repeated track needs it.
            ahead: !crate::core::soundcloud::is_soundcloud(&item),
            item,
        };
        if self.prefetch_tx.try_send(request).is_ok() {
            self.transport.after_repeat = Some(id);
        }
    }

    pub(super) fn refresh_prefetch_near_eof(&mut self) {
        self.prepare_next_behind_repeat();
        if cfg!(target_os = "android")
            && self.transport.prefetch.is_none()
            && self.transport.prefetched.is_none()
            && self.transport.resolving.is_none()
            && self.snapshot.state == TransportState::Playing
            && self
                .queue
                .next(self.config.repeat, true)
                .and_then(|pos| self.queue.entry(pos))
                .is_some_and(|entry| {
                    matches!(&entry.source, QueueSource::Ytm(item) if !self.phone_prefetch_waits(item))
                        && !self.prefetch_failed_lately(entry.id)
                })
        {
            self.prime_next_track();
            return;
        }
        if self
            .transport
            .prefetched
            .as_ref()
            .is_some_and(|(_, resolved, time)| {
                time.elapsed() >= PREFETCH_TTL || !resolved.url_is_fresh()
            })
            && self.snapshot.state == TransportState::Playing
            && self.snapshot.duration_ms.is_some_and(|duration| {
                duration.saturating_sub(self.snapshot.position_ms) <= 20_000
            })
        {
            self.transport.prefetched = None;
            self.prime_next_track();
        }
    }

    pub(super) fn play_or_restart_queue(&mut self) {
        if let Some((_, intent)) = &mut self.transport.resolving {
            // Held by a call meanwhile: play it after all.
            intent.autoplay = true;
            return;
        }
        if self.queue.current().is_some() {
            self.revoke_prime();
            self.queue.revision += 1;
            self.open_current(None);
        } else {
            self.play_current_tab_selection();
        }
    }

    pub(super) fn handle_opened(&mut self, request_id: RequestId) {
        if self.current_audio_request(request_id) {
            // It plays: the place where it broke off is of no use any more.
            self.resume_point = None;
            if let Some(meta) = self.pending_stream_meta.take() {
                self.stream_now_playing = Some(meta);
            }
            self.prime_next_track();
        }
    }

    pub(super) fn handle_expired(
        &mut self,
        request_id: RequestId,
        track_id: TrackId,
        position_ms: u64,
        autoplay: bool,
        network: bool,
    ) {
        if !self.current_audio_request(request_id) {
            return;
        }
        let Some(entry) = self
            .queue
            .current()
            .filter(|entry| {
                entry.track_id == track_id && matches!(entry.source, QueueSource::Ytm(_))
            })
            .cloned()
        else {
            return;
        };
        self.transport.prefetch = None;
        self.transport.prefetched = None;
        if let QueueSource::Ytm(item) = &entry.source {
            invalidate_resolved(&self.ytm.account.session, item);
        }
        // «Играть» after a failure goes on from here, not from the beginning.
        self.resume_point = Some((entry.id, position_ms));
        let lately = |at: Instant| at.elapsed() < Duration::from_secs(60);
        if self.transport.retried.is_some_and(lately) {
            self.transport.active_open = None;
            self.playback_error(if network {
                "Связь пропала. Нажми «Играть», когда она вернётся"
            } else {
                EXPIRED_URL
            });
            return;
        }
        self.transport.retried = Some(Instant::now());
        self.set_status(if network {
            "Связь прервалась, продолжаю с того же места…"
        } else {
            "Обновляю ссылку на аудио…"
        });
        self.resolve_current(
            &entry,
            OpenIntent {
                autoplay,
                resume_ms: Some(position_ms),
            },
        );
    }

    pub(super) fn prime_next_track(&mut self) {
        let next = self.queue.next(self.config.repeat, true);
        let entry = next.and_then(|pos| self.queue.entry(pos)).cloned();
        match entry {
            Some(QueueEntry {
                track_id,
                source: QueueSource::Local,
                ..
            }) => {
                if self.transport.primed.is_some_and(|primed| {
                    next.and_then(|pos| self.queue.transition(pos, primed.token)) == Some(primed)
                }) {
                    return;
                }
                let playable = self.local_track(track_id).map(Playable::from);
                let token = self.alloc_req();
                let transition = next.and_then(|pos| self.queue.transition(pos, token));
                self.transport.primed = transition;
                self.send_prime(playable, transition);
            }
            Some(QueueEntry {
                id,
                source: QueueSource::Ytm(item),
                ..
            }) => {
                if self
                    .transport
                    .prefetch
                    .is_some_and(|key| key.entry_id == id)
                    || self
                        .transport
                        .prefetched
                        .as_ref()
                        .is_some_and(|(key, resolved, time)| {
                            key.entry_id == id
                                && time.elapsed() < PREFETCH_TTL
                                && resolved.url_is_fresh()
                        })
                    || self.phone_prefetch_waits(&item)
                    || self.prefetch_failed_lately(id)
                {
                    return;
                }
                let key = self.resolve_key(id);
                if self
                    .prefetch_tx
                    .try_send(ResolveRequest {
                        session: self.ytm.account.session.clone(),
                        key,
                        item,
                        force_refresh: false,
                        ahead: true,
                    })
                    .is_ok()
                {
                    self.transport.prefetch = Some(key);
                }
            }
            _ => {
                self.transport.primed = None;
                self.send_prime(None, None);
            }
        }
    }

    pub(super) fn handle_gapless(
        &mut self,
        transition: QueueTransition,
        track_id: TrackId,
    ) -> bool {
        if self.transport.primed != Some(transition)
            || transition.queue_revision != self.queue.revision
        {
            return false;
        }
        let Some(pos) = self.queue.next(self.config.repeat, true) else {
            return false;
        };
        let Some(entry) = self
            .queue
            .entry(pos)
            .filter(|entry| entry.id == transition.entry_id && entry.track_id == track_id)
        else {
            return false;
        };
        if let Some((request_id, _)) = self.transport.active_open {
            self.transport.active_open = Some((request_id, entry.id));
        }
        self.queue.move_to(pos);
        self.transport.primed = None;
        self.select_track_in_list(track_id);
        true
    }

    // Revoking permission and checking the acknowledgement settle the boundary with the callback
    // before navigation or shuffle changes the queue underneath an already consumed block.
    pub(super) fn revoke_prime(&mut self) {
        self.audio.set_queue_revision(self.queue.revision + 1);
        if let Some(transition) = self.transport.primed
            && self.audio.transition_consumed(transition.token)
            && let Some(entry) = self
                .queue
                .next(self.config.repeat, true)
                .and_then(|pos| self.queue.entry(pos))
        {
            self.handle_gapless(transition, entry.track_id);
        }
        self.transport.primed = None;
    }

    fn advance_to(&mut self, position: usize) {
        let Some(entry) = self.queue.move_to(position) else {
            return;
        };
        let prepared = self
            .transport
            .prefetched
            .take()
            .filter(|(key, resolved, time)| {
                key.entry_id == entry.id
                    && key.queue_revision == self.queue.revision
                    && key.session_generation == self.ytm.session_generation
                    && time.elapsed() < PREFETCH_TTL
                    && resolved.url_is_fresh()
            })
            .map(|(_, resolved, _)| resolved);
        self.queue.revision += 1;
        self.audio.set_queue_revision(self.queue.revision);
        self.open_current(prepared);
    }

    pub(super) fn handle_end_event(&mut self, request_id: RequestId, track_id: TrackId) {
        if self.current_audio_request(request_id)
            && self
                .queue
                .current()
                .is_some_and(|entry| entry.track_id == track_id)
        {
            self.transport.active_open = None;
            self.handle_track_ended();
        }
    }

    pub(super) fn handle_track_ended(&mut self) {
        self.revoke_prime();
        if let Some(pos) = self.queue.next(self.config.repeat, true) {
            self.advance_to(pos);
        } else {
            self.queue.revision += 1;
            self.wait_for_mix();
        }
    }

    pub fn next_track(&mut self) {
        if self.queue.current().is_none() {
            self.play_current_tab_selection();
            return;
        }
        self.revoke_prime();
        if let Some(pos) = self.queue.next(self.config.repeat, false) {
            self.advance_to(pos);
        } else {
            self.queue.revision += 1;
            self.reset_queue_requests();
        }
    }

    pub fn prev_track(&mut self) {
        if self.snapshot.position_ms > 3000
            && self.snapshot.seekable
            && matches!(
                self.snapshot.state,
                TransportState::Playing | TransportState::Paused
            )
        {
            self.seek_to_ms(0);
            return;
        }
        self.previous_in_queue();
    }

    /// Phone "previous" button: a tap rewinds the track to its start, a double tap goes
    /// to the previous track.
    pub fn tap_previous(&mut self) {
        let now = std::time::Instant::now();
        let double = self
            .mobile_prev_tap
            .is_some_and(|last| now.duration_since(last) < std::time::Duration::from_millis(500));
        if double {
            self.mobile_prev_tap = None;
            self.previous_in_queue();
        } else {
            self.mobile_prev_tap = Some(now);
            if self.snapshot.seekable && self.snapshot.track_id.is_some() {
                self.seek_to_ms(0);
            } else {
                self.previous_in_queue();
            }
        }
    }

    fn previous_in_queue(&mut self) {
        self.revoke_prime();
        if let Some(pos) = self.queue.previous() {
            self.advance_to(pos);
        } else {
            self.queue.revision += 1;
            self.reset_queue_requests();
        }
    }

    pub(super) fn reset_queue_requests(&mut self) {
        self.transport.prefetch = None;
        self.transport.prefetched = None;
        if let Some((_, intent)) = self.transport.resolving.take()
            && let Some(entry) = self.queue.current().cloned()
        {
            self.resolve_current(&entry, intent);
        } else if self.transport.active_open.is_some() {
            self.prime_next_track();
        }
    }

    pub fn seek_to_ms(&mut self, target_ms: u64) {
        if !self.snapshot.seekable || self.transport.resolving.is_some() {
            return;
        }
        self.revoke_prime();
        self.queue.revision += 1;
        self.transport.prefetch = None;
        self.transport.prefetched = None;
        let request_id = self.alloc_req();
        self.transport.pending_seek = Some(request_id);
        let _ = self.audio.cmd_tx.send(AudioCommand::Seek {
            target_ms,
            request_id,
        });
    }

    pub(super) fn handle_seek_completed(&mut self, request_id: RequestId) {
        if self.transport.pending_seek == Some(request_id) {
            self.transport.pending_seek = None;
            self.prime_next_track();
        }
    }

    pub(super) fn refresh_prime_after_output_change(&mut self) {
        self.revoke_prime();
        self.queue.revision += 1;
        if self.transport.resolving.is_some() {
            self.reset_queue_requests();
        } else {
            self.transport.prefetch = None;
            self.transport.prefetched = None;
            self.prime_next_track();
        }
    }

    pub fn toggle_shuffle(&mut self) {
        self.revoke_prime();
        self.config.shuffle = !self.config.shuffle;
        self.persist_config();
        self.queue.reshuffle(self.config.shuffle);
        self.reset_queue_requests();
    }

    pub fn cycle_repeat(&mut self) {
        self.revoke_prime();
        self.config.repeat = self.config.repeat.next();
        self.persist_config();
        self.queue.revision += 1;
        self.reset_queue_requests();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::audio::AudioEngine;
    use crate::core::library::tests::TestLibrary;
    use crate::core::queue::ytm_track_id;
    use crate::core::stream::http_source::tests::{Server, range, ranged_response, response};
    use crossbeam_channel::{Receiver, bounded};

    fn ytm(id: &str) -> (TrackId, QueueSource) {
        (
            ytm_track_id(id),
            QueueSource::Ytm(YtTrackItem {
                id: id.into(),
                webpage_url: format!("https://music.youtube.com/watch?v={id}"),
                title: id.into(),
                artist: "Artist".into(),
                duration_ms: None,
                thumbnail: None,
            }),
        )
    }

    fn resolved(request: ResolveRequest, url: &str) -> ResolveResponse {
        ResolveResponse {
            key: request.key,
            result: Ok(ResolvedSource {
                item: request.item,
                source: TrackSource::HttpVod {
                    url: url.into(),
                    ext: "wav".into(),
                    headers: vec![],
                    cover_url: None,
                },
                duration_ms: None,
            }),
        }
    }

    fn workers(app: &mut App) -> (Receiver<ResolveRequest>, Receiver<ResolveRequest>) {
        let (resolve, requested) = bounded(8);
        let (prefetch, prefetched) = bounded(8);
        app.resolve_tx = resolve;
        app.prefetch_tx = prefetch;
        (requested, prefetched)
    }

    fn opened(app: &mut App, audio: &Receiver<AudioCommand>) -> (RequestId, TrackId) {
        let AudioCommand::Open {
            request_id,
            playable,
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("expected Open")
        };
        app.handle_opened(request_id);
        (request_id, playable.track_id)
    }

    #[test]
    fn late_resolve_and_prefetch_are_ignored_and_eof_uses_prepared_source() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        let (requested, prefetched) = workers(&mut app);
        let first = "SampleID001";
        let second = "SampleID002";
        let third = "SampleID003";
        app.start_queue(
            vec![ytm(first), ytm(second), ytm(third)],
            0,
            false,
            None,
            false,
        );
        let stale_resolve = requested.try_recv().unwrap();
        app.next_track();
        let current = requested.try_recv().unwrap();

        app.handle_resolve(resolved(stale_resolve, "http://stale.invalid"));
        assert!(audio.try_recv().is_err());
        assert!(app.stream_now_playing.is_none());
        app.handle_resolve(resolved(current, "http://current.invalid"));
        let (open, playing) = opened(&mut app, &audio);
        assert_eq!(playing, ytm_track_id(second));
        let stale_prefetch = prefetched.try_recv().unwrap();
        app.toggle_shuffle();
        let next = prefetched.try_recv().unwrap();
        app.handle_resolve(resolved(stale_prefetch, "http://stale-prefetch.invalid"));
        assert!(app.transport.prefetched.is_none());
        assert_eq!(app.stream_now_playing.as_ref().unwrap().id, playing);

        app.switch_tab(SourceTab::YouTube);
        app.ytm.search.set("new query");
        app.submit_search();
        app.switch_tab(SourceTab::Local);
        assert_eq!(
            app.queue.track_ids(),
            [
                ytm_track_id(first),
                ytm_track_id(second),
                ytm_track_id(third)
            ]
        );
        assert_eq!(app.queue.position(), Some(1));

        app.handle_resolve(resolved(next, "http://prepared.invalid"));
        assert!(audio.try_recv().is_err());
        app.handle_end_event(open, playing);
        let AudioCommand::Open { playable, .. } = audio.try_recv().unwrap() else {
            panic!("expected prepared Open")
        };
        assert_eq!(playable.track_id, ytm_track_id(third));
        assert!(
            matches!(playable.source, TrackSource::HttpVod { url, .. } if url == "http://prepared.invalid")
        );
        assert!(requested.try_recv().is_err());
    }

    #[test]
    fn repeat_one_repeats_on_eof_and_manual_next_advances_an_occurrence() {
        let mut config = AppConfig::default();
        config.repeat = RepeatMode::One;
        let (mut app, audio, _) = App::for_test(config);
        let (requested, _) = workers(&mut app);
        let id = "SampleID001";
        app.start_queue(vec![ytm(id), ytm(id)], 0, true, None, false);
        let first = requested.try_recv().unwrap();
        let occurrence = first.key.entry_id;
        app.handle_resolve(resolved(first, "http://first.invalid"));
        let (open, playing) = opened(&mut app, &audio);
        app.handle_end_event(open, playing);
        let repeated = requested.try_recv().unwrap();
        assert_eq!(repeated.key.entry_id, occurrence);
        app.next_track();
        let next = requested.try_recv().unwrap();
        assert_ne!(next.key.entry_id, occurrence);
        assert_eq!(next.item.id, id);
        app.handle_resolve(resolved(repeated, "http://late.invalid"));
        assert!(audio.try_recv().is_err());
        assert_eq!(app.queue.position(), Some(1));
    }

    #[test]
    fn next_leaves_a_repeated_track_and_the_mode_goes_on_with_the_new_one() {
        let mut config = AppConfig::default();
        config.repeat = RepeatMode::One;
        let (mut app, audio, _) = App::for_test(config);
        let (requested, prepared) = workers(&mut app);
        let ids = ["SampleID001", "SampleID002"];
        app.start_queue(ids.map(ytm).into(), 0, true, None, false);
        for (id, other) in [(ids[0], ids[1]), (ids[1], ids[0]), (ids[0], ids[1])] {
            let request = requested.try_recv().unwrap();
            assert_eq!(request.item.id, id);
            app.handle_resolve(resolved(request, "http://now.invalid"));
            let (open, playing) = opened(&mut app, &audio);
            app.snapshot.state = TransportState::Playing;
            // The track itself for its next round, then the one behind Next, once.
            let again = prepared.try_recv().unwrap();
            assert_eq!(again.item.id, id);
            app.refresh_prefetch_near_eof();
            assert!(prepared.try_recv().is_err());
            // A phone asks for the repeated track later: the other one must not get ahead of it.
            let asked = app.transport.prefetch.take();
            app.prepare_next_behind_repeat();
            assert!(prepared.try_recv().is_err());
            app.transport.prefetch = asked;
            app.handle_resolve(resolved(again, "http://again.invalid"));
            app.refresh_prefetch_near_eof();
            assert_eq!(prepared.try_recv().unwrap().item.id, other);
            app.refresh_prefetch_near_eof();
            assert!(prepared.try_recv().is_err());

            app.handle_end_event(open, playing);
            let (_, repeated) = opened(&mut app, &audio);
            assert_eq!(repeated, playing);
            while prepared.try_recv().is_ok() {}
            // From the last track Next goes on with the first one.
            app.next_track();
            assert_eq!(app.config.repeat, RepeatMode::One);
        }
    }

    #[test]
    fn radio_clears_the_prime_and_rejects_previous_gapless_transition() {
        let fixture = TestLibrary::new();
        let local = fixture.track("first.mp3");
        let next = fixture.track("next.mp3");
        let (mut app, audio, events) = App::for_test(AppConfig::default());
        app.tracks_by_id.insert(local.id, local.clone());
        app.tracks_by_id.insert(next.id, next.clone());
        app.start_local_queue(vec![local.id, next.id], 0, true);
        let (old_open, _) = opened(&mut app, &audio);
        let AudioCommand::PrimeNext {
            transition: Some(transition),
            playable: Some(_),
        } = audio.try_recv().unwrap()
        else {
            panic!("expected a local prime")
        };

        app.radio_loaded_once = true;
        app.radio_stations.push(RadioStation {
            uuid: "fixture".into(),
            name: "Fixture Radio".into(),
            url_resolved: "https://radio.invalid/live".into(),
            tags: String::new(),
            country: String::new(),
            codec: "MP3".into(),
            bitrate: 128,
        });
        app.switch_tab(SourceTab::Radio);
        app.play_current_tab_selection();
        assert!(matches!(
            audio.try_recv().unwrap(),
            AudioCommand::PrimeNext {
                playable: None,
                transition: None
            }
        ));
        let (_, playing) = opened(&mut app, &audio);
        assert_eq!(app.queue.track_ids(), [playing]);
        assert!(matches!(
            app.queue.current().unwrap().source,
            QueueSource::Radio(_)
        ));
        assert!(matches!(
            audio.try_recv().unwrap(),
            AudioCommand::PrimeNext { playable: None, .. }
        ));
        events
            .send(AudioEvent::TrackChanged {
                transition,
                track_id: next.id,
                generation: 1,
                capabilities: SourceCapabilities::default(),
                source_format: SourceFormatInfo {
                    codec: "MP3".into(),
                    sample_rate: 48_000,
                    channels: 1,
                    bit_depth: None,
                },
            })
            .unwrap();
        events
            .send(AudioEvent::Ended {
                track_id: local.id,
                request_id: old_open,
            })
            .unwrap();
        app.tick(0.0);
        assert_eq!(app.queue.track_ids(), [playing]);
        assert_eq!(app.current_track().map(|track| track.id), None);
        assert_eq!(app.stream_now_playing.as_ref().unwrap().id, playing);
        assert!(audio.try_recv().is_err());
    }

    #[test]
    fn gapless_changes_occurrence_at_pcm_boundary_and_rejects_a_revoked_staged_block() {
        for revoke in [false, true] {
            let fixture = TestLibrary::new();
            let samples = 20 * crate::core::audio::BLOCK_FRAMES;
            let mut wav = wave_fixture();
            let size = (samples * 2) as u32;
            wav[4..8].copy_from_slice(&(36 + size).to_le_bytes());
            wav[40..44].copy_from_slice(&size.to_le_bytes());
            wav.truncate(44 + size as usize);
            let first = fixture.track("first.wav");
            let second = fixture.track("second.wav");
            let path = fixture.file("first.wav", &wav);
            let other = fixture.file("second.wav", &wav);
            assert_eq!(first.source, TrackSource::Local(path));
            assert_eq!(second.source, TrackSource::Local(other));

            let mut config = AppConfig::default();
            config.repeat = if revoke {
                RepeatMode::All
            } else {
                RepeatMode::Off
            };
            let (mut app, _, _) = App::for_test(config);
            let (audio, mut pull) = AudioEngine::for_stream_test();
            app.audio = audio;
            app.tracks_by_id.insert(first.id, first.clone());
            app.tracks_by_id.insert(second.id, second.clone());
            app.start_local_queue(vec![first.id, second.id], 0, true);
            let deadline = Instant::now() + Duration::from_secs(3);
            let marker = loop {
                app.tick(0.0);
                if let Some(transition) = app.transport.primed {
                    break transition;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            };
            for _ in 0..7 {
                let block = pull().unwrap();
                assert_eq!(block.track_id, first.id);
            }
            while !app.audio.transition_armed(marker.token) {
                assert!(Instant::now() < deadline, "prime was never staged");
                std::thread::sleep(Duration::from_millis(1));
            }
            app.tick(0.0);
            assert_eq!(app.queue.position(), Some(0));
            assert_eq!(app.snapshot.track_id, Some(first.id));
            if revoke {
                app.cycle_repeat();
                assert_eq!(app.config.repeat, RepeatMode::One);
            }
            let boundary = loop {
                app.tick(0.0);
                if let Some(block) = pull() {
                    if block.transition.is_some() || block.is_track_end {
                        break block;
                    }
                    assert_eq!(block.track_id, first.id);
                }
                assert!(Instant::now() < deadline, "no PCM boundary");
                std::thread::sleep(Duration::from_millis(1));
            };
            if revoke {
                assert_ne!(boundary.transition, Some(marker));
                assert_eq!(boundary.track_id, first.id);
                assert_eq!(app.queue.position(), Some(0));
            } else {
                assert_eq!(boundary.transition, Some(marker));
                assert_eq!(boundary.track_id, second.id);
                while app.queue.position() != Some(1) {
                    app.tick(0.0);
                    assert!(Instant::now() < deadline, "boundary was not confirmed");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    #[test]
    fn relative_seek_saturates_with_unknown_duration() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.snapshot.seekable = true;
        app.snapshot.duration_ms = None;
        app.snapshot.position_ms = 25_100;
        app.seek_relative_ms(10_000);
        app.seek_relative_ms(i64::MIN);
        app.snapshot.position_ms = u64::MAX - 10;
        app.seek_relative_ms(i64::MAX);
        for expected in [35_100, 0, u64::MAX] {
            assert!(
                matches!(audio.try_recv().unwrap(), AudioCommand::Seek { target_ms, .. } if target_ms == expected)
            );
        }
    }

    fn wave_fixture() -> Vec<u8> {
        let bytes = 9 * 48_000 * 2;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + bytes as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((bytes as u32).to_le_bytes());
        wav.resize(44 + bytes, 0);
        wav
    }

    fn check_signed_url_expiry(status: &str) {
        let data = wave_fixture();
        let status = status.to_owned();
        let server = Server::start(move |request| {
            let (start, _) = range(request);
            let fresh = request.starts_with("GET /audio?fresh ");
            let expired_page = if fresh { 2 } else { 1 };
            if start >= expired_page * 256 * 1024 {
                response(&status, "", &[])
            } else {
                ranged_response(&data, request)
            }
        });
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let (audio, mut pull) = AudioEngine::for_stream_test();
        app.audio = audio;
        let (requested, _) = workers(&mut app);
        app.start_queue(vec![ytm("SampleID001")], 0, true, None, false);
        let first = requested.try_recv().unwrap();
        let entry_id = first.key.entry_id;
        app.handle_resolve(resolved(first, &server.url));
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last_position = 0;
        let retry = loop {
            app.tick(0.0);
            if let Ok(request) = requested.try_recv() {
                break request;
            }
            while let Some(block) = pull() {
                last_position = block.end_ms;
            }
            assert!(Instant::now() < deadline, "expired range was not retried");
            std::thread::sleep(Duration::from_millis(1));
        };
        let (_, intent) = app.transport.resolving.unwrap();
        assert_eq!(retry.key.entry_id, entry_id);
        assert_eq!(intent.resume_ms, Some(last_position));
        assert!(
            last_position > 500,
            "expected playback before expiry: {last_position}"
        );

        app.handle_resolve(resolved(retry, &format!("{}?fresh", server.url)));
        let first_after_reopen = loop {
            app.tick(0.0);
            if let Some(block) = pull() {
                break block;
            }
            assert!(Instant::now() < deadline, "refreshed source never resumed");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(first_after_reopen.start_ms, last_position);
        loop {
            app.tick(0.0);
            if app.ytm.playback_error.as_deref() == Some(EXPIRED_URL) {
                break;
            }
            while pull().is_some() {}
            assert!(Instant::now() < deadline, "second expiry was not surfaced");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(requested.try_recv().is_err(), "more than one re-resolve");
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.starts_with("GET /audio?fresh "))
        );
    }

    #[test]
    fn a_queue_plays_through_without_a_hole_at_the_seams() {
        // A second and a half each; then a track shorter than what is decoded ahead.
        assert!(play_queue([280, 280, 280]) < 8, "silence inside the queue");
        play_queue([280, 60, 280]);
        play_queue([60, 60, 60]);
    }

    /// Plays three tracks of so many blocks on a device that takes them in real time. All of
    /// their sound must be heard, in order; returns how many blocks of silence were between.
    fn play_queue(lengths: [usize; 3]) -> usize {
        let fixture = TestLibrary::new();
        let tracks: Vec<_> = ["one.wav", "two.wav", "three.wav"]
            .into_iter()
            .zip(lengths)
            .map(|(name, blocks)| {
                let track = fixture.track(name);
                let mut wav = wave_fixture();
                let size = (blocks * crate::core::audio::BLOCK_FRAMES * 2) as u32;
                wav[4..8].copy_from_slice(&(36 + size).to_le_bytes());
                wav[40..44].copy_from_slice(&size.to_le_bytes());
                wav.resize(44 + size as usize, 0);
                fixture.file(name, &wav);
                track
            })
            .collect();
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let (audio, mut pull) = AudioEngine::for_stream_test_with(96);
        app.audio = audio;
        for track in &tracks {
            app.tracks_by_id.insert(track.id, track.clone());
        }
        app.start_local_queue(tracks.iter().map(|t| t.id).collect(), 0, true);
        let deadline = Instant::now() + Duration::from_secs(12);
        let (mut heard, mut places, mut dry) = (Vec::<(TrackId, usize)>::new(), Vec::new(), 0);
        loop {
            app.tick(0.0);
            if let Some(place) = app.queue.position()
                && places.last() != Some(&place)
            {
                places.push(place);
            }
            let mut over = false;
            // A phone's device takes a few blocks at once.
            for _ in 0..4 {
                match pull() {
                    Some(block) if block.is_track_end => over = heard.len() == 3,
                    Some(block) => match heard.last_mut() {
                        Some((id, count)) if *id == block.track_id => *count += 1,
                        _ => heard.push((block.track_id, 1)),
                    },
                    None if !heard.is_empty() && !over => dry += 1,
                    None => {}
                }
            }
            if over {
                break;
            }
            assert!(Instant::now() < deadline, "stuck: {heard:?} {places:?}");
            std::thread::sleep(Duration::from_millis(21));
        }
        let whole: Vec<_> = tracks.iter().map(|t| t.id).zip(lengths).collect();
        assert_eq!(heard, whole);
        assert_eq!(places, [0, 1, 2]);
        dry
    }

    #[test]
    fn a_call_during_loading_keeps_the_track_quiet() {
        let (mut app, commands, _) = App::for_test(AppConfig::default());
        let (requested, _) = workers(&mut app);
        app.start_queue(vec![ytm("SampleID001")], 0, true, None, false);
        let request = requested.try_recv().unwrap();
        app.set_playing(false);
        app.handle_resolve(resolved(request, "http://127.0.0.1:9/audio"));
        let autoplay = commands.try_iter().find_map(|command| match command {
            AudioCommand::Open { autoplay, .. } => Some(autoplay),
            _ => None,
        });
        assert_eq!(autoplay, Some(false));
    }

    #[test]
    fn a_pause_also_holds_the_next_track_that_is_still_loading() {
        let (mut app, _commands, _) = App::for_test(AppConfig::default());
        let (_requested, _) = workers(&mut app);
        app.start_queue(vec![ytm("SampleID001")], 0, true, None, false);
        // The track before it is still heard.
        app.snapshot.state = TransportState::Playing;
        app.set_playing(false);
        assert!(!app.transport.resolving.unwrap().1.autoplay);
        assert!(!app.opening());
        app.snapshot.state = TransportState::Stopped;
        app.set_playing(true);
        assert!(app.opening());
    }

    #[test]
    fn play_after_a_lost_connection_goes_on_from_the_same_place() {
        let (mut app, commands, _) = App::for_test(AppConfig::default());
        let (requested, _) = workers(&mut app);
        app.start_queue(vec![ytm("SampleID001")], 0, true, None, false);
        let track = app.queue.current().unwrap().track_id;
        let last_open = || {
            commands
                .try_iter()
                .filter_map(|command| match command {
                    AudioCommand::Open {
                        request_id,
                        resume_ms,
                        ..
                    } => Some((request_id, resume_ms)),
                    _ => None,
                })
                .last()
                .unwrap()
        };
        app.handle_resolve(resolved(
            requested.try_recv().unwrap(),
            "http://127.0.0.1:9/audio",
        ));
        let (first, _) = last_open();
        app.handle_expired(first, track, 61_000, true, true);
        app.handle_resolve(resolved(
            requested.try_recv().unwrap(),
            "http://127.0.0.1:9/audio",
        ));
        let (second, resume) = last_open();
        assert_eq!(resume, Some(61_000));
        // Still no network: this time it stops and says so.
        app.handle_expired(second, track, 62_000, true, true);
        assert!(app.ytm.playback_error.as_ref().unwrap().contains("Связь"));
        app.play_or_restart_queue();
        app.handle_resolve(resolved(
            requested.try_recv().unwrap(),
            "http://127.0.0.1:9/audio",
        ));
        assert_eq!(last_open().1, Some(62_000));
    }

    #[test]
    fn signed_403_reresolves_once_and_restores_position() {
        check_signed_url_expiry("403 Forbidden");
    }

    #[test]
    fn signed_410_reresolves_once_and_restores_position() {
        check_signed_url_expiry("410 Gone");
    }
}
