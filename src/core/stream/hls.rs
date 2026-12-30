//! HLS (VOD) playback: SoundCloud streams AAC in fragmented MP4 segments (an init segment plus
//! ~10 s media segments). Each segment is demuxed on its own by symphonia (init + segment form a
//! tiny complete file), while one decoder runs across all of them, so playback is gapless.
//! Segments are fetched a few ahead in the background; a seek jumps straight to the segment
//! that holds the target time instead of reading every fragment before it.

use crate::core::stream::http_source::EXPIRED_URL;
use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;
use symphonia::core::errors::{Error as SymError, Result as SymResult, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{
    FormatInfo, FormatOptions, FormatReader, MediaInfo, SeekMode, SeekTo, SeekedTo, Track,
    TrackType,
};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Metadata, MetadataLog, MetadataOptions};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as TsDuration, Time, TimeBase, Timestamp};
use url::Url;

/// Segments fetched ahead of the one playing.
pub const PLAYBACK_AHEAD: usize = 3;
const MAX_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub struct MediaPlaylist {
    /// `#EXT-X-MAP` (fragmented MP4); `None` for self-contained segments (MP3, ADTS).
    pub init: Option<String>,
    /// Segment URL and its length in seconds.
    pub segments: Vec<(String, f64)>,
}

impl MediaPlaylist {
    pub fn duration_secs(&self) -> f64 {
        self.segments.iter().map(|(_, d)| d).sum()
    }
}

enum Parsed {
    Media(MediaPlaylist),
    /// A master playlist: the variant to load instead.
    Variant(String),
}

fn parse(base: &Url, text: &str) -> Result<Parsed, String> {
    let join = |uri: &str| {
        base.join(uri.trim())
            .map(String::from)
            .map_err(|_| "Некорректная ссылка в HLS-плейлисте".to_string())
    };
    if !text.trim_start().starts_with("#EXTM3U") {
        return Err("Сервер вернул не HLS-плейлист".into());
    }
    let mut init = None;
    let mut segments = Vec::new();
    let mut pending: Option<f64> = None;
    let mut variant = false;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            let uri = rest
                .split_once("URI=\"")
                .and_then(|(_, tail)| tail.split_once('"'))
                .map(|(uri, _)| uri)
                .ok_or("HLS: EXT-X-MAP без URI")?;
            init = Some(join(uri)?);
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            let secs = rest.split(',').next().unwrap_or("").trim();
            pending = Some(secs.parse().map_err(|_| "HLS: некорректный EXTINF")?);
        } else if line.starts_with("#EXT-X-STREAM-INF") {
            variant = true;
        } else if line.starts_with("#EXT-X-KEY") && !line.contains("METHOD=NONE") {
            return Err("Зашифрованный HLS-поток не поддерживается".into());
        } else if !line.starts_with('#') {
            if variant {
                return Ok(Parsed::Variant(join(line)?));
            }
            let duration = pending.take().ok_or("HLS: сегмент без EXTINF")?;
            segments.push((join(line)?, duration));
        }
    }
    if segments.is_empty() {
        return Err("HLS-плейлист пуст".into());
    }
    Ok(Parsed::Media(MediaPlaylist { init, segments }))
}

fn http_error(error: ureq::Error) -> io::Error {
    match error {
        ureq::Error::StatusCode(403 | 410) => {
            io::Error::new(io::ErrorKind::PermissionDenied, EXPIRED_URL)
        }
        other => io::Error::other(format!("Ошибка HLS-потока: {other}")),
    }
}

/// One agent for every stream: segments go over the connections that are already open.
pub fn agent() -> ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(new_agent);
    AGENT.clone()
}

fn new_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_idle_age(Duration::from_secs(90))
        .ip_family(crate::core::ytm::innertube::ip_family())
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .user_agent("Mozilla/5.0")
        .build()
        .new_agent()
}

fn get_bytes(agent: &ureq::Agent, url: &str) -> io::Result<Vec<u8>> {
    let mut last = None;
    // Two retries for a dropped connection; an expired link is final.
    for _ in 0..3 {
        match agent.get(url).call() {
            Ok(mut response) => {
                let mut bytes = Vec::new();
                match response
                    .body_mut()
                    .as_reader()
                    .take(MAX_SEGMENT_BYTES)
                    .read_to_end(&mut bytes)
                {
                    Ok(_) => return Ok(bytes),
                    Err(error) => last = Some(error),
                }
            }
            Err(error) => {
                let error = http_error(error);
                if error.kind() == io::ErrorKind::PermissionDenied {
                    return Err(error);
                }
                last = Some(error);
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("Ошибка HLS-потока")))
}

/// Loads a media playlist, following a master playlist to its first variant.
pub fn load_playlist(agent: &ureq::Agent, url: &str) -> Result<MediaPlaylist, String> {
    let mut url = url.to_owned();
    for _ in 0..3 {
        let bytes = get_bytes(agent, &url).map_err(|e| e.to_string())?;
        let base = Url::parse(&url).map_err(|_| "Некорректная ссылка на HLS-плейлист")?;
        match parse(&base, &String::from_utf8_lossy(&bytes))? {
            Parsed::Media(playlist) => return Ok(playlist),
            Parsed::Variant(next) => url = next,
        }
    }
    Err("HLS: слишком много вложенных плейлистов".into())
}

type Fetched = Result<Arc<Vec<u8>>, (io::ErrorKind, String)>;

#[derive(Default)]
struct FetchState {
    done: HashMap<usize, Fetched>,
    pending: HashSet<usize>,
}

/// Downloads segments on background threads, keeping a few ahead of the one being read.
struct Fetcher {
    agent: ureq::Agent,
    ahead: usize,
    urls: Arc<Vec<String>>,
    state: Arc<(Mutex<FetchState>, Condvar)>,
}

impl Fetcher {
    fn request(&self, index: usize) {
        let (lock, _) = &*self.state;
        let mut state = lock.lock().unwrap();
        if index >= self.urls.len()
            || state.done.contains_key(&index)
            || !state.pending.insert(index)
        {
            return;
        }
        drop(state);
        let agent = self.agent.clone();
        let urls = Arc::clone(&self.urls);
        let shared = Arc::clone(&self.state);
        let spawned = std::thread::Builder::new()
            .name("hls-segment".into())
            .spawn(move || {
                let result = get_bytes(&agent, &urls[index])
                    .map(Arc::new)
                    .map_err(|e| (e.kind(), e.to_string()));
                let (lock, ready) = &*shared;
                let mut state = lock.lock().unwrap();
                state.pending.remove(&index);
                state.done.insert(index, result);
                ready.notify_all();
            });
        if spawned.is_err() {
            lock.lock().unwrap().pending.remove(&index);
        }
    }

    /// Segment `index`, waiting for it if needed; then starts fetching the ones after it. They
    /// do not take the line from the one that is waited for.
    fn get(&self, index: usize) -> io::Result<Arc<Vec<u8>>> {
        let bytes = self.wait(index)?;
        for ahead in index + 1..=index + self.ahead {
            self.request(ahead);
        }
        Ok(bytes)
    }

    /// Segment `index` alone; forgets the ones far behind or ahead (after a seek).
    fn wait(&self, index: usize) -> io::Result<Arc<Vec<u8>>> {
        self.request(index);
        let (lock, ready) = &*self.state;
        let mut state = lock.lock().unwrap();
        state
            .done
            .retain(|&k, _| k + 1 >= index && k <= index + self.ahead);
        loop {
            match state.done.get(&index) {
                Some(Ok(bytes)) => return Ok(Arc::clone(bytes)),
                Some(Err((kind, message))) => {
                    let error = io::Error::new(*kind, message.clone());
                    // A failed segment is tried again on the next read.
                    state.done.remove(&index);
                    return Err(error);
                }
                None if !state.pending.contains(&index) => {
                    drop(state);
                    self.request(index);
                    state = lock.lock().unwrap();
                }
                None => {
                    let (next, timeout) =
                        ready.wait_timeout(state, Duration::from_secs(60)).unwrap();
                    state = next;
                    if timeout.timed_out() && !state.done.contains_key(&index) {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "HLS-сегмент не загрузился",
                        ));
                    }
                }
            }
        }
    }
}

/// A symphonia format reader over a whole HLS media playlist.
pub struct HlsReader {
    fetcher: Fetcher,
    init: Arc<Vec<u8>>,
    hint_ext: Option<String>,
    /// Start of each segment, in seconds.
    starts: Vec<f64>,
    inner: Box<dyn FormatReader>,
    seg: usize,
    /// Start of the current segment in track timebase units; packets are shifted by it.
    base_ts: i64,
    /// End of the last packet handed out, so the next segment continues exactly there.
    next_ts: i64,
    time_base: TimeBase,
    tracks: Vec<Track>,
    media_info: MediaInfo,
    format_info: FormatInfo,
    metadata: MetadataLog,
}

fn sym_io(error: io::Error) -> SymError {
    SymError::IoError(error)
}

/// The stream of the next track, opened beforehand.
static WARM: Mutex<Option<(String, HlsReader)>> = Mutex::new(None);

/// Opens the stream of the next track beforehand: it then starts at once.
pub fn warm(url: &str) {
    if matches!(&*WARM.lock().unwrap(), Some((known, _)) if known == url) {
        return;
    }
    if let Ok(reader) = HlsReader::connect(url) {
        *WARM.lock().unwrap() = Some((url.to_owned(), reader));
    }
}

impl HlsReader {
    pub fn open(url: &str) -> Result<Self, String> {
        let ready = WARM.lock().unwrap().take_if(|(known, _)| known == url);
        match ready {
            Some((_, reader)) => Ok(reader),
            None => Self::connect(url),
        }
    }

    fn connect(url: &str) -> Result<Self, String> {
        let agent = agent();
        let playlist = load_playlist(&agent, url)?;
        Self::from_playlist(agent, playlist, PLAYBACK_AHEAD)
    }

    /// `ahead`: how many segments to fetch in advance (and at once).
    pub fn from_playlist(
        agent: ureq::Agent,
        playlist: MediaPlaylist,
        ahead: usize,
    ) -> Result<Self, String> {
        let total_secs = playlist.duration_secs();
        let hint_ext = playlist.init.is_none().then(|| {
            let path = playlist.segments[0].0.split('?').next().unwrap_or("");
            path.rsplit('.')
                .next()
                .unwrap_or("mp3")
                .to_ascii_lowercase()
        });
        let mut starts = Vec::with_capacity(playlist.segments.len());
        let mut at = 0.0;
        for (_, duration) in &playlist.segments {
            starts.push(at);
            at += duration;
        }
        let fetcher = Fetcher {
            agent,
            ahead,
            urls: Arc::new(playlist.segments.into_iter().map(|(url, _)| url).collect()),
            state: Arc::default(),
        };
        // Both are needed to start: they come at the same time.
        fetcher.request(0);
        let init = match &playlist.init {
            Some(url) => Arc::new(get_bytes(&fetcher.agent, url).map_err(|e| e.to_string())?),
            None => Arc::new(Vec::new()),
        };
        let first = fetcher.get(0).map_err(|e| e.to_string())?;
        let inner = open_segment(&init, &first, hint_ext.as_deref())
            .map_err(|e| format!("Формат HLS-потока не поддерживается: {e}"))?;
        let track = inner
            .default_track(TrackType::Audio)
            .ok_or("В HLS-потоке нет аудиодорожки")?
            .clone();
        let sample_rate = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .and_then(|p| p.sample_rate)
            .unwrap_or(44_100);
        let time_base = track
            .time_base
            .or_else(|| TimeBase::try_from_recip(sample_rate))
            .ok_or("HLS: нет шкалы времени")?;
        let total = time_base
            .calc_timestamp(Time::try_from_secs_f64(total_secs).unwrap_or_default())
            .map(|ts| ts.get().max(0) as u64);
        let mut track = track;
        track.time_base = Some(time_base);
        // The track's own length covers one segment only; the playlist knows the whole.
        track.num_frames = Some((total_secs * f64::from(sample_rate)).round() as u64);
        track.duration = total.map(TsDuration::new);
        let mut media_info = *inner.media_info();
        media_info.time_base = Some(time_base);
        media_info.duration = track.duration;
        Ok(Self {
            format_info: *inner.format_info(),
            fetcher,
            init,
            hint_ext,
            starts,
            inner,
            seg: 0,
            base_ts: 0,
            next_ts: 0,
            time_base,
            tracks: vec![track],
            media_info,
            metadata: MetadataLog::default(),
        })
    }

    /// The init segment (`#EXT-X-MAP`), empty for self-contained segments.
    pub fn init(&self) -> &[u8] {
        &self.init
    }

    fn ts_of(&self, secs: f64) -> i64 {
        self.time_base
            .calc_timestamp(Time::try_from_secs_f64(secs.max(0.0)).unwrap_or_default())
            .map(Timestamp::get)
            .unwrap_or(0)
    }

    fn switch_to(&mut self, index: usize, base_ts: i64) -> SymResult<()> {
        let bytes = self.fetcher.get(index).map_err(sym_io)?;
        self.inner = open_segment(&self.init, &bytes, self.hint_ext.as_deref())?;
        self.seg = index;
        self.base_ts = base_ts;
        self.next_ts = base_ts;
        Ok(())
    }
}

fn open_segment(
    init: &[u8],
    segment: &[u8],
    hint_ext: Option<&str>,
) -> SymResult<Box<dyn FormatReader>> {
    let mut bytes = Vec::with_capacity(init.len() + segment.len());
    bytes.extend_from_slice(init);
    bytes.extend_from_slice(segment);
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(hint_ext.unwrap_or("mp4"));
    symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )
}

impl FormatReader for HlsReader {
    fn format_info(&self) -> &FormatInfo {
        &self.format_info
    }

    fn media_info(&self) -> &MediaInfo {
        &self.media_info
    }

    fn metadata(&mut self) -> Metadata<'_> {
        self.metadata.metadata()
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn next_packet(&mut self) -> SymResult<Option<Packet>> {
        loop {
            let packet = match self.inner.next_packet() {
                Ok(packet) => packet,
                Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => None,
                Err(error) => return Err(error),
            };
            match packet {
                Some(mut packet) => {
                    packet.track_id = self.tracks[0].id;
                    packet.pts = Timestamp::new(self.base_ts + packet.pts.get());
                    packet.dts = Timestamp::new(self.base_ts + packet.dts.get());
                    self.next_ts = packet.pts.get() + packet.dur.get() as i64;
                    return Ok(Some(packet));
                }
                None if self.seg + 1 >= self.starts.len() => return Ok(None),
                None => self.switch_to(self.seg + 1, self.next_ts)?,
            }
        }
    }

    fn seek(&mut self, mode: SeekMode, to: SeekTo) -> SymResult<SeekedTo> {
        let secs = match to {
            SeekTo::Time { time, .. } => time.as_secs_f64(),
            SeekTo::Timestamp { ts, .. } => {
                self.time_base
                    .calc_time(ts)
                    .map(|t| t.as_secs_f64())
                    .ok_or(SymError::SeekError(SeekErrorKind::OutOfRange))?
            }
        };
        let index = self
            .starts
            .partition_point(|&start| start <= secs)
            .saturating_sub(1);
        let base = self.ts_of(self.starts[index]);
        self.switch_to(index, base)?;
        let offset = secs - self.starts[index];
        let mut actual = base;
        if offset > 0.05 {
            let track_id = self.inner.default_track(TrackType::Audio).map(|t| t.id);
            if let Some(time) = Time::try_from_secs_f64(offset)
                && let Ok(seeked) = self.inner.seek(mode, SeekTo::Time { time, track_id })
            {
                actual = base + seeked.actual_ts.get();
            }
        }
        self.next_ts = actual;
        Ok(SeekedTo {
            track_id: self.tracks[0].id,
            required_ts: Timestamp::new(self.ts_of(secs)),
            actual_ts: Timestamp::new(actual),
        })
    }

    fn into_inner<'s>(self: Box<Self>) -> MediaSourceStream<'s>
    where
        Self: 's,
    {
        MediaSourceStream::new(Box::new(Cursor::new(Vec::new())), Default::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_playlist_with_init_map_resolves_relative_uris() {
        let base = Url::parse("https://cdn.example/a/b/playlist.m3u8?sig=1").unwrap();
        let text = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n\
            #EXT-X-MAP:URI=\"init.mp4?sig=1\"\n#EXTINF:10.0,\ndata000.m4s?sig=1\n\
            #EXTINF:4.5,\nhttps://other.example/data001.m4s\n#EXT-X-ENDLIST\n";
        let Parsed::Media(playlist) = parse(&base, text).unwrap() else {
            panic!("expected a media playlist");
        };
        assert_eq!(
            playlist.init.as_deref(),
            Some("https://cdn.example/a/b/init.mp4?sig=1")
        );
        assert_eq!(
            playlist.segments,
            vec![
                (
                    "https://cdn.example/a/b/data000.m4s?sig=1".to_string(),
                    10.0
                ),
                ("https://other.example/data001.m4s".to_string(), 4.5),
            ]
        );
        assert_eq!(playlist.duration_secs(), 14.5);
    }

    #[test]
    fn master_playlist_points_to_its_variant() {
        let base = Url::parse("https://cdn.example/master.m3u8").unwrap();
        let text = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=160000\nhi/playlist.m3u8\n";
        assert!(matches!(
            parse(&base, text),
            Ok(Parsed::Variant(url)) if url == "https://cdn.example/hi/playlist.m3u8"
        ));
    }

    #[test]
    fn encrypted_and_non_hls_answers_are_refused() {
        let base = Url::parse("https://cdn.example/p.m3u8").unwrap();
        assert!(parse(&base, "<html>").is_err());
        let encrypted = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:1,\na.ts\n";
        assert!(parse(&base, encrypted).is_err());
    }
}
