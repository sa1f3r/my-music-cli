use crate::config::{app_data_dir, atomic_write};
use crate::core::queue::ResolveKey;
use crate::core::soundcloud;
use crate::core::stream::radio::search_radio_stations;
use crate::core::stream::{hls, http_source, lame, save};
use crate::core::types::{RadioStation, TrackSource, YtTrackItem};
use crate::core::ytm::{innertube, model::valid_video_id, session::Session};
use crossbeam_channel::{Receiver, Sender, bounded};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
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
        /// Re-encode to MP3 (needs LAME) instead of keeping the original Opus.
        mp3: bool,
    },
    YtInstallHelper,
    InstallLame,
    RadioSearch {
        query: String,
    },
}

#[derive(Debug, Clone)]
pub enum StreamResult {
    YtDownload {
        generation: u64,
        video_id: String,
        result: Result<(String, PathBuf), String>,
    },
    YtHelperInstalled(PathBuf),
    YtHelperFailed(String),
    LameInstalled(PathBuf),
    LameFailed(String),
    RadioSearchFailed(String),
    RadioSearchDone(Vec<RadioStation>),
}

/// How to run yt-dlp when it is not an executable of its own: on Android it is a Python
/// zipapp (or the folder it is unpacked to) run by the Python the app ships (youtubedl-android), with QuickJS for YouTube's
/// JavaScript challenges. Set by the Kotlin side once Python is unpacked.
#[derive(Clone, Debug)]
pub struct Launcher {
    pub python: PathBuf,
    pub script: PathBuf,
    pub quickjs: PathBuf,
    pub env: Vec<(String, String)>,
}

static LAUNCHER: Mutex<Option<Launcher>> = Mutex::new(None);

pub fn set_launcher(launcher: Launcher) {
    *LAUNCHER.lock().unwrap_or_else(|e| e.into_inner()) = Some(launcher);
}

fn launcher() -> Option<Launcher> {
    LAUNCHER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// yt-dlp is ready to run through the shipped Python.
pub fn launcher_ready() -> bool {
    launcher().is_some_and(|l| l.python.is_file() && l.script.exists())
}

pub fn find_yt_dlp() -> Option<PathBuf> {
    if let Some(launcher) = launcher() {
        return (launcher.python.is_file() && launcher.script.exists()).then_some(launcher.script);
    }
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
                        mp3,
                    } => StreamResult::YtDownload {
                        generation,
                        video_id: item.id.clone(),
                        result: yt_download(&item, &dest_dir, &session, mp3),
                    },
                    StreamRequest::YtInstallHelper => install_yt_dlp_helper(),
                    StreamRequest::InstallLame => match lame::install_lame() {
                        Ok(path) => StreamResult::LameInstalled(path),
                        Err(e) => StreamResult::LameFailed(e),
                    },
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
    if let Some(launcher) = launcher().filter(|l| l.script == *bin) {
        let mut cmd = Command::new(&launcher.python);
        cmd.arg(&launcher.script)
            .envs(launcher.env.iter().map(|(k, v)| (k, v)))
            .arg("--js-runtimes")
            .arg(format!("quickjs:{}", launcher.quickjs.display()));
        return cmd;
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn run_yt_dlp_with_auth(
    bin: &PathBuf,
    args: &[&str],
    session: &Session,
    cancelled: &AtomicBool,
) -> Result<std::process::Output, String> {
    if !session.active() {
        return Err("Сессия YouTube завершена".into());
    }
    let mut command = hidden_cmd(bin);
    command.args(["--ignore-config", "--no-plugin-dirs"]);
    // yt-dlp enables only deno by default: hand it whatever runtime is installed, for every run
    // (playback and downloads alike), or a signed-in run has no way to solve YouTube's challenge.
    if let Some(runtime) = find_js_runtime() {
        command.args(["--js-runtimes", runtime]);
    }
    // On the phone the cache keeps the solved YouTube player challenge between runs: QuickJS
    // takes many seconds to solve it again for every track. It lives in the app's own cache.
    match launcher().and_then(|launcher| {
        launcher
            .env
            .into_iter()
            .find(|(key, _)| key == "TMPDIR")
            .map(|(_, dir)| PathBuf::from(dir).join("yt-dlp"))
    }) {
        Some(cache) => command.arg("--cache-dir").arg(cache),
        None => command.arg("--no-cache-dir"),
    };
    let cookies = session.cookies().map(|jar| jar.export()).transpose()?;
    if let Some(cookies) = &cookies {
        command.arg("--cookies").arg(cookies.path());
    }
    if !session.active() {
        return Err("Сессия YouTube завершена".into());
    }
    command.args(args);
    let output = if let Some(cookies) = cookies {
        let result = run_stoppable(&mut command, session, cancelled);
        cookies
            .close()
            .map_err(|_| "Не удалось очистить временные cookies")?;
        result?
    } else {
        run_stoppable(&mut command, session, cancelled)?
    };
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    #[cfg(target_os = "android")]
    for line in stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(40)
    {
        crate::app::android_log(&format!("yt-dlp: {line}"));
    }
    if stderr.lines().any(runtime_warning) {
        Err("Для yt-dlp нужен JS runtime, например Deno".into())
    } else if stderr.contains("Sign in") || stderr.contains("cookies") {
        Err("YouTube требует вход. Подключи действующие cookies в настройках".into())
    } else {
        Err("yt-dlp не получил доступ к аудио".into())
    }
}

/// Runs yt-dlp until it ends, the account is signed out or nobody needs the answer any more.
fn run_stoppable(
    command: &mut Command,
    session: &Session,
    cancelled: &AtomicBool,
) -> Result<Output, &'static str> {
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
        let stop = if !session.active() {
            Some("Сессия YouTube завершена")
        } else if cancelled.load(Ordering::Relaxed) {
            Some("Поиск ссылки отменён")
        } else {
            None
        };
        if let Some(reason) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(reason);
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
            // YouTube signs with `expire`, SoundCloud's CDN with `expires`.
            .find(|(key, _)| key == "expire" || key == "expires")?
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

    fn insert(&mut self, id: &str, resolved: &ResolvedSource, now: SystemTime) {
        let deadline = resolved.signed_deadline().unwrap_or(now + DEFAULT_URL_TTL);
        if deadline <= now {
            return;
        }
        if self.entries.len() >= CACHE_CAPACITY
            && !self.entries.contains_key(id)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, expiry))| expiry)
                .map(|(id, _)| id.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries
            .insert(id.to_owned(), (resolved.clone(), deadline));
    }
}

static RESOLVED_CACHE: LazyLock<Mutex<ResolvedCache>> = LazyLock::new(Mutex::default);

/// Where the link of a track is kept; SoundCloud has nothing to do with the YouTube account.
fn cache_key(session: &Session, item: &YtTrackItem) -> String {
    if soundcloud::is_soundcloud(item) {
        item.id.clone()
    } else {
        session.cache_key(&item.id)
    }
}

pub fn cached_resolved(session: &Session, item: &YtTrackItem) -> Option<ResolvedSource> {
    RESOLVED_CACHE
        .lock()
        .unwrap()
        .get(&cache_key(session, item), SystemTime::now())
}

pub fn invalidate_resolved(session: &Session, item: &YtTrackItem) {
    RESOLVED_CACHE
        .lock()
        .unwrap()
        .invalidate(&cache_key(session, item));
}

/// The last YouTube track needed yt-dlp: on a phone that is many seconds of work for the CPU.
static NEEDS_HELPER: AtomicBool = AtomicBool::new(false);

/// Getting the link of this track is likely to be a matter of a few small requests.
pub fn resolves_cheaply(item: &YtTrackItem) -> bool {
    soundcloud::is_soundcloud(item) || !NEEDS_HELPER.load(Ordering::Relaxed)
}

/// Links being looked for right now: when Next is pressed while that very track is being
/// prepared, the answer is waited for instead of doing the same work twice.
static LOOKED_FOR: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOOKED_FOR_DONE: Condvar = Condvar::new();

struct LookingFor(String);

impl LookingFor {
    fn wait(key: String) -> Self {
        let mut keys = LOOKED_FOR.lock().unwrap_or_else(|e| e.into_inner());
        while keys.contains(&key) {
            keys = LOOKED_FOR_DONE
                .wait(keys)
                .unwrap_or_else(|e| e.into_inner());
        }
        keys.push(key.clone());
        Self(key)
    }
}

impl Drop for LookingFor {
    fn drop(&mut self) {
        let mut keys = LOOKED_FOR.lock().unwrap_or_else(|e| e.into_inner());
        keys.retain(|key| *key != self.0);
        LOOKED_FOR_DONE.notify_all();
    }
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
        cache.insert(id, &resolved, now);
    }
    Ok(resolved)
}

pub struct ResolveRequest {
    pub key: ResolveKey,
    pub item: YtTrackItem,
    pub force_refresh: bool,
    pub session: Session,
    /// The track plays later: its beginning is loaded as well, so that it starts at once.
    pub ahead: bool,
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
                let soundcloud = soundcloud::is_soundcloud(&request.item);
                let result = if !soundcloud && !request.session.active() {
                    Err("Сессия YouTube завершена".into())
                } else {
                    let key = cache_key(&request.session, &request.item);
                    let _looking = LookingFor::wait(key.clone());
                    resolve_cached(&RESOLVED_CACHE, &key, request.force_refresh, || {
                        if soundcloud {
                            return sc_resolve(&request.item);
                        }
                        yt_resolve(
                            &agent,
                            &request.item,
                            request.force_refresh,
                            &request.session,
                        )
                    })
                };
                let next = result.as_ref().ok().filter(|_| request.ahead);
                let next = next.map(|resolved| resolved.source.clone());
                if responses
                    .send(ResolveResponse {
                        key: request.key,
                        result,
                    })
                    .is_err()
                {
                    break;
                }
                if let Some(TrackSource::HttpVod {
                    url, ext, headers, ..
                }) = next
                {
                    if ext == soundcloud::HLS_EXT {
                        hls::warm(&url);
                    } else {
                        http_source::warm(&url, &headers);
                    }
                }
            }
        })
        .expect("Не удалось запустить resolver YouTube");
    tx
}

/// A SoundCloud track: its HLS stream, fetched fresh (no account, no session).
fn sc_resolve(item: &YtTrackItem) -> Result<ResolvedSource, String> {
    let id = soundcloud::track_id(item).ok_or("Некорректный ID трека SoundCloud")?;
    let stream = soundcloud::stream(id)?;
    let mut updated = stream.track.queue_item();
    // Keep what the list showed when SoundCloud leaves a field empty.
    if updated.thumbnail.is_none() {
        updated.thumbnail = item.thumbnail.clone();
    }
    Ok(ResolvedSource {
        source: soundcloud::track_source(&stream),
        duration_ms: updated.duration_ms.or(item.duration_ms),
        item: updated,
    })
}

pub fn find_js_runtime() -> Option<&'static str> {
    if launcher().is_some() {
        // The launcher passes its own QuickJS.
        return None;
    }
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

/// The stream a player answer offers, with title, artist and cover filled in from it.
fn direct_source(
    item: &YtTrackItem,
    root: &serde_json::Value,
    audio: &innertube::DirectAudio<'_>,
) -> ResolvedSource {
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
    ResolvedSource {
        source: TrackSource::HttpVod {
            url: audio.url.into(),
            ext: audio.ext.into(),
            headers: vec![("User-Agent".into(), innertube::PLAYER_USER_AGENT.into())],
            cover_url: item.thumbnail.clone(),
        },
        duration_ms: item.duration_ms,
        item,
    }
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
    let mut direct_error = None;
    // On a phone the direct request is much faster than starting Python, so it goes first.
    if cfg!(target_os = "android") || session.cookies().is_none() || helper.is_none() {
        match innertube::try_fetch_player(agent, &item.id) {
            Ok(root) => match innertube::direct_audio(&root) {
                Some(audio) => {
                    let resolved = direct_source(item, &root, &audio);
                    // After a rejected URL, verify the replacement before giving it the last retry.
                    if resolved.url_is_fresh()
                        && (!force_refresh
                            || agent
                                .get(audio.url)
                                .header("Range", "bytes=0-0")
                                .call()
                                .is_ok())
                    {
                        NEEDS_HELPER.store(false, Ordering::Relaxed);
                        return Ok(resolved);
                    }
                    direct_error = Some("ссылка на аудио уже недействительна".to_owned());
                }
                None => direct_error = Some(innertube::unplayable_reason(&root)),
            },
            Err(error) => direct_error = Some(error),
        }
    }

    #[cfg(target_os = "android")]
    if let Some(error) = &direct_error {
        crate::app::android_log(&format!("direct: {error}"));
    }
    if cfg!(target_os = "android") {
        let mut ways: Vec<Way<ResolvedSource>> = Vec::new();
        if let Some(bin) = helper {
            // The quick client needs no JavaScript solved (ten and more seconds on a phone), but
            // about every second link of it breaks off after the beginning. The thorough way
            // starts at the same time, so that such a link costs no waiting.
            let quick = (Session::Guest, QUICK_CLIENT);
            let thorough = match session.cookies() {
                Some(_) => (session.clone(), ALL_CLIENTS),
                None => (Session::Guest, GUEST_CLIENTS),
            };
            for (session, clients) in [quick, thorough] {
                let (bin, item, agent) = (bin.clone(), item.clone(), agent.clone());
                ways.push(Box::new(move |cancelled| {
                    let ask = || helper_resolve(&bin, &item, &session, clients, cancelled);
                    let result = if clients == QUICK_CLIENT {
                        whole_link(ask, |found| opens_to_the_end(&agent, found), cancelled)
                    } else {
                        ask()
                    };
                    tell_and_forget(clients, result, cancelled)
                }));
            }
        }
        let Some(resolved) = first_found(ways) else {
            // Why YouTube itself refused says more than how the ways around ended.
            return Err(direct_error.unwrap_or_else(|| "YouTube не ответил".into()));
        };
        NEEDS_HELPER.store(true, Ordering::Relaxed);
        return Ok(resolved);
    }
    let Some(bin) = helper else {
        return Err(format!(
            "{YT_DLP_BIN_NAME} не найден. Нажми I во вкладке YouTube, чтобы скачать."
        ));
    };
    NEEDS_HELPER.store(true, Ordering::Relaxed);
    helper_resolve(&bin, item, session, ALL_CLIENTS, &AtomicBool::new(false))
}

/// Which of YouTube's clients yt-dlp asks as.
const ALL_CLIENTS: &str = "youtube:player_client=android_vr,ios,web,default";
/// Without an account only yt-dlp's own choice gives links the direct request does not.
const GUEST_CLIENTS: &str = "youtube:player_client=default;skip=hls,dash";
/// The one of them whose links need no JavaScript.
const QUICK_CLIENT: &str = "youtube:player_client=visionos;skip=hls,dash";

/// One way to get something; it looks at the flag to learn that it is not needed any more.
type Way<T> = Box<dyn FnOnce(&AtomicBool) -> Option<T> + Send>;

/// What came of one way around YouTube's refusal goes to the phone's log: when a track doesn't
/// play for somebody, that log is all there is to look at.
fn tell_and_forget<T>(way: &str, result: Result<T, String>, cancelled: &AtomicBool) -> Option<T> {
    #[cfg(target_os = "android")]
    if !cancelled.load(Ordering::Relaxed) {
        crate::app::android_log(&match &result {
            Ok(_) => format!("{way}: found"),
            Err(error) => format!("{way}: {error}"),
        });
    }
    let _ = (way, cancelled);
    result.ok()
}

/// Tries all ways at the same time and takes what is found first; the others are told to stop.
fn first_found<T: Send + 'static>(ways: Vec<Way<T>>) -> Option<T> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let (tx, rx) = bounded(ways.len());
    for way in ways {
        let (tx, cancelled) = (tx.clone(), cancelled.clone());
        std::thread::spawn(move || tx.send(way(&cancelled)));
    }
    drop(tx);
    let found = rx.iter().flatten().next();
    cancelled.store(true, Ordering::Relaxed);
    found
}

/// How many times the quick client is asked: whether its link is whole is a matter of chance.
const QUICK_TRIES: usize = 3;

fn whole_link<T>(
    mut ask: impl FnMut() -> Result<T, String>,
    is_whole: impl Fn(&T) -> bool,
    cancelled: &AtomicBool,
) -> Result<T, String> {
    for _ in 0..QUICK_TRIES {
        let found = ask()?;
        if is_whole(&found) {
            return Ok(found);
        }
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
    }
    Err("ссылки обрываются после начала".into())
}

/// Some links of YouTube give the first megabyte only and answer 403 after that.
fn opens_to_the_end(agent: &ureq::Agent, found: &ResolvedSource) -> bool {
    let TrackSource::HttpVod { url, headers, .. } = &found.source else {
        return true;
    };
    let length = url::Url::parse(url).ok().and_then(|url| {
        let (_, length) = url.query_pairs().find(|(key, _)| key == "clen")?;
        length.parse::<u64>().ok()
    });
    let Some(last) = length.and_then(|length| length.checked_sub(1)) else {
        return false;
    };
    let mut request = agent.get(url);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request
        .header(
            "Range",
            format!("bytes={}-{last}", last.saturating_sub(1023)),
        )
        .call()
        .is_ok()
}

/// The link yt-dlp finds, with the account's cookies if there is an account.
fn helper_resolve(
    bin: &PathBuf,
    item: &YtTrackItem,
    session: &Session,
    clients: &str,
    cancelled: &AtomicBool,
) -> Result<ResolvedSource, String> {
    let url = format!("https://music.youtube.com/watch?v={}", item.id);
    let mut args = vec![
        "--ignore-config",
        "--no-playlist",
        "--no-warnings",
        "--socket-timeout",
        "8",
        "--skip-download",
        "--extractor-args",
        clients,
        "-f",
        "bestaudio[ext=webm]/bestaudio[ext=m4a]/bestaudio",
        "--print",
        "%(.{url,ext,http_headers,duration,thumbnail,artist,uploader,title})j",
        url.as_str(),
    ];

    // The link yt-dlp gets is played by the player itself: same IP family on both ends.
    if cfg!(target_os = "android") {
        args.insert(0, "--force-ipv4");
    }
    let started = std::time::Instant::now();
    let out = run_yt_dlp_with_auth(bin, &args, session, cancelled);
    #[cfg(target_os = "android")]
    crate::app::android_log(&format!(
        "yt-dlp [{clients}]: {} in {} ms",
        if out.is_ok() { "resolved" } else { "failed" },
        started.elapsed().as_millis()
    ));
    let _ = started;
    let out = out.map_err(|message| format!("Аудио трека недоступно. {message}"))?;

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
    mp3: bool,
) -> Result<(String, PathBuf), String> {
    if soundcloud::is_soundcloud(item) {
        return soundcloud::download(item, dest_dir, mp3);
    }
    // Without yt-dlp, and first of all on a phone: save the stream the player itself uses.
    // On a phone yt-dlp is slow, so it comes last there.
    let helper = find_yt_dlp();
    let Some(bin) = helper.clone().filter(|_| !cfg!(target_os = "android")) else {
        let direct = yt_download_direct(item, dest_dir, mp3);
        if direct.is_ok() || !cfg!(target_os = "android") {
            return direct;
        }
        let Some(bin) = helper else {
            return direct;
        };
        return yt_download_helper(&bin, item, dest_dir, session, mp3).or(direct);
    };
    yt_download_helper(&bin, item, dest_dir, session, mp3)
}

fn yt_download_helper(
    bin: &PathBuf,
    item: &YtTrackItem,
    dest_dir: &PathBuf,
    session: &Session,
    mp3: bool,
) -> Result<(String, PathBuf), String> {
    let lame = if mp3 {
        Some(lame::find_lame().ok_or("Для mp3 нужен LAME: Настройки (O) → L")?)
    } else {
        None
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
    let mut args = download_args(&tpl_str, &url);
    if cfg!(target_os = "android") {
        args.insert(0, "--force-ipv4".into());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    let output = run_yt_dlp_with_auth(bin, &args, session, &AtomicBool::new(false))?;
    let info = String::from_utf8_lossy(&output.stdout)
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .ok_or("yt-dlp не сообщил, куда сохранил файл")?;
    let downloaded = info
        .get("filepath")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or("yt-dlp не сообщил, куда сохранил файл")?;
    let (downloaded, converted) = match &lame {
        Some(lame) => match to_mp3(lame, &downloaded) {
            Ok(mp3) => (mp3, None),
            Err(e) => (
                downloaded,
                Some(format!("mp3 не получился ({e}), оставлен оригинал")),
            ),
        },
        None => (downloaded, None),
    };
    let finished = match finish_download(&downloaded, &info, item) {
        Ok(()) => item.title.clone(),
        Err(e) => format!("{} (без обложки и тегов: {e})", item.title),
    };
    let finished = match converted {
        Some(note) => format!("{finished} ({note})"),
        None => finished,
    };
    Ok((finished, dest_dir.clone()))
}

/// Download without yt-dlp: the same direct audio stream the player plays (Opus in WebM or
/// AAC in M4A), fetched in ranges, then converted/tagged exactly like a yt-dlp download.
fn yt_download_direct(
    item: &YtTrackItem,
    dest_dir: &PathBuf,
    mp3: bool,
) -> Result<(String, PathBuf), String> {
    use std::io::{Read, Write};
    if !valid_video_id(&item.id) {
        return Err("Некорректный ID YouTube".into());
    }
    let lame = if mp3 {
        Some(lame::find_lame().ok_or("Для mp3 нужен LAME: Настройки (O) → L")?)
    } else {
        None
    };
    let root = innertube::try_fetch_player(&innertube::player_agent(), &item.id)?;
    let audio =
        innertube::direct_audio(&root).ok_or_else(|| innertube::unplayable_reason(&root))?;
    let details = &root["videoDetails"];
    let title = if item.title.starts_with("YouTube · ") || item.title.is_empty() {
        details["title"].as_str().unwrap_or(&item.id).to_owned()
    } else {
        item.title.clone()
    };
    let artist = if matches!(item.artist.as_str(), "" | "YouTube" | "YouTube Music") {
        details["author"]
            .as_str()
            .unwrap_or("YouTube")
            .replace(" - Topic", "")
    } else {
        item.artist.clone()
    };
    let thumbnail = item.thumbnail.clone().or_else(|| {
        details
            .pointer("/thumbnail/thumbnails")?
            .as_array()?
            .last()?["url"]
            .as_str()
            .map(str::to_owned)
    });

    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                    || c.is_control()
                {
                    '_'
                } else {
                    c
                }
            })
            .collect::<String>()
            .trim()
            .trim_end_matches('.')
            .to_owned()
    };
    let downloaded = dest_dir.join(format!(
        "{} - {}.{}",
        clean(&artist),
        clean(&title),
        audio.ext
    ));
    let part = downloaded.with_extension(format!("{}.part", audio.ext));

    let agent = ureq::Agent::config_builder()
        .ip_family(innertube::ip_family())
        .timeout_global(Some(Duration::from_secs(60)))
        .user_agent(innertube::PLAYER_USER_AGENT)
        .http_status_as_error(false)
        .build()
        .new_agent();
    let fetched = (|| -> Result<(), String> {
        const CHUNK: u64 = 1 << 20;
        let mut file = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut offset = 0u64;
        loop {
            let mut resp = agent
                .get(audio.url)
                .header("Range", format!("bytes={}-{}", offset, offset + CHUNK - 1))
                .call()
                .map_err(|e| format!("YouTube: {e}"))?;
            let status = resp.status().as_u16();
            if status == 416 && offset > 0 {
                break;
            }
            if !(200..300).contains(&status) {
                return Err(format!("YouTube ответил {status}"));
            }
            let total = resp
                .headers()
                .get("Content-Range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next()?.parse::<u64>().ok());
            let mut body = Vec::new();
            resp.body_mut()
                .as_reader()
                .read_to_end(&mut body)
                .map_err(|e| e.to_string())?;
            if body.is_empty() {
                break;
            }
            file.write_all(&body).map_err(|e| e.to_string())?;
            offset += body.len() as u64;
            if status == 200 || total.is_some_and(|t| offset >= t) {
                break;
            }
        }
        file.flush().map_err(|e| e.to_string())
    })();
    if let Err(e) = fetched {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &downloaded).map_err(|e| e.to_string())?;

    let mut info = serde_json::json!({ "title": title, "artist": artist });
    if audio.ext == "webm" {
        info["acodec"] = "opus".into();
    }
    if let Some(url) = &thumbnail {
        info["thumbnail"] = url.clone().into();
    }
    let (downloaded, converted) = match &lame {
        Some(lame) => match to_mp3(lame, &downloaded) {
            Ok(mp3) => (mp3, None),
            Err(e) => (
                downloaded,
                Some(format!("mp3 не получился ({e}), оставлен оригинал")),
            ),
        },
        None => (downloaded, None),
    };
    let finished = match finish_download(&downloaded, &info, item) {
        Ok(()) => title,
        Err(e) => format!("{title} (без обложки и тегов: {e})"),
    };
    let finished = match converted {
        Some(note) => format!("{finished} ({note})"),
        None => finished,
    };
    Ok((finished, dest_dir.clone()))
}

/// Re-encodes the downloaded file to `.mp3` next to it and removes the original.
pub(crate) fn to_mp3(lame: &Path, downloaded: &Path) -> Result<PathBuf, String> {
    let target = downloaded.with_extension("mp3");
    let tmp = downloaded.with_extension("mp3.part");
    lame::encode_mp3(lame, downloaded, &tmp).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    std::fs::rename(&tmp, &target).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(downloaded);
    Ok(target)
}

/// WebM/Opus becomes a plain `.opus` file (same audio, repacked); then tags and cover go in.
fn finish_download(downloaded: &Path, info: &Value, item: &YtTrackItem) -> Result<(), String> {
    let text = |key: &str| {
        info.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "NA")
            .map(str::to_owned)
    };
    let mut path = downloaded.to_path_buf();
    let is_webm = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("webm"));
    if is_webm && text("acodec").is_none_or(|c| c.starts_with("opus")) {
        let opus = save::opus_path_for(&path);
        let tmp = opus.with_extension("opus.part");
        save::webm_opus_to_ogg(&path, &tmp).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;
        std::fs::rename(&tmp, &opus).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&path);
        path = opus;
    }
    let tags = save::SavedTags {
        artist: text("artist")
            .or_else(|| text("uploader").map(|u| u.trim_end_matches(" - Topic").to_owned()))
            .unwrap_or_else(|| item.artist.clone()),
        title: text("track")
            .or_else(|| text("title"))
            .unwrap_or_else(|| item.title.clone()),
        album: text("album").unwrap_or_default(),
        year: info
            .get("release_year")
            .and_then(Value::as_u64)
            .or_else(|| text("upload_date").and_then(|d| d.get(..4)?.parse().ok()))
            .map(|y| y as u32),
    };
    let cover = text("thumbnail")
        .or_else(|| item.thumbnail.clone())
        .and_then(|url| save::fetch_cover(&url).ok());
    save::write_tags(&path, &tags, cover)
}

/// yt-dlp arguments for saving one track: the best audio YouTube has, kept as is (Opus ≈160k
/// like the player streams, or AAC 256k with Premium). The final path and metadata are printed
/// as JSON so the player can tag the file itself.
fn download_args(template: &str, url: &str) -> Vec<String> {
    [
        "--ignore-config",
        "--no-playlist",
        "--no-overwrites",
        "--no-simulate",
        "--no-progress",
        // "Artist - Topic" auto-channels: keep only the artist name for file names.
        "--replace-in-metadata",
        "uploader,channel,creator",
        r" - Topic$",
        "",
        "-f",
        DOWNLOAD_FORMAT,
        "-o",
        template,
        "--print",
        "after_move:%(.{filepath,ext,acodec,artist,uploader,track,title,album,release_year,upload_date,thumbnail})j",
        url,
    ]
    .map(String::from)
    .to_vec()
}

/// AAC 256k (Premium only) → Opus (what YouTube plays) → AAC 128k; "drc" copies are
/// loudness-compressed and skipped.
const DOWNLOAD_FORMAT: &str = "bestaudio[format_id=141]/bestaudio[acodec=opus][format_id!*=drc]/bestaudio[ext=m4a][format_id!*=drc]/bestaudio";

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
    fn a_broken_quick_link_is_asked_for_again() {
        let running = AtomicBool::new(false);
        let asked = std::cell::Cell::new(0);
        let next = || {
            asked.set(asked.get() + 1);
            Ok(asked.get())
        };
        assert_eq!(whole_link(next, |n| *n == 2, &running), Ok(2));
        assert!(whole_link(next, |_| false, &running).is_err());
        assert_eq!(asked.get(), 2 + QUICK_TRIES);
        // The other way has found the track meanwhile.
        let stopped = AtomicBool::new(true);
        assert!(whole_link(next, |_| false, &stopped).is_err());
        assert_eq!(asked.get(), 3 + QUICK_TRIES);
    }

    #[test]
    fn the_same_link_is_looked_for_once_at_a_time() {
        let first = LookingFor::wait("test-same".into());
        let _other = LookingFor::wait("test-other".into());
        let (tx, rx) = bounded(1);
        let second = std::thread::spawn(move || {
            let _second = LookingFor::wait("test-same".into());
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(first);
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn the_first_way_that_finds_something_stops_the_other() {
        let (stopped, was_stopped) = bounded(1);
        let endless: Way<u8> = Box::new(move |cancelled| {
            while !cancelled.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = stopped.send(());
            None
        });
        let quick: Way<u8> = Box::new(|_| Some(1));
        assert_eq!(first_found(vec![quick, endless]), Some(1));
        was_stopped.recv_timeout(Duration::from_secs(5)).unwrap();

        // One way finds nothing: the other one is waited for.
        let nothing: Way<u8> = Box::new(|_| None);
        let slow: Way<u8> = Box::new(|_| {
            std::thread::sleep(Duration::from_millis(20));
            Some(2)
        });
        assert_eq!(first_found(vec![nothing, slow]), Some(2));

        let nothing: Way<u8> = Box::new(|_| None);
        assert_eq!(first_found(vec![nothing]), None);
        assert_eq!(first_found::<u8>(Vec::new()), None);
    }

    #[test]
    fn a_link_that_breaks_off_after_the_beginning_is_not_taken() {
        use crate::core::ytm::test_http::server;

        let (base, worker) = server(2, |index, request| {
            assert!(request.target.starts_with("/videoplayback"));
            (if index == 0 { 206 } else { 403 }, Value::Null)
        });
        let link = |query: &str| ResolvedSource {
            item: YtTrackItem {
                id: "SampleID001".into(),
                title: String::new(),
                artist: String::new(),
                webpage_url: String::new(),
                duration_ms: None,
                thumbnail: None,
            },
            source: TrackSource::HttpVod {
                url: format!("{base}/videoplayback{query}"),
                ext: "webm".into(),
                headers: Vec::new(),
                cover_url: None,
            },
            duration_ms: None,
        };
        let agent = innertube::player_agent();
        assert!(opens_to_the_end(&agent, &link("?clen=5000")));
        assert!(!opens_to_the_end(&agent, &link("?clen=5000")));
        // Its length is unknown, so it can't be checked.
        assert!(!opens_to_the_end(&agent, &link("")));
        worker.join().unwrap();
    }

    #[test]
    fn downloads_take_the_best_original_audio_and_report_where_it_went() {
        let url = "https://music.youtube.com/watch?v=SampleID001";
        let args = download_args("D:/Music/%(title)s.%(ext)s", url);
        assert_eq!(args.last().map(String::as_str), Some(url));
        let after = |flag: &str| {
            let i = args.iter().position(|a| a == flag).unwrap();
            args[i + 1].clone()
        };
        assert!(after("-f").contains("acodec=opus"));
        assert!(after("--print").starts_with("after_move:"));
        assert!(after("--print").contains("filepath"));
        assert!(args.contains(&"--no-simulate".into()));
        // No ffmpeg and no re-encoding.
        for flag in [
            "-x",
            "--audio-format",
            "--embed-thumbnail",
            "--embed-metadata",
            "--ffmpeg-location",
        ] {
            assert!(!args.contains(&flag.into()), "{flag}");
        }
    }

    #[test]
    fn cache_honors_signed_expiry_margin_and_default_ttl() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let mut cache = ResolvedCache::default();
        let signed = source("https://example.com/audio?expire=1300");
        cache.insert(&signed.item.id, &signed, now);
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
        cache.insert(&unsigned.item.id, &unsigned, now);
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
    fn links_of_one_account_are_not_used_by_another() {
        let item = source("https://example.com/audio").item;
        let (alice, bob) = (
            Session::fixture_cookies("Alice"),
            Session::fixture_cookies("Bob"),
        );
        let keys = [&Session::Guest, &alice, &bob].map(|session| cache_key(session, &item));
        assert_eq!(keys[0], item.id);
        assert!(keys[1] != keys[0] && keys[1] != keys[2] && keys[2] != keys[0]);
        assert_eq!(cache_key(&alice.clone(), &item), keys[1]);
        let cloud = YtTrackItem {
            id: "sc:42".into(),
            ..item
        };
        assert_eq!(cache_key(&alice, &cloud), cache_key(&bob, &cloud));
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

#[cfg(test)]
mod network_tests {
    use super::*;
    use crate::core::audio::decode::{DecodeStep, TrackDecoder};
    use crate::core::types::Playable;
    use std::time::Instant;

    /// Run by hand: `cargo test --lib live_start_time -- --ignored --nocapture`.
    /// From a tap on a track to the sixteen blocks the player starts with.
    #[test]
    #[ignore = "needs the network"]
    fn live_start_time() {
        let agent = innertube::player_agent();
        for id in ["dQw4w9WgXcQ", "fJ9rUzIMcZQ", "kJQP7kiw5Fk", "9bZkp7q19f0"] {
            let item = YtTrackItem {
                id: id.into(),
                title: format!("YouTube · {id}"),
                artist: "YouTube".into(),
                webpage_url: String::new(),
                duration_ms: None,
                thumbnail: None,
            };
            let started = Instant::now();
            let Ok(resolved) = yt_resolve(&agent, &item, false, &Session::Guest) else {
                println!("{id}: not available");
                continue;
            };
            let link = started.elapsed();
            let playable = Playable {
                track_id: 1,
                source: resolved.source,
                title: String::new(),
                artist: String::new(),
                duration_ms: resolved.duration_ms,
            };
            let mut decoder = TrackDecoder::open(&playable, 48_000, 2, None).unwrap();
            for _ in 0..16 {
                assert!(matches!(decoder.next_block(0), DecodeStep::Block(_)));
            }
            println!("{id}: link {link:?}, sound {:?}", started.elapsed());
        }
    }
}
