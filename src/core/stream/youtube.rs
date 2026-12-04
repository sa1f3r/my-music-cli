use crate::config::{app_data_dir, atomic_write};
use crate::core::queue::ResolveKey;
use crate::core::stream::radio::search_radio_stations;
use crate::core::types::{RadioStation, TrackSource, YtTrackItem};
use crate::core::ytm::{innertube, model::valid_video_id, session::Session};
use crossbeam_channel::{Receiver, Sender, bounded};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
pub const YT_DLP_BIN_NAME: &str = "yt-dlp.exe";
#[cfg(not(windows))]
pub const YT_DLP_BIN_NAME: &str = "yt-dlp";

#[cfg(windows)]
const YT_DLP_RELEASE_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const YT_DLP_RELEASE_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64";
#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
const YT_DLP_RELEASE_URL: &str =
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux";
#[cfg(all(not(windows), not(target_os = "linux")))]
const YT_DLP_RELEASE_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp";

#[derive(Clone)]
pub enum StreamRequest {
    YtDownload {
        item: YtTrackItem,
        dest_dir: PathBuf,
        session: Session,
        generation: u64,
    },
    YtInstallHelper,
    RadioSearch {
        query: String,
    },
}

#[derive(Debug, Clone)]
pub enum StreamResult {
    YtDownload {
        generation: u64,
        result: Result<(String, PathBuf), String>,
    },
    YtHelperInstalled(PathBuf),
    YtHelperFailed(String),
    RadioSearchFailed(String),
    RadioSearchDone(Vec<RadioStation>),
}

pub fn find_yt_dlp() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let local = dir.join(YT_DLP_BIN_NAME);
        if local.is_file() {
            return Some(local);
        }
    }
    let managed = app_data_dir().join("bin").join(YT_DLP_BIN_NAME);
    if managed.is_file() {
        return Some(managed);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(YT_DLP_BIN_NAME);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn spawn_stream_worker() -> (Sender<StreamRequest>, Receiver<StreamResult>) {
    let (req_tx, req_rx) = bounded::<StreamRequest>(32);
    let (res_tx, res_rx) = bounded::<StreamResult>(32);

    std::thread::Builder::new()
        .name("stream-worker".into())
        .spawn(move || {
            while let Ok(req) = req_rx.recv() {
                let res = match req {
                    StreamRequest::YtDownload {
                        item,
                        dest_dir,
                        session,
                        generation,
                    } => StreamResult::YtDownload {
                        generation,
                        result: yt_download(&item, &dest_dir, &session),
                    },
                    StreamRequest::YtInstallHelper => install_yt_dlp_helper(),
                    StreamRequest::RadioSearch { query } => match search_radio_stations(&query) {
                        Ok(list) => StreamResult::RadioSearchDone(list),
                        Err(e) => StreamResult::RadioSearchFailed(e),
                    },
                };
                let _ = res_tx.send(res);
            }
        })
        .ok();

    (req_tx, res_rx)
}

pub(crate) fn hidden_cmd(bin: &PathBuf) -> Command {
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn run_yt_dlp_with_auth(
    bin: &PathBuf,
    args: &[&str],
    session: &Session,
) -> Result<std::process::Output, String> {
    if !session.active() {
        return Err("Сессия YouTube завершена".into());
    }
    let mut command = hidden_cmd(bin);
    command.args(["--ignore-config", "--no-cache-dir", "--no-plugin-dirs"]);
    let cookies = session.cookies().map(|jar| jar.export()).transpose()?;
    if let Some(cookies) = &cookies {
        command.arg("--cookies").arg(cookies.path());
    }
    if !session.active() {
        return Err("Сессия YouTube завершена".into());
    }
    command.args(args);
    let output = if let Some(cookies) = cookies {
        let result = run_authenticated(&mut command, session);
        cookies
            .close()
            .map_err(|_| "Не удалось очистить временные cookies")?;
        result?
    } else {
        command
            .output()
            .map_err(|_| "Не удалось запустить yt-dlp")?
    };
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.lines().any(runtime_warning) {
        Err("Для yt-dlp нужен JS runtime, например Deno".into())
    } else if stderr.contains("Sign in") || stderr.contains("cookies") {
        Err("YouTube требует вход. Подключи действующие cookies в настройках".into())
    } else {
        Err("yt-dlp не получил доступ к аудио".into())
    }
}

fn run_authenticated(command: &mut Command, session: &Session) -> Result<Output, &'static str> {
    fn drain(reader: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut reader = reader.take(2 * 1024 * 1024);
            let mut bytes = Vec::new();
            let _ = reader.read_to_end(&mut bytes);
            let _ = std::io::copy(&mut reader.into_inner(), &mut std::io::sink());
            bytes
        })
    }

    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Не удалось запустить yt-dlp")?;
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let status = loop {
        if !session.active() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Сессия YouTube завершена");
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Не удалось дождаться yt-dlp");
            }
        }
    };
    Ok(Output {
        status,
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

#[derive(Debug, Clone)]
pub struct ResolvedSource {
    pub item: YtTrackItem,
    pub source: TrackSource,
    pub duration_ms: Option<u64>,
}

const CACHE_CAPACITY: usize = 256;
const DEFAULT_URL_TTL: Duration = Duration::from_secs(15 * 60);
const URL_MARGIN_SECS: u64 = 60;

#[derive(Default)]
struct ResolvedCache {
    entries: HashMap<String, (ResolvedSource, SystemTime)>,
    generation: u64,
}

impl ResolvedSource {
    fn signed_deadline(&self) -> Option<SystemTime> {
        let TrackSource::HttpVod { url, .. } = &self.source else {
            return None;
        };
        let url = url::Url::parse(url).ok()?;
        let expiry: u64 = url
            .query_pairs()
            .find(|(key, _)| key == "expire")?
            .1
            .parse()
            .ok()?;
        UNIX_EPOCH.checked_add(Duration::from_secs(expiry.saturating_sub(URL_MARGIN_SECS)))
    }

    pub fn url_is_fresh(&self) -> bool {
        self.signed_deadline()
            .is_none_or(|deadline| deadline > SystemTime::now())
    }
}

impl ResolvedCache {
    fn get(&mut self, id: &str, now: SystemTime) -> Option<ResolvedSource> {
        let (resolved, expires_at) = self.entries.get(id)?;
        if *expires_at > now {
            return Some(resolved.clone());
        }
        self.entries.remove(id);
        None
    }

    fn invalidate(&mut self, id: &str) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.remove(id);
    }

    fn insert(&mut self, resolved: &ResolvedSource, now: SystemTime) {
        let deadline = resolved.signed_deadline().unwrap_or(now + DEFAULT_URL_TTL);
        if deadline <= now {
            return;
        }
        if self.entries.len() >= CACHE_CAPACITY
            && !self.entries.contains_key(&resolved.item.id)
            && let Some(id) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, expiry))| expiry)
                .map(|(id, _)| id.clone())
        {
            self.entries.remove(&id);
        }
        self.entries
            .insert(resolved.item.id.clone(), (resolved.clone(), deadline));
    }
}

static RESOLVED_CACHE: LazyLock<Mutex<ResolvedCache>> = LazyLock::new(Mutex::default);

pub fn cached_resolved(id: &str) -> Option<ResolvedSource> {
    RESOLVED_CACHE.lock().unwrap().get(id, SystemTime::now())
}

pub fn invalidate_resolved(id: &str) {
    RESOLVED_CACHE.lock().unwrap().invalidate(id);
}

fn resolve_cached(
    cache: &Mutex<ResolvedCache>,
    id: &str,
    force_refresh: bool,
    resolve: impl FnOnce() -> Result<ResolvedSource, String>,
) -> Result<ResolvedSource, String> {
    let generation = {
        let mut cache = cache.lock().unwrap();
        if force_refresh {
            cache.invalidate(id);
        } else if let Some(resolved) = cache.get(id, SystemTime::now()) {
            return Ok(resolved);
        }
        cache.generation
    };
    let resolved = resolve()?;
    let mut cache = cache.lock().unwrap();
    let now = SystemTime::now();
    if cache.generation == generation && (force_refresh || cache.get(id, now).is_none()) {
        cache.insert(&resolved, now);
    }
    Ok(resolved)
}

pub struct ResolveRequest {
    pub key: ResolveKey,
    pub item: YtTrackItem,
    pub force_refresh: bool,
    pub session: Session,
}

pub struct ResolveResponse {
    pub key: ResolveKey,
    pub result: Result<ResolvedSource, String>,
}

pub fn spawn_resolver(name: &str, responses: Sender<ResolveResponse>) -> Sender<ResolveRequest> {
    let (tx, rx) = bounded::<ResolveRequest>(8);
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let agent = innertube::player_agent();
            while let Ok(mut request) = rx.recv() {
                // Newer work supersedes pending work in this lane.
                while let Ok(newer) = rx.try_recv() {
                    request = newer;
                }
                let resolve = || {
                    yt_resolve(
                        &agent,
                        &request.item,
                        request.force_refresh,
                        &request.session,
                    )
                };
                let result = if !request.session.active() {
                    Err("Сессия YouTube завершена".into())
                } else if request.session.cookies().is_some() {
                    resolve()
                } else {
                    resolve_cached(
                        &RESOLVED_CACHE,
                        &request.item.id,
                        request.force_refresh,
                        resolve,
                    )
                };
                if responses
                    .send(ResolveResponse {
                        key: request.key,
                        result,
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .expect("Не удалось запустить resolver YouTube");
    tx
}

pub fn find_js_runtime() -> Option<&'static str> {
    let paths = std::env::var_os("PATH")?;
    let suffix = std::env::consts::EXE_SUFFIX;
    ["deno", "node", "quickjs", "bun"].into_iter().find(|name| {
        let executable = if *name == "quickjs" { "qjs" } else { name };
        std::env::split_paths(&paths).any(|dir| dir.join(format!("{executable}{suffix}")).is_file())
    })
}

fn runtime_warning(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("javascript runtime")
        || lower.contains("js runtime")
        || lower.contains("challenge solving")
}

fn yt_resolve(
    agent: &ureq::Agent,
    item: &YtTrackItem,
    force_refresh: bool,
    session: &Session,
) -> Result<ResolvedSource, String> {
    if !valid_video_id(&item.id) {
        return Err("Некорректный идентификатор видео YouTube".into());
    }
    let helper = find_yt_dlp();
    if (session.cookies().is_none() || helper.is_none())
        && let Some(root) = innertube::fetch_player(agent, &item.id)
        && let Some(audio) = innertube::direct_audio(&root)
    {
        let mut item = item.clone();
        let details = &root["videoDetails"];
        if item.title.starts_with("YouTube · ")
            && let Some(title) = details["title"].as_str()
        {
            item.title = title.into();
        }
        if matches!(item.artist.as_str(), "YouTube" | "YouTube Music")
            && let Some(author) = details["author"].as_str()
        {
            item.artist = author.replace(" - Topic", "");
        }
        item.thumbnail = item.thumbnail.or_else(|| {
            details
                .pointer("/thumbnail/thumbnails")?
                .as_array()?
                .last()?["url"]
                .as_str()
                .map(str::to_owned)
        });
        item.duration_ms = Some(audio.duration_ms);
        let resolved = ResolvedSource {
            source: TrackSource::HttpVod {
                url: audio.url.into(),
                ext: audio.ext.into(),
                headers: vec![("User-Agent".into(), innertube::PLAYER_USER_AGENT.into())],
                cover_url: item.thumbnail.clone(),
            },
            duration_ms: item.duration_ms,
            item,
        };
        // After a rejected URL, verify the replacement before giving it the last retry.
        if resolved.url_is_fresh()
            && (!force_refresh
                || agent
                    .get(audio.url)
                    .header("Range", "bytes=0-0")
                    .call()
                    .is_ok())
        {
            return Ok(resolved);
        }
    }

    let Some(bin) = helper else {
        return Err(format!(
            "{YT_DLP_BIN_NAME} не найден. Нажми I во вкладке YouTube, чтобы скачать."
        ));
    };

    let url = format!("https://music.youtube.com/watch?v={}", item.id);
    let mut args = vec![
        "--ignore-config",
        "--no-playlist",
        "--no-warnings",
        "--socket-timeout",
        "8",
        "--skip-download",
        "--extractor-args",
        // Preserve the helper's compatible clients in the same process.
        "youtube:player_client=android_vr,ios,web,default",
        "-f",
        "bestaudio[ext=webm]/bestaudio[ext=m4a]/bestaudio",
        "--print",
        "%(.{url,ext,http_headers,duration,thumbnail,artist,uploader,title})j",
        url.as_str(),
    ];

    if let Some(runtime) = find_js_runtime() {
        args.splice(0..0, ["--js-runtimes", runtime]);
    }
    let out = run_yt_dlp_with_auth(&bin, &args, session)
        .map_err(|message| format!("Аудио трека недоступно. {message}"))?;

    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Err("Некорректный JSON от yt-dlp".into());
    };

    let Some(stream_url) = v.get("url").and_then(|s| s.as_str()) else {
        return Err("YouTube не вернул прямую аудиоссылку".into());
    };

    let ext = v
        .get("ext")
        .and_then(|s| s.as_str())
        .unwrap_or("m4a")
        .to_ascii_lowercase();

    let mut headers = Vec::new();
    if let Some(obj) = v.get("http_headers").and_then(|h| h.as_object()) {
        for (k, val) in obj {
            if let Some(vs) = val.as_str() {
                headers.push((k.clone(), vs.to_string()));
            }
        }
    }

    let duration_ms = v
        .get("duration")
        .and_then(|d| d.as_f64())
        .map(|s| (s * 1000.0) as u64)
        .or(item.duration_ms);

    let cover_url = item.thumbnail.clone().or_else(|| {
        v.get("thumbnail")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string())
    });

    let mut updated = item.clone();
    if updated.artist == "YouTube" || updated.artist == "YouTube Music" {
        if let Some(a) = v
            .get("artist")
            .and_then(Value::as_str)
            .or_else(|| v["uploader"].as_str())
        {
            updated.artist = a.replace(" - Topic", "");
        }
    }
    if updated.title.starts_with("YouTube · ")
        && let Some(title) = v["title"].as_str()
    {
        updated.title = title.into();
    }
    updated.duration_ms = duration_ms;
    updated.thumbnail = cover_url.clone();

    Ok(ResolvedSource {
        item: updated,
        source: TrackSource::HttpVod {
            url: stream_url.to_string(),
            ext,
            headers,
            cover_url,
        },
        duration_ms,
    })
}

fn yt_download(
    item: &YtTrackItem,
    dest_dir: &PathBuf,
    session: &Session,
) -> Result<(String, PathBuf), String> {
    let Some(bin) = find_yt_dlp() else {
        return Err(format!("{YT_DLP_BIN_NAME} не найден"));
    };
    let _ = std::fs::create_dir_all(dest_dir);
    // YouTube Music tracks carry artist/track tags; uploader/title cover plain videos
    // (and avoid "Artist - Topic" channel names in file names).
    let template = dest_dir.join("%(artist,uploader)s - %(track,title)s.%(ext)s");
    let tpl_str = template.to_string_lossy().to_string();
    if !valid_video_id(&item.id) {
        return Err("Некорректный ID YouTube".into());
    }
    let url = format!("https://music.youtube.com/watch?v={}", item.id);
    let ffmpeg = find_ffmpeg();
    let ffmpeg_dir = ffmpeg
        .as_ref()
        .and_then(|exe| exe.parent())
        .map(|dir| dir.to_string_lossy().into_owned());
    let args = download_args(&tpl_str, &url, ffmpeg_dir.as_deref());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    run_yt_dlp_with_auth(&bin, &args, session)?;
    let title = if ffmpeg.is_some() {
        item.title.clone()
    } else {
        format!("{} (без обложки и тегов: не найден ffmpeg)", item.title)
    };
    Ok((title, dest_dir.clone()))
}

/// yt-dlp arguments for saving one track. The audio is kept as YouTube serves it (AAC in m4a,
/// no re-encoding: 128k, or 256k with a Premium login). With ffmpeg, the cover (cropped square,
/// like YouTube Music shows it) and artist / title / album tags are embedded too.
fn download_args(template: &str, url: &str, ffmpeg_dir: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "--ignore-config",
        "--no-playlist",
        "--no-overwrites",
        // "Artist - Topic" auto-channels: keep only the artist name for tags and file names.
        "--replace-in-metadata",
        "uploader,channel,creator",
        r" - Topic$",
        "",
        "-f",
        "bestaudio[ext=m4a]/bestaudio[ext=webm]/bestaudio",
        "-o",
        template,
    ]
    .map(String::from)
    .to_vec();
    if let Some(dir) = ffmpeg_dir {
        args.extend(
            [
                "--ffmpeg-location",
                dir,
                "--embed-metadata",
                // Plain videos have no artist / track tags: fall back to channel and title.
                "--parse-metadata",
                "%(artist,uploader)s:%(meta_artist)s",
                "--parse-metadata",
                "%(track,title)s:%(meta_title)s",
                // Leave out the YouTube category ("Music") and the long description / URL.
                "--parse-metadata",
                ":(?P<meta_genre>)",
                "--parse-metadata",
                ":(?P<meta_comment>)",
                "--parse-metadata",
                ":(?P<meta_description>)",
                "--parse-metadata",
                ":(?P<meta_synopsis>)",
                "--parse-metadata",
                ":(?P<meta_purl>)",
                "--embed-thumbnail",
                "--convert-thumbnails",
                "jpg",
                "--ppa",
                // yt-dlp splits this like a shell: the single quotes reach ffmpeg's filter parser.
                r#"ThumbnailsConvertor+FFmpeg_o:-c:v mjpeg -qmin 1 -qscale:v 1 -vf crop="'if(gt(ih,iw),iw,ih)':'if(gt(iw,ih),ih,iw)'""#,
            ]
            .map(String::from),
        );
    }
    args.push(url.to_owned());
    args
}

/// ffmpeg is needed to embed covers and tags. Looks next to the player, on PATH and in
/// winget's link folder.
pub fn find_ffmpeg() -> Option<PathBuf> {
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Microsoft").join("WinGet").join("Links"));
    }
    dirs.into_iter()
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
}

fn install_yt_dlp_helper() -> StreamResult {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(90)))
        .user_agent("term-player/0.1")
        .build()
        .new_agent();

    let mut resp = match agent.get(YT_DLP_RELEASE_URL).call() {
        Ok(r) => r,
        Err(e) => {
            return StreamResult::YtHelperFailed(format!(
                "Не удалось скачать {YT_DLP_BIN_NAME}: {e}"
            ));
        }
    };

    let mut bytes = Vec::with_capacity(16 * 1024 * 1024);
    if let Err(e) = resp.body_mut().as_reader().read_to_end(&mut bytes) {
        return StreamResult::YtHelperFailed(format!("Ошибка загрузки {YT_DLP_BIN_NAME}: {e}"));
    }

    let target = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(YT_DLP_BIN_NAME)))
        .filter(|p| atomic_write(p, &bytes).is_ok())
        .or_else(|| {
            let managed = app_data_dir().join("bin").join(YT_DLP_BIN_NAME);
            atomic_write(&managed, &bytes).ok().map(|_| managed)
        });

    match target {
        Some(path) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
            }
            StreamResult::YtHelperInstalled(path)
        }
        None => {
            StreamResult::YtHelperFailed(format!("Не удалось сохранить {YT_DLP_BIN_NAME} на диск"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ytm::model::{YtmItem, track};

    fn source(url: &str) -> ResolvedSource {
        let YtmItem::Track { item, .. } = track(
            "SampleID001",
            "Title".into(),
            "Artist".into(),
            None,
            None,
            None,
        ) else {
            unreachable!()
        };
        ResolvedSource {
            item,
            source: TrackSource::HttpVod {
                url: url.into(),
                ext: "webm".into(),
                headers: Vec::new(),
                cover_url: None,
            },
            duration_ms: None,
        }
    }

    #[test]
    fn downloads_keep_the_original_audio_and_embed_cover_and_tags_only_with_ffmpeg() {
        let url = "https://music.youtube.com/watch?v=SampleID001";
        let plain = download_args("D:/Music/%(title)s.%(ext)s", url, None);
        assert_eq!(plain.last().map(String::as_str), Some(url));
        assert!(plain.contains(&"bestaudio[ext=m4a]/bestaudio[ext=webm]/bestaudio".into()));
        for flag in ["--embed-metadata", "--embed-thumbnail", "-x", "--audio-format"] {
            assert!(!plain.contains(&flag.into()), "{flag}");
        }

        let full = download_args("D:/Music/%(title)s.%(ext)s", url, Some("C:/ffmpeg/bin"));
        assert_eq!(full.last().map(String::as_str), Some(url));
        let after = |flag: &str| {
            let i = full.iter().position(|a| a == flag).unwrap();
            full[i + 1].clone()
        };
        assert_eq!(after("--ffmpeg-location"), "C:/ffmpeg/bin");
        assert_eq!(after("--convert-thumbnails"), "jpg");
        assert!(full.contains(&"--embed-metadata".into()));
        assert!(full.contains(&"--embed-thumbnail".into()));
        assert!(full.contains(&"%(artist,uploader)s:%(meta_artist)s".into()));
        assert!(full.contains(&"%(track,title)s:%(meta_title)s".into()));
        // No re-encoding of the audio itself.
        assert!(!full.contains(&"-x".into()) && !full.contains(&"--audio-format".into()));
    }

    #[test]
    fn cache_honors_signed_expiry_margin_and_default_ttl() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let mut cache = ResolvedCache::default();
        let signed = source("https://example.com/audio?expire=1300");
        cache.insert(&signed, now);
        assert!(
            cache
                .get(&signed.item.id, now + Duration::from_secs(239))
                .is_some()
        );
        assert!(
            cache
                .get(&signed.item.id, now + Duration::from_secs(240))
                .is_none()
        );
        let unsigned = source("https://example.com/audio");
        cache.insert(&unsigned, now);
        assert!(
            cache
                .get(
                    &unsigned.item.id,
                    now + DEFAULT_URL_TTL - Duration::from_secs(1)
                )
                .is_some()
        );
        assert!(
            cache
                .get(&unsigned.item.id, now + DEFAULT_URL_TTL)
                .is_none()
        );
    }

    #[test]
    fn force_refresh_bypasses_and_evicts_the_previous_resolution_even_on_failure() {
        let cache = Mutex::new(ResolvedCache::default());
        let first = source("https://example.com/first");
        let id = first.item.id.clone();
        resolve_cached(&cache, &id, false, || Ok(first.clone())).unwrap();
        let cached = resolve_cached(&cache, &id, false, || panic!("cache miss")).unwrap();
        assert!(
            matches!(cached.source, TrackSource::HttpVod { url, .. } if url.ends_with("/first"))
        );
        assert!(resolve_cached(&cache, &id, true, || Err("403/410 retry failed".into())).is_err());
        assert!(cache.lock().unwrap().get(&id, SystemTime::now()).is_none());
        resolve_cached(&cache, &id, false, || Ok(first)).unwrap();
        let fresh = resolve_cached(&cache, &id, true, || {
            Ok(source("https://example.com/fresh"))
        })
        .unwrap();
        assert!(
            matches!(fresh.source, TrackSource::HttpVod { url, .. } if url.ends_with("/fresh"))
        );
        let cached = resolve_cached(&cache, &id, false, || panic!("cache miss")).unwrap();
        assert!(
            matches!(cached.source, TrackSource::HttpVod { url, .. } if url.ends_with("/fresh"))
        );
    }
}
