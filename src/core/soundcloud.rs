//! SoundCloud without an account: search, links to tracks / playlists / profiles, and the HLS
//! stream of a track. The public web player's `client_id` is read from soundcloud.com's own
//! scripts (and cached), exactly as the site does in a browser.

use crate::config::{app_data_dir, atomic_write};
use crate::core::stream::{hls, lame, m4a, save, youtube};
use crate::core::types::{TrackSource, YtTrackItem};
use crossbeam_channel::{Receiver, Sender, bounded};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use symphonia::core::formats::FormatReader;
use url::Url;

const API: &str = "https://api-v2.soundcloud.com";
const PAGE: usize = 40;
/// Queue ids of SoundCloud tracks: `sc:<numeric id>`. YouTube ids never contain a colon.
pub const ID_PREFIX: &str = "sc:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScTrack {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub permalink_url: String,
    pub duration_ms: Option<u64>,
    pub artwork: Option<String>,
    pub genre: String,
    pub year: Option<u32>,
    pub plays: Option<u64>,
    /// Best stream offered without an account, e.g. "AAC 160k".
    pub quality: String,
    /// Only a 30-second preview is playable (Go+ tracks).
    pub preview_only: bool,
}

impl ScTrack {
    /// The id this track has in the queue and among the downloads.
    pub fn queue_id(&self) -> String {
        format!("{ID_PREFIX}{}", self.id)
    }

    #[cfg(test)]
    pub fn sample(id: u64) -> Self {
        Self {
            id,
            title: format!("Track {id}"),
            artist: "Artist".into(),
            permalink_url: String::new(),
            duration_ms: Some(215_000),
            artwork: None,
            genre: String::new(),
            year: None,
            plays: None,
            quality: "AAC 160k".into(),
            preview_only: false,
        }
    }

    pub fn queue_item(&self) -> YtTrackItem {
        YtTrackItem {
            id: self.queue_id(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            webpage_url: self.permalink_url.clone(),
            duration_ms: self.duration_ms,
            thumbnail: self.artwork.clone(),
        }
    }
}

pub fn is_soundcloud(item: &YtTrackItem) -> bool {
    item.id.starts_with(ID_PREFIX)
}

pub fn track_id(item: &YtTrackItem) -> Option<u64> {
    item.id.strip_prefix(ID_PREFIX)?.parse().ok()
}

/// Is this text a SoundCloud link (to paste into the search field)?
pub fn is_soundcloud_url(text: &str) -> bool {
    let Ok(url) = Url::parse(text.trim()) else {
        return false;
    };
    url.host_str().is_some_and(|host| {
        host == "soundcloud.com" || host.ends_with(".soundcloud.com") || host == "snd.sc"
    })
}

/// One agent for every request: a track takes several, over one connection.
fn agent() -> ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(new_agent);
    AGENT.clone()
}

fn new_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .max_idle_age(Duration::from_secs(90))
        .ip_family(crate::core::ytm::innertube::ip_family())
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36")
        .build()
        .new_agent()
}

// ---------------------------------------------------------------------------------------------
// client_id

static CLIENT_ID: Mutex<Option<String>> = Mutex::new(None);

fn client_id_file() -> std::path::PathBuf {
    app_data_dir().join("soundcloud_client_id")
}

fn valid_client_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `client_id:"…"` (or `client_id="…"`) in one of the site's scripts.
fn find_client_id(script: &str) -> Option<String> {
    let mut rest = script;
    while let Some(at) = rest.find("client_id") {
        rest = &rest[at + "client_id".len()..];
        let tail = rest
            .strip_prefix(":\"")
            .or_else(|| rest.strip_prefix("=\""))
            .or_else(|| rest.strip_prefix(": \""));
        if let Some(id) = tail.and_then(|t| t.get(..32))
            && valid_client_id(id)
        {
            return Some(id.to_owned());
        }
    }
    None
}

fn script_urls(page: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = page;
    while let Some(at) = rest.find("https://a-v2.sndcdn.com/assets/") {
        rest = &rest[at..];
        let end = rest.find('"').unwrap_or(rest.len());
        let url = &rest[..end];
        if url.ends_with(".js") {
            urls.push(url.to_owned());
        }
        rest = &rest[end..];
    }
    urls
}

fn scrape_client_id(agent: &ureq::Agent) -> Result<String, String> {
    let page = agent
        .get("https://soundcloud.com/")
        .call()
        .map_err(|e| format!("SoundCloud недоступен: {e}"))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("SoundCloud недоступен: {e}"))?;
    // The id lives in one of the last bundles.
    for url in script_urls(&page).iter().rev() {
        let Ok(mut response) = agent.get(url).call() else {
            continue;
        };
        if let Ok(script) = response
            .body_mut()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_string()
            && let Some(id) = find_client_id(&script)
        {
            return Ok(id);
        }
    }
    Err("Не удалось получить ключ SoundCloud (client_id)".into())
}

fn client_id(agent: &ureq::Agent, refresh: bool) -> Result<String, String> {
    let mut cached = CLIENT_ID.lock().unwrap();
    if !refresh {
        if let Some(id) = cached.as_ref() {
            return Ok(id.clone());
        }
        if let Ok(id) = std::fs::read_to_string(client_id_file())
            && valid_client_id(id.trim())
        {
            *cached = Some(id.trim().to_owned());
            return Ok(id.trim().to_owned());
        }
    }
    let id = scrape_client_id(agent)?;
    let _ = atomic_write(&client_id_file(), id.as_bytes());
    *cached = Some(id.clone());
    Ok(id)
}

/// GET an api-v2 URL (path or full `next_href`) as JSON; a rejected `client_id` is renewed once.
fn api_get(agent: &ureq::Agent, url: &str, query: &[(&str, &str)]) -> Result<Value, String> {
    let mut refresh = false;
    loop {
        let id = client_id(agent, refresh)?;
        let full = if url.starts_with("https://") {
            url.to_owned()
        } else {
            format!("{API}{url}")
        };
        let mut parsed = Url::parse(&full).map_err(|_| "Некорректный адрес SoundCloud")?;
        {
            let kept: Vec<(String, String)> = parsed
                .query_pairs()
                .filter(|(k, _)| k != "client_id")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let mut pairs = parsed.query_pairs_mut();
            pairs.clear();
            for (k, v) in &kept {
                pairs.append_pair(k, v);
            }
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
            pairs.append_pair("client_id", &id);
        }
        match agent.get(parsed.as_str()).call() {
            Ok(mut response) => {
                return response
                    .body_mut()
                    .with_config()
                    .limit(32 * 1024 * 1024)
                    .read_json::<Value>()
                    .map_err(|_| "SoundCloud вернул некорректный ответ".into());
            }
            Err(ureq::Error::StatusCode(401 | 403)) if !refresh => refresh = true,
            Err(ureq::Error::StatusCode(404)) => {
                return Err("SoundCloud: не найдено (трек удалён или приватный)".into());
            }
            Err(ureq::Error::StatusCode(429)) => {
                return Err("SoundCloud ограничил запросы. Попробуй через минуту".into());
            }
            Err(error) => return Err(format!("Ошибка SoundCloud: {error}")),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tracks and listings

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn large_artwork(url: &str) -> String {
    url.replace("-large.", "-t500x500.")
}

fn quality(track: &Value) -> (String, bool) {
    let list = track["media"]["transcodings"].as_array();
    let mut best: Option<(u32, String)> = None;
    let mut all_snipped = true;
    for t in list.into_iter().flatten() {
        let snipped = t["snipped"].as_bool().unwrap_or(false);
        all_snipped &= snipped;
        if snipped {
            continue;
        }
        let Some((kbps, label)) = transcoding_rank(t) else {
            continue;
        };
        if best.as_ref().is_none_or(|(b, _)| kbps > *b) {
            best = Some((kbps, label));
        }
    }
    let preview = list.is_some_and(|l| !l.is_empty()) && all_snipped;
    (best.map(|(_, l)| l).unwrap_or_default(), preview)
}

/// Rank and label of one stream variant: kbps, so higher is better.
fn transcoding_rank(t: &Value) -> Option<(u32, String)> {
    let preset = t["preset"].as_str().unwrap_or("");
    let protocol = t["format"]["protocol"].as_str().unwrap_or("");
    let mime = t["format"]["mime_type"].as_str().unwrap_or("");
    if protocol != "hls" && protocol != "progressive" {
        return None;
    }
    if mime.contains("mp4") || preset.starts_with("aac") {
        let kbps = preset
            .trim_start_matches("aac_")
            .trim_end_matches('k')
            .parse()
            .unwrap_or(128);
        Some((kbps, format!("AAC {kbps}k")))
    } else if mime.contains("mpeg") && !mime.contains("mpegurl") {
        Some((128, "MP3 128k".into()))
    } else if mime.contains("opus") || mime.contains("ogg") {
        // Opus 64k sounds about like MP3 128k.
        Some((100, "Opus 64k".into()))
    } else {
        None
    }
}

fn parse_track(value: &Value) -> Option<ScTrack> {
    let id = value["id"].as_u64()?;
    let title = text(&value["title"])?.to_owned();
    if value["kind"].as_str().is_some_and(|k| k != "track") {
        return None;
    }
    let user = &value["user"];
    let artist = text(&value["publisher_metadata"]["artist"])
        .or_else(|| text(&user["username"]))
        .unwrap_or("SoundCloud")
        .to_owned();
    let artwork = text(&value["artwork_url"])
        .or_else(|| text(&user["avatar_url"]))
        .map(large_artwork);
    let year = text(&value["release_date"])
        .or_else(|| text(&value["display_date"]))
        .or_else(|| text(&value["created_at"]))
        .and_then(|d| d.get(..4)?.parse().ok());
    let (quality, preview_only) = quality(value);
    Some(ScTrack {
        id,
        title,
        artist,
        permalink_url: text(&value["permalink_url"]).unwrap_or_default().to_owned(),
        duration_ms: value["full_duration"]
            .as_u64()
            .or_else(|| value["duration"].as_u64())
            .filter(|&d| d > 0),
        artwork,
        genre: text(&value["genre"]).unwrap_or_default().to_owned(),
        year,
        plays: value["playback_count"].as_u64(),
        quality,
        preview_only,
    })
}

fn is_stub(value: &Value) -> bool {
    value["id"].is_u64() && value["title"].is_null()
}

/// Playlists list most tracks as bare ids: fetch them in batches, keeping the order.
fn fill_stubs(agent: &ureq::Agent, items: &[Value]) -> Result<Vec<ScTrack>, String> {
    let missing: Vec<u64> = items
        .iter()
        .filter(|v| is_stub(v))
        .filter_map(|v| v["id"].as_u64())
        .collect();
    let mut full = std::collections::HashMap::new();
    for chunk in missing.chunks(50) {
        let ids = chunk
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let answer = api_get(agent, "/tracks", &[("ids", &ids)])?;
        for track in answer.as_array().into_iter().flatten() {
            if let Some(parsed) = parse_track(track) {
                full.insert(parsed.id, parsed);
            }
        }
    }
    Ok(items
        .iter()
        .filter_map(|v| {
            if is_stub(v) {
                full.get(&v["id"].as_u64()?).cloned()
            } else {
                parse_track(v)
            }
        })
        .collect())
}

#[derive(Debug, Clone)]
pub enum ScQuery {
    Search(String),
    /// A soundcloud.com link: a track, a playlist / album, or a profile.
    Link(String),
    /// The `next_href` of the previous page.
    More(String),
}

#[derive(Debug, Clone)]
pub struct ScPage {
    pub title: String,
    pub tracks: Vec<ScTrack>,
    pub next: Option<String>,
    /// Continues the current list instead of replacing it.
    pub append: bool,
}

fn collection_page(
    agent: &ureq::Agent,
    answer: &Value,
    title: String,
    append: bool,
) -> Result<ScPage, String> {
    let items = answer["collection"].as_array().cloned().unwrap_or_default();
    // Profile streams and likes wrap tracks: {"track": {...}}.
    let items: Vec<Value> = items
        .into_iter()
        .map(|item| match item.get("track") {
            Some(track) if track.is_object() => track.clone(),
            _ => item,
        })
        .collect();
    Ok(ScPage {
        title,
        tracks: fill_stubs(agent, &items)?,
        next: text(&answer["next_href"]).map(str::to_owned),
        append,
    })
}

/// soundcloud.com form of a link: mobile and short links lead to the same page.
fn canonical_link(link: &str) -> Result<String, String> {
    let mut url = Url::parse(link.trim()).map_err(|_| "Некорректная ссылка SoundCloud")?;
    if matches!(url.host_str(), Some("on.soundcloud.com" | "snd.sc")) {
        // A short link answers with a redirect to the real page.
        let no_redirects = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        let response = no_redirects
            .get(url.as_str())
            .call()
            .map_err(|e| format!("Ошибка SoundCloud: {e}"))?;
        let location = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or("Короткая ссылка SoundCloud никуда не ведёт")?;
        url = url
            .join(location)
            .map_err(|_| "Некорректная ссылка SoundCloud")?;
    }
    if matches!(
        url.host_str(),
        Some("m.soundcloud.com" | "www.soundcloud.com")
    ) {
        let _ = url.set_host(Some("soundcloud.com"));
    }
    url.set_fragment(None);
    // Tracking parameters only; a private link keeps its secret token in the path.
    url.set_query(None);
    Ok(url.into())
}

pub fn fetch(query: &ScQuery) -> Result<ScPage, String> {
    let agent = agent();
    match query {
        ScQuery::Search(text) => {
            let limit = PAGE.to_string();
            let answer = api_get(
                &agent,
                "/search/tracks",
                &[("q", text.as_str()), ("limit", &limit), ("offset", "0")],
            )?;
            collection_page(&agent, &answer, format!("Поиск: {text}"), false)
        }
        ScQuery::More(next) => {
            collection_page(&agent, &api_get(&agent, next, &[])?, String::new(), true)
        }
        ScQuery::Link(link) => {
            let link = canonical_link(link)?;
            let answer = api_get(&agent, "/resolve", &[("url", &link)])?;
            match answer["kind"].as_str() {
                Some("track") => {
                    let track = parse_track(&answer).ok_or("SoundCloud: трек без данных")?;
                    Ok(ScPage {
                        title: format!("{} — {}", track.artist, track.title),
                        tracks: vec![track],
                        next: None,
                        append: false,
                    })
                }
                Some("playlist" | "system-playlist") => {
                    let items = answer["tracks"].as_array().cloned().unwrap_or_default();
                    let title = text(&answer["title"]).unwrap_or("Плейлист").to_owned();
                    let owner = text(&answer["user"]["username"]).unwrap_or_default();
                    Ok(ScPage {
                        title: if owner.is_empty() {
                            title
                        } else {
                            format!("{title} · {owner}")
                        },
                        tracks: fill_stubs(&agent, &items)?,
                        next: None,
                        append: false,
                    })
                }
                Some("user") => {
                    let id = answer["id"].as_u64().ok_or("SoundCloud: профиль без id")?;
                    let name = text(&answer["username"]).unwrap_or("Профиль").to_owned();
                    let limit = PAGE.to_string();
                    let tracks = api_get(
                        &agent,
                        &format!("/users/{id}/tracks"),
                        &[("limit", &limit), ("linked_partitioning", "1")],
                    )?;
                    collection_page(&agent, &tracks, format!("Треки: {name}"), false)
                }
                _ => Err(
                    "Эту ссылку SoundCloud открыть нельзя: нужен трек, плейлист или профиль".into(),
                ),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Streams

/// What to play (or save) for one track: the best stream offered without an account.
pub struct ScStream {
    pub track: ScTrack,
    /// The HLS media playlist (or, for an old progressive MP3, the file itself).
    pub url: String,
    pub hls: bool,
    pub label: String,
}

pub fn stream(id: u64) -> Result<ScStream, String> {
    let agent = agent();
    let answer = api_get(&agent, &format!("/tracks/{id}"), &[])?;
    let track = parse_track(&answer).ok_or("SoundCloud: трек без данных")?;
    if answer["policy"].as_str() == Some("BLOCK") {
        return Err("Трек SoundCloud недоступен в этой стране".into());
    }
    let auth = answer["track_authorization"].as_str().unwrap_or("");
    let mut variants: Vec<(u32, bool, &Value)> = answer["media"]["transcodings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let (kbps, _) = transcoding_rank(t)?;
            let snipped = t["snipped"].as_bool().unwrap_or(false);
            Some((kbps, snipped, t))
        })
        .collect();
    // Full tracks first, then by bitrate; HLS before progressive at equal quality.
    variants.sort_by_key(|(kbps, snipped, t)| {
        (
            *snipped,
            std::cmp::Reverse(*kbps),
            t["format"]["protocol"].as_str() != Some("hls"),
        )
    });
    let mut last_error = "У трека SoundCloud нет доступного потока".to_string();
    for (_, _, variant) in variants {
        let Some(url) = variant["url"].as_str() else {
            continue;
        };
        let label = transcoding_rank(variant)
            .map(|(_, l)| l)
            .unwrap_or_default();
        match api_get(&agent, url, &[("track_authorization", auth)]) {
            Ok(answer) => {
                if let Some(stream_url) = text(&answer["url"]) {
                    return Ok(ScStream {
                        track,
                        url: stream_url.to_owned(),
                        hls: variant["format"]["protocol"].as_str() == Some("hls"),
                        label,
                    });
                }
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// The player's source for a SoundCloud stream.
pub fn track_source(stream: &ScStream) -> TrackSource {
    TrackSource::HttpVod {
        url: stream.url.clone(),
        ext: if stream.hls { HLS_EXT } else { "mp3" }.into(),
        headers: Vec::new(),
        cover_url: stream.track.artwork.clone(),
    }
}

/// `TrackSource::HttpVod::ext` of an HLS playlist (played by `stream::hls`).
pub const HLS_EXT: &str = "hls";

// ---------------------------------------------------------------------------------------------
// Downloads

fn file_part(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .to_owned()
}

/// Saves the stream to `path`: fragmented AAC becomes a plain M4A (no re-encoding),
/// self-contained segments and progressive files are stored as they come.
fn save_stream(stream: &ScStream, path: &Path) -> Result<(), String> {
    let agent = hls::agent();
    if !stream.hls {
        let mut response = agent
            .get(&stream.url)
            .call()
            .map_err(|e| format!("Ошибка SoundCloud: {e}"))?;
        let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        std::io::copy(&mut response.body_mut().as_reader(), &mut file)
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let playlist = hls::load_playlist(&agent, &stream.url)?;
    if playlist.init.is_none() {
        let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
        for (url, _) in &playlist.segments {
            let mut response = agent
                .get(url)
                .call()
                .map_err(|e| format!("Ошибка SoundCloud: {e}"))?;
            std::io::copy(&mut response.body_mut().as_reader(), &mut file)
                .map_err(|e| e.to_string())?;
        }
        return Ok(());
    }
    // Downloads fetch more segments at once than playback.
    let mut reader = hls::HlsReader::from_playlist(agent, playlist, 8)?;
    let info = m4a::parse_init(reader.init())?;
    let mut writer = m4a::M4aWriter::create(path, info).map_err(|e| e.to_string())?;
    while let Some(packet) = reader
        .next_packet()
        .map_err(|e| format!("Ошибка загрузки SoundCloud: {e}"))?
    {
        let duration = u32::try_from(packet.dur.get()).unwrap_or(u32::MAX);
        writer
            .push(&packet.data, duration)
            .map_err(|e| e.to_string())?;
    }
    if writer.samples() == 0 {
        return Err("SoundCloud отдал пустой поток".into());
    }
    writer.finish().map_err(|e| e.to_string())
}

/// Saves one track into `dest_dir` in the best quality offered without an account (AAC 160k
/// as is), or as MP3 320k through LAME; then the cover and tags go in.
pub fn download(
    item: &YtTrackItem,
    dest_dir: &Path,
    mp3: bool,
) -> Result<(String, PathBuf), String> {
    let id = track_id(item).ok_or("Некорректный ID трека SoundCloud")?;
    let lame = if mp3 {
        Some(lame::find_lame().ok_or("Для mp3 нужен LAME: Настройки (O) → L")?)
    } else {
        None
    };
    let stream = stream(id)?;
    let track = &stream.track;
    let ext = if !stream.hls {
        "mp3"
    } else if stream.label.starts_with("AAC") {
        "m4a"
    } else if stream.label.starts_with("Opus") {
        "opus"
    } else {
        "mp3"
    };
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let stem = format!("{} - {}", file_part(&track.artist), file_part(&track.title));
    let final_ext = if lame.is_some() { "mp3" } else { ext };
    if dest_dir.join(format!("{stem}.{final_ext}")).is_file() {
        return Ok((
            format!("{} (уже скачан)", track.title),
            dest_dir.to_path_buf(),
        ));
    }
    let saved = dest_dir.join(format!("{stem}.{ext}"));
    let part = dest_dir.join(format!("{stem}.{ext}.part"));
    if let Err(error) = save_stream(&stream, &part) {
        let _ = std::fs::remove_file(&part);
        return Err(error);
    }
    std::fs::rename(&part, &saved).map_err(|e| e.to_string())?;

    let (saved, note) = match &lame {
        Some(lame) if ext != "mp3" => match youtube::to_mp3(lame, &saved) {
            Ok(mp3) => (mp3, None),
            Err(e) => (
                saved,
                Some(format!("mp3 не получился ({e}), оставлен оригинал")),
            ),
        },
        _ => (saved, None),
    };
    let tags = save::SavedTags {
        artist: track.artist.clone(),
        title: track.title.clone(),
        album: String::new(),
        year: track.year,
    };
    let cover = track
        .artwork
        .as_deref()
        .and_then(|url| save::fetch_cover(url).ok());
    let mut finished = match save::write_tags(&saved, &tags, cover) {
        Ok(()) => format!("{} ({})", track.title, stream.label),
        Err(e) => format!("{} (без обложки и тегов: {e})", track.title),
    };
    if let Some(note) = note {
        finished = format!("{finished} ({note})");
    }
    Ok((finished, dest_dir.to_path_buf()))
}

// ---------------------------------------------------------------------------------------------
// Worker

pub struct ScRequest {
    pub generation: u64,
    pub query: ScQuery,
}

pub struct ScResponse {
    pub generation: u64,
    pub result: Result<ScPage, String>,
}

pub fn spawn_worker() -> (Sender<ScRequest>, Receiver<ScResponse>) {
    let (req_tx, req_rx) = bounded::<ScRequest>(8);
    let (res_tx, res_rx) = bounded::<ScResponse>(8);
    let _ = std::thread::Builder::new()
        .name("soundcloud".into())
        .spawn(move || {
            while let Ok(mut request) = req_rx.recv() {
                // A newer search replaces one still waiting.
                while let Ok(newer) = req_rx.try_recv() {
                    request = newer;
                }
                let result = fetch(&request.query);
                if res_tx
                    .send(ScResponse {
                        generation: request.generation,
                        result,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    (req_tx, res_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn client_id_is_found_in_either_script_form() {
        let id = "wWpjnJprPZHR7iMxKjkXiVEcOEGPrC6t";
        assert_eq!(
            find_client_id(&format!("a,client_id:\"{id}\",b")).as_deref(),
            Some(id)
        );
        assert_eq!(
            find_client_id(&format!("?client_id=\"{id}\"")).as_deref(),
            Some(id)
        );
        assert_eq!(find_client_id("client_id:\"short\" client_id:x"), None);
    }

    #[test]
    fn script_urls_are_read_from_the_page() {
        let page = r#"<script crossorigin src="https://a-v2.sndcdn.com/assets/0-d86a.js"></script>
            <script src="https://a-v2.sndcdn.com/assets/55-7519.js"></script>
            <link href="https://a-v2.sndcdn.com/assets/x.css">"#;
        assert_eq!(
            script_urls(page),
            vec![
                "https://a-v2.sndcdn.com/assets/0-d86a.js",
                "https://a-v2.sndcdn.com/assets/55-7519.js"
            ]
        );
    }

    #[test]
    fn track_json_becomes_a_queue_item_with_its_best_quality() {
        let value = json!({
            "id": 42, "kind": "track", "title": "Night Drive",
            "user": {"username": "uploader", "avatar_url": "https://i1.sndcdn.com/avatars-x-large.jpg"},
            "publisher_metadata": {"artist": "Real Artist"},
            "artwork_url": null, "full_duration": 215000, "duration": 215000,
            "permalink_url": "https://soundcloud.com/u/night-drive",
            "release_date": "2021-05-01T00:00:00Z", "genre": "Synthwave",
            "media": {"transcodings": [
                {"preset": "aac_96k", "snipped": false, "url": "a",
                 "format": {"protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\""}},
                {"preset": "aac_160k", "snipped": false, "url": "b",
                 "format": {"protocol": "hls", "mime_type": "audio/mp4; codecs=\"mp4a.40.2\""}},
                {"preset": "abr_sq", "snipped": false, "url": "c",
                 "format": {"protocol": "hls", "mime_type": "audio/mpegurl"}}
            ]}
        });
        let track = parse_track(&value).unwrap();
        assert_eq!(track.artist, "Real Artist");
        assert_eq!(track.quality, "AAC 160k");
        assert!(!track.preview_only);
        assert_eq!(track.year, Some(2021));
        assert_eq!(
            track.artwork.as_deref(),
            Some("https://i1.sndcdn.com/avatars-x-t500x500.jpg")
        );
        let item = track.queue_item();
        assert_eq!(item.id, "sc:42");
        assert!(is_soundcloud(&item));
        assert_eq!(track_id(&item), Some(42));
        assert!(!crate::core::ytm::model::valid_video_id(&item.id));
    }

    /// Live check against soundcloud.com: `cargo test soundcloud_live -- --ignored --nocapture`.
    #[test]
    #[ignore = "network"]
    fn soundcloud_live_search_play_seek_and_download() {
        use crate::core::audio::decode::{DecodeStep, TrackDecoder};
        use crate::core::types::Playable;

        let page = fetch(&ScQuery::Search("lofi hip hop".into())).unwrap();
        assert!(page.tracks.len() > 10, "few results: {}", page.tracks.len());
        assert!(page.next.is_some());
        let track = page
            .tracks
            .iter()
            .find(|t| !t.preview_only && t.duration_ms.is_some_and(|d| d > 90_000))
            .unwrap()
            .clone();
        eprintln!(
            "track: {} — {} [{}]",
            track.artist, track.title, track.quality
        );

        let more = fetch(&ScQuery::More(page.next.clone().unwrap())).unwrap();
        assert!(more.append && !more.tracks.is_empty());

        let link = fetch(&ScQuery::Link(track.permalink_url.clone())).unwrap();
        assert_eq!(link.tracks[0].id, track.id);

        let stream = stream(track.id).unwrap();
        eprintln!("stream: {} hls={}", stream.label, stream.hls);
        let playable = Playable {
            track_id: 1,
            source: track_source(&stream),
            title: track.title.clone(),
            artist: track.artist.clone(),
            duration_ms: track.duration_ms,
        };
        let started = std::time::Instant::now();
        let mut decoder = TrackDecoder::open(&playable, 48_000, 2, None).unwrap();
        eprintln!(
            "opened in {:?}, caps {:?}",
            started.elapsed(),
            decoder.capabilities()
        );
        assert!(decoder.capabilities().seekable);
        let dur = decoder.capabilities().duration_ms.unwrap();
        assert!(dur.abs_diff(track.duration_ms.unwrap()) < 3_000, "{dur}");
        let mut blocks = 0;
        while blocks < 50 {
            match decoder.next_block(0) {
                DecodeStep::Block(_) => blocks += 1,
                DecodeStep::Eof => panic!("early eof"),
                DecodeStep::Error(e) => panic!("{e}"),
            }
        }
        let started = std::time::Instant::now();
        let at = decoder.seek_ms(dur / 2).unwrap();
        eprintln!("seek to {at} ms in {:?}", started.elapsed());
        for _ in 0..50 {
            match decoder.next_block(0) {
                DecodeStep::Block(_) => {}
                other => panic!("after seek: {}", matches!(other, DecodeStep::Eof)),
            }
        }

        let dir = std::env::temp_dir().join(format!("sc-live-{}", std::process::id()));
        let started = std::time::Instant::now();
        let (title, folder) = download(&track.queue_item(), &dir, false).unwrap();
        eprintln!("downloaded {title} in {:?}", started.elapsed());
        let file = std::fs::read_dir(&folder)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "m4a"))
            .expect("an m4a file");
        let tagged = lofty::read_from_path(&file).unwrap();
        use lofty::file::{AudioFile, TaggedFileExt};
        use lofty::tag::Accessor;
        let tag = tagged.primary_tag().unwrap();
        assert_eq!(tag.title().as_deref(), Some(track.title.as_str()));
        assert!(!tag.pictures().is_empty());
        let props = tagged.properties();
        eprintln!(
            "m4a: {:?} {:?}kbps",
            props.duration(),
            props.audio_bitrate()
        );
        let local = Playable {
            track_id: 2,
            source: TrackSource::Local(file.clone()),
            title: String::new(),
            artist: String::new(),
            duration_ms: None,
        };
        let mut saved = TrackDecoder::open(&local, 48_000, 2, None).unwrap();
        let saved_dur = saved.capabilities().duration_ms.unwrap();
        assert!(saved_dur.abs_diff(dur) < 1_000, "{saved_dur} vs {dur}");
        saved.seek_ms(saved_dur - 5_000).unwrap();
        let mut tail = 0;
        loop {
            match saved.next_block(0) {
                DecodeStep::Block(_) => tail += 1,
                DecodeStep::Eof => break,
                DecodeStep::Error(e) => panic!("{e}"),
            }
        }
        assert!(tail > 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn soundcloud_links_are_recognised() {
        assert!(is_soundcloud_url("https://soundcloud.com/artist/track"));
        assert!(is_soundcloud_url(" https://on.soundcloud.com/AbCd "));
        assert!(is_soundcloud_url("https://m.soundcloud.com/artist"));
        assert!(!is_soundcloud_url("https://youtube.com/watch?v=x"));
        assert!(!is_soundcloud_url("lofi beats"));
    }
}
