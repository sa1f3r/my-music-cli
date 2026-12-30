use super::cookies::{CookieJar, ORIGIN, unix_time};
use super::data_api::{ApiError, decode};
use super::model::{BrowseTarget, Continuation, Mutation, Occurrence, YtmPage, YtmShelfStatus};
use serde_json::{Value, json};
use std::io::Read;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const MAX_RESPONSE: u64 = 8 * 1024 * 1024;

/// IP family for YouTube traffic. Audio links are tied to the address that asked for them; a
/// phone with both IPv6 and IPv4 can ask over one and fetch over the other, and YouTube then
/// answers 403. On Android everything YouTube goes over IPv4 so both ends match.
pub fn ip_family() -> ureq::config::IpFamily {
    if cfg!(target_os = "android") {
        ureq::config::IpFamily::Ipv4Only
    } else {
        ureq::config::IpFamily::Any
    }
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .ip_family(ip_family())
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_global(Some(Duration::from_secs(10)))
        .max_redirects(0)
        .user_agent("Mozilla/5.0")
        .build()
        .new_agent()
}

pub struct MusicApi<'a> {
    agent: &'a ureq::Agent,
    cookies: Option<&'a CookieJar>,
    cancelled: &'a AtomicBool,
    base: &'a str,
}

impl<'a> MusicApi<'a> {
    pub fn new(
        agent: &'a ureq::Agent,
        cookies: Option<&'a CookieJar>,
        cancelled: &'a AtomicBool,
    ) -> Self {
        Self {
            agent,
            cookies,
            cancelled,
            base: ORIGIN,
        }
    }

    pub fn page(
        &self,
        target: &BrowseTarget,
        token: Option<&Continuation>,
    ) -> Result<YtmPage, YtmShelfStatus> {
        let (endpoint, mut payload) = match target {
            BrowseTarget::Home => ("browse", json!({"browseId": "FEmusic_home"})),
            BrowseTarget::Explore => ("browse", json!({"browseId": "FEmusic_explore"})),
            BrowseTarget::Browse { id, params } => {
                let mut payload = json!({"browseId": id});
                if let Some(params) = params {
                    payload["params"] = json!(params);
                }
                ("browse", payload)
            }
            BrowseTarget::Playlist(id) => ("browse", json!({"browseId": format!("VL{id}")})),
            BrowseTarget::Search(query) => ("search", json!({"query": query})),
            BrowseTarget::Video(id) => {
                return Ok(YtmPage {
                    title: "Прямая ссылка".into(),
                    shelves: vec![super::model::YtmShelf {
                        title: "Видео".into(),
                        items: vec![super::model::track(
                            id,
                            format!("YouTube · {id}"),
                            "YouTube Music".into(),
                            None,
                            None,
                            None,
                        )],
                        continuation: None,
                    }],
                    ..YtmPage::default()
                });
            }
            BrowseTarget::Watch {
                video_id,
                playlist_id,
                params,
            } => {
                let mut payload = json!({"videoId": video_id, "isAudioOnly": true,
                "tunerSettingValue": "AUTOMIX_SETTING_NORMAL"});
                if let Some(id) = playlist_id {
                    payload["playlistId"] = json!(id);
                }
                if let Some(params) = params {
                    payload["params"] = json!(params);
                }
                ("next", payload)
            }
            BrowseTarget::Library if self.cookies.is_some() => {
                ("browse", json!({"browseId": "FEmusic_liked_playlists"}))
            }
            BrowseTarget::Likes if self.cookies.is_some() => {
                ("browse", json!({"browseId": "VLLM"}))
            }
            BrowseTarget::Wave if self.cookies.is_some() => (
                "next",
                json!({"playlistId": "RDTMAK5uy_kset8DisdE7LSD4TNjEVvrKRTmG7a56sY",
                "isAudioOnly": true, "enablePersistentPlaylistPanel": true,
                "tunerSettingValue": "AUTOMIX_SETTING_NORMAL"}),
            ),
            _ => return Err(YtmShelfStatus::AccessDenied),
        };
        if token.is_some() {
            payload = json!({});
        }
        let root = self
            .call(endpoint, payload, token)
            .map_err(ApiError::status)?;
        let mut page = super::parse::page(endpoint, &root)?;
        if *target == BrowseTarget::Library {
            page.title = "Плейлисты YouTube Music".into();
        } else if *target == BrowseTarget::Likes {
            page.title = "Понравившаяся музыка YouTube Music".into();
        }
        Ok(page)
    }

    fn call(
        &self,
        endpoint: &str,
        mut payload: Value,
        token: Option<&Continuation>,
    ) -> Result<Value, ApiError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(ApiError::Cancelled);
        }
        let version = "1.20261125.01.00";
        payload["context"] = json!({"client": {"clientName": "WEB_REMIX",
            "clientVersion": version, "hl": "en"}});
        let path = format!("/youtubei/v1/{endpoint}");
        let url = format!("{}{path}?prettyPrint=false", self.base);
        let mut request = self
            .agent
            .post(&url)
            .header("Origin", ORIGIN)
            .header("X-YouTube-Client-Name", "67")
            .header("X-YouTube-Client-Version", version);
        if let Some(cookies) = self.cookies {
            let (cookie, authorization, auth_user) = cookies
                .headers(&path, unix_time())
                .ok_or(ApiError::Denied)?;
            request = request
                .header("Cookie", cookie)
                .header("Authorization", authorization)
                .header("X-Goog-AuthUser", auth_user)
                .header("X-Origin", ORIGIN);
        }
        if let Some(token) = token {
            request = request
                .query("continuation", &token.0)
                .query("ctoken", &token.0);
        }
        // The status stays an answer here: its page tells why.
        let request = request.config().http_status_as_error(false).build();
        let mut response = request.send_json(payload);
        if let Ok(answer) = &mut response
            && !answer.status().is_success()
        {
            let code = answer.status().as_u16();
            if is_blocked(answer) {
                #[cfg(target_os = "android")]
                crate::app::android_log(&format!("YouTube запрос: {code}, адрес закрыт Google"));
                return Err(ApiError::Blocked);
            }
            if code >= 400 {
                response = Err(ureq::Error::StatusCode(code));
            }
        }
        decode(response)
    }

    pub fn account(&self) -> Result<String, ApiError> {
        fn find(node: &Value) -> Option<String> {
            if let Some(header) = node.get("activeAccountHeaderRenderer") {
                let name = &header["accountName"];
                return name["simpleText"]
                    .as_str()
                    .or_else(|| name["runs"][0]["text"].as_str())
                    .filter(|name| !name.trim().is_empty())
                    .map(str::to_owned);
            }
            if let Some(array) = node.as_array() {
                array.iter().find_map(find)
            } else {
                node.as_object()?.values().find_map(find)
            }
        }
        if self.cookies.is_none() {
            return Err(ApiError::Denied);
        }
        let root = self.call("account/account_menu", json!({}), None)?;
        find(&root).ok_or(ApiError::Denied)
    }

    pub fn mutate(&self, action: &Mutation) -> Result<(), ApiError> {
        if self.cookies.is_none() {
            return Err(ApiError::Denied);
        }
        let (endpoint, payload) = match action {
            Mutation::Create(title) => (
                "playlist/create",
                json!({
                    "title": title, "description": "", "privacyStatus": "PRIVATE"
                }),
            ),
            Mutation::Add {
                playlist: BrowseTarget::Playlist(id),
                video_id,
            } => (
                "browse/edit_playlist",
                json!({"playlistId": id, "actions": [{
                    "action": "ACTION_ADD_VIDEO", "addedVideoId": video_id, "dedupeOption": "DEDUPE_OPTION_SKIP"
                }]}),
            ),
            Mutation::Remove {
                playlist: BrowseTarget::Playlist(id),
                video_id,
                occurrence: Occurrence::Music(occurrence),
            } => (
                "browse/edit_playlist",
                json!({"playlistId": id, "actions": [{
                    "action": "ACTION_REMOVE_VIDEO", "removedVideoId": video_id, "setVideoId": occurrence
                }]}),
            ),
            Mutation::Rate { video_id, liked } => (
                if *liked {
                    "like/like"
                } else {
                    "like/removelike"
                },
                json!({"target": {"videoId": video_id}}),
            ),
            _ => return Err(ApiError::Denied),
        };
        let response = self.call(endpoint, payload, None)?;
        if response.get("error").is_some() || response["status"] == "STATUS_FAILED" {
            return Err(ApiError::Denied);
        }
        if (endpoint == "playlist/create" && response["playlistId"].is_string())
            || response["status"] == "STATUS_SUCCEEDED"
            || (endpoint.starts_with("like/")
                && (response.is_null()
                    || response.get("actions").is_some()
                    || response.get("responseContext").is_some()))
        {
            Ok(())
        } else {
            Err(ApiError::Uncertain)
        }
    }
}

/// Google's "Sorry..." page, or the way to it: too many requests came from this address (often
/// it is a VPN shared by many). An account or another section would not help.
fn is_blocked(answer: &mut ureq::http::Response<ureq::Body>) -> bool {
    let to_sorry = answer
        .headers()
        .get("location")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("/sorry/"));
    to_sorry
        || matches!(answer.status().as_u16(), 403 | 429)
            && answer
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_string()
                .is_ok_and(|page| page.contains("<title>Sorry..."))
}

const PLAYER_VERSION: &str = "1.65.10";
pub const PLAYER_USER_AGENT: &str = "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip";

/// One agent for every track, so that the next request goes over the open connection.
pub fn player_agent() -> ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(new_player_agent);
    AGENT.clone()
}

fn new_player_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        // The link works only from the address that asked for it: the same family as playback.
        .ip_family(ip_family())
        .timeout_connect(Some(Duration::from_secs(5)))
        .max_idle_age(Duration::from_secs(90))
        // Phones on mobile data need longer for DNS + TLS + the ~100 KB answer.
        .timeout_global(Some(Duration::from_secs(if cfg!(target_os = "android") {
            15
        } else {
            4
        })))
        .user_agent(PLAYER_USER_AGENT)
        .build()
        .new_agent()
}

pub struct DirectAudio<'a> {
    pub url: &'a str,
    pub ext: &'static str,
    pub duration_ms: u64,
}

/// The player answer for a video (stream URLs), or why it failed (network, HTTP status,
/// bad answer). A network failure is retried once.
pub fn try_fetch_player(agent: &ureq::Agent, video_id: &str) -> Result<Value, String> {
    match fetch_player_once(agent, video_id) {
        Err(error) if !error.starts_with("HTTP") => fetch_player_once(agent, video_id),
        result => result,
    }
}

fn fetch_player_once(agent: &ureq::Agent, video_id: &str) -> Result<Value, String> {
    let payload = json!({"videoId": video_id, "context": {"client": {
        "clientName": "ANDROID_VR", "clientVersion": PLAYER_VERSION,
        "deviceMake": "Oculus", "deviceModel": "Quest 3", "androidSdkVersion": 32,
        "osName": "Android", "osVersion": "12L", "hl": "en"
    }}});
    let mut response = agent
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("X-YouTube-Client-Name", "28")
        .header("X-YouTube-Client-Version", PLAYER_VERSION)
        .send_json(payload)
        .map_err(|error| match error {
            ureq::Error::StatusCode(code) => format!("HTTP {code}"),
            error => format!("нет связи с YouTube ({error})"),
        })?;
    serde_json::from_reader(response.body_mut().as_reader().take(MAX_RESPONSE))
        .map_err(|_| "YouTube прислал непонятный ответ".to_owned())
}

/// YouTube does not trust the address and wants an account.
pub fn asks_for_account(root: &Value) -> bool {
    let status = &root["playabilityStatus"];
    let reason = status["reason"].as_str().unwrap_or_default().to_lowercase();
    status["status"].as_str() == Some("LOGIN_REQUIRED") && reason.contains("bot")
}

/// Why a player answer has no playable audio, in words for the status line.
pub fn unplayable_reason(root: &Value) -> String {
    let status = &root["playabilityStatus"];
    if asks_for_account(root) {
        return "YouTube не отдаёт этот трек без входа (так бывает через VPN и мобильный \
                интернет). Помогает другой сервер VPN или вход: меню → Войти в YouTube"
            .to_owned();
    }
    match status["reason"]
        .as_str()
        .or_else(|| status["status"].as_str())
    {
        Some(reason) => format!("видео недоступно: {reason}"),
        None => "YouTube не дал ссылку на аудио".to_owned(),
    }
}

pub fn direct_audio(root: &Value) -> Option<DirectAudio<'_>> {
    if root
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        != Some("OK")
    {
        return None;
    }
    let positive = |value: &Value| {
        value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|n| *n > 0)
    };
    root.pointer("/streamingData/adaptiveFormats")?
        .as_array()?
        .iter()
        .filter_map(|format| {
            let mime = format["mimeType"].as_str()?;
            let ext = if mime.starts_with("audio/webm;") && mime.contains("opus") {
                "webm"
            } else if mime.starts_with("audio/mp4;") && mime.contains("mp4a") {
                "m4a"
            } else {
                return None;
            };
            let url = format["url"].as_str()?;
            let parsed = url::Url::parse(url).ok()?;
            if parsed.scheme() != "https" || parsed.host_str().is_none() {
                return None;
            }
            positive(&format["contentLength"])?;
            let duration_ms = positive(&format["approxDurationMs"])?;
            let bitrate = positive(&format["bitrate"])?;
            Some((
                bitrate,
                ext == "webm",
                DirectAudio {
                    url,
                    ext,
                    duration_ms,
                },
            ))
        })
        .max_by_key(|(bitrate, webm, _)| (*bitrate, *webm))
        .map(|(_, _, audio)| audio)
}

#[cfg(test)]
mod tests {

    #[test]
    fn mixed_search_sends_partial_query_without_type_filter() {
        use crate::core::ytm::test_http::server;

        let (base, worker) = server(1, |_, request| {
            assert_eq!(request.method, "POST");
            assert_eq!(
                request.target.split('?').next(),
                Some("/youtubei/v1/search")
            );
            let body = request.json();
            assert_eq!(body["query"], "night dr");
            assert!(body.get("params").is_none());
            (
                200,
                serde_json::from_str(include_str!(
                    "../../../tests/fixtures/ytm/search_top_result.json"
                ))
                .unwrap(),
            )
        });
        let agent = agent();
        let cancel = AtomicBool::new(false);
        let music = MusicApi {
            agent: &agent,
            cookies: None,
            cancelled: &cancel,
            base: &base,
        };
        let results = music
            .page(&BrowseTarget::Search("night dr".into()), None)
            .unwrap();
        assert_eq!(results.shelves[0].items[0].title(), "Night Drive");
        assert_eq!(results.shelves[1].items[0].title(), "Night Album");
        worker.join().unwrap();
    }

    #[test]
    fn a_blocked_address_is_told_from_a_closed_section() {
        use std::io::{BufRead, BufReader, Read, Write};

        let sorry = "<html><head><title>Sorry...</title></head><body>automated queries</body>";
        let answers = [
            ("403 Forbidden", "Content-Type: text/html\r\n", sorry),
            (
                "302 Found",
                "Location: https://www.google.com/sorry/index\r\n",
                "",
            ),
            (
                "403 Forbidden",
                "Content-Type: application/json\r\n",
                r#"{"error":{"code":403}}"#,
            ),
        ];
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            for (status, header, body) in answers {
                let mut reader = BufReader::new(listener.accept().unwrap().0);
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(length) = line.to_lowercase().strip_prefix("content-length:") {
                        size = length.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                }
                reader.read_exact(&mut vec![0; size]).unwrap();
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let agent = agent();
        let cancel = AtomicBool::new(false);
        let music = MusicApi {
            agent: &agent,
            cookies: None,
            cancelled: &cancel,
            base: &base,
        };
        let search = || {
            music
                .page(&BrowseTarget::Search("everlong".into()), None)
                .unwrap_err()
        };
        assert_eq!(search(), ApiError::Blocked.status());
        assert_eq!(search(), ApiError::Blocked.status());
        assert_eq!(search(), YtmShelfStatus::AccessDenied);
        worker.join().unwrap();
    }

    #[test]
    fn signed_music_session_mutates_exact_entries_and_continues_the_personal_mix() {
        use crate::core::ytm::model::YtmItem;
        use crate::core::ytm::test_http::server;

        let (base, worker) = server(8, |index, request| {
            assert_eq!(request.method, "POST");
            assert_eq!(request.header("Cookie"), Some("SAPISID=fixture"));
            assert!(
                request
                    .header("Authorization")
                    .unwrap()
                    .starts_with("SAPISIDHASH ")
            );
            assert_eq!(request.header("X-Goog-AuthUser"), Some("2"));
            let body = request.json();
            assert_eq!(body["context"]["client"]["clientName"], "WEB_REMIX");
            let endpoint = request.target.split('?').next().unwrap();
            match index {
                0 => {
                    assert_eq!(endpoint, "/youtubei/v1/account/account_menu");
                    (
                        200,
                        json!({"actions": [{"activeAccountHeaderRenderer": {
                            "accountName": {"runs": [{"text": "Fixture Music account"}]}
                        }}]}),
                    )
                }
                1 => {
                    assert_eq!(endpoint, "/youtubei/v1/playlist/create");
                    assert_eq!(body["privacyStatus"], "PRIVATE");
                    (200, json!({"playlistId": "PLanon"}))
                }
                2 => {
                    assert_eq!(endpoint, "/youtubei/v1/browse/edit_playlist");
                    assert_eq!(body["actions"][0]["addedVideoId"], "SampleID001");
                    (200, json!({"status": "STATUS_SUCCEEDED"}))
                }
                3 => {
                    assert_eq!(endpoint, "/youtubei/v1/browse/edit_playlist");
                    assert_eq!(body["actions"].as_array().unwrap().len(), 1);
                    assert_eq!(body["actions"][0]["removedVideoId"], "SampleID001");
                    assert_eq!(body["actions"][0]["setVideoId"], "occurrence_b");
                    (200, json!({"status": "STATUS_SUCCEEDED"}))
                }
                4 | 5 => {
                    assert_eq!(
                        endpoint,
                        if index == 4 {
                            "/youtubei/v1/like/like"
                        } else {
                            "/youtubei/v1/like/removelike"
                        }
                    );
                    assert_eq!(body["target"]["videoId"], "SampleID001");
                    (200, json!({"responseContext": {}}))
                }
                6 => {
                    assert_eq!(endpoint, "/youtubei/v1/next");
                    assert!(body["playlistId"].as_str().unwrap().starts_with("RDTMAK5"));
                    (
                        200,
                        json!({"contents": {"playlistPanelRenderer": {
                            "contents": [{"playlistPanelVideoRenderer": {"title": {"simpleText": "First"}, "videoId": "SampleID001"}}],
                            "continuations": [{"nextRadioContinuationData": {"continuation": "fixture-wave"}}]
                        }}}),
                    )
                }
                7 => {
                    assert_eq!(endpoint, "/youtubei/v1/next");
                    assert_eq!(request.params()["continuation"], "fixture-wave");
                    (
                        200,
                        json!({"continuationContents": {"playlistPanelContinuation": {
                            "contents": [{"playlistPanelVideoRenderer": {"title": {"simpleText": "Second"}, "videoId": "SampleID002"}}]
                        }}}),
                    )
                }
                _ => unreachable!(),
            }
        });
        let agent = agent();
        let jar = CookieJar::fixture();
        let cancel = AtomicBool::new(false);
        let music = MusicApi {
            agent: &agent,
            cookies: Some(&jar),
            cancelled: &cancel,
            base: &base,
        };
        assert_eq!(music.account().unwrap(), "Fixture Music account");
        music
            .mutate(&Mutation::Create("Fixture title".into()))
            .unwrap();
        let playlist = BrowseTarget::Playlist("PLanon".into());
        music
            .mutate(&Mutation::Add {
                playlist: playlist.clone(),
                video_id: "SampleID001".into(),
            })
            .unwrap();
        let fixture = include_str!("../../../tests/fixtures/ytm/playlist.json");
        let page =
            super::super::parse::page("browse", &serde_json::from_str(fixture).unwrap()).unwrap();
        let YtmItem::Track {
            occurrence: Some(occurrence),
            ..
        } = &page.shelves[0].items[1]
        else {
            panic!()
        };
        music
            .mutate(&Mutation::Remove {
                playlist,
                video_id: "SampleID001".into(),
                occurrence: occurrence.clone(),
            })
            .unwrap();
        for liked in [true, false] {
            music
                .mutate(&Mutation::Rate {
                    video_id: "SampleID001".into(),
                    liked,
                })
                .unwrap();
        }
        let first = music.page(&BrowseTarget::Wave, None).unwrap();
        let token = first.shelves[0].continuation.as_ref().unwrap();
        let next = music.page(&BrowseTarget::Wave, Some(token)).unwrap();
        assert_eq!(first.shelves[0].items[0].title(), "First");
        assert_eq!(next.shelves[0].items[0].title(), "Second");
        worker.join().unwrap();
    }

    use super::*;

    #[test]
    fn player_picks_best_playable_direct_audio() {
        let audio = |mime: &str, bitrate: u64, url: &str| {
            json!({
                "mimeType": mime, "bitrate": bitrate, "url": url,
                "contentLength": "4321000", "approxDurationMs": "123456"
            })
        };
        let opus = "audio/webm; codecs=\"opus\"";
        let aac = "audio/mp4; codecs=\"mp4a.40.2\"";
        let mut ciphered = audio(opus, 500, "");
        ciphered.as_object_mut().unwrap().remove("url");
        ciphered["signatureCipher"] = json!("s=cipher&url=https%3A...");
        let mut no_length = audio(opus, 400, "https://example.com/no-length");
        no_length["contentLength"] = json!("0");
        let mut root = json!({
            "playabilityStatus": {"status": "OK"},
            "streamingData": {"adaptiveFormats": [
                ciphered, no_length,
                audio("video/mp4", 900, "https://example.com/video"),
                audio(aac, 160, "https://example.com/aac"),
                audio(opus, 160, "https://example.com/opus"),
                audio(opus, 120, "https://example.com/low"),
            ]}
        });
        let selected = direct_audio(&root).unwrap();
        assert_eq!(
            (selected.url, selected.ext, selected.duration_ms),
            ("https://example.com/opus", "webm", 123456)
        );
        root["streamingData"]["adaptiveFormats"][3]["bitrate"] = json!(192);
        assert_eq!(direct_audio(&root).unwrap().ext, "m4a");
        root["playabilityStatus"]["status"] = json!("LOGIN_REQUIRED");
        assert!(direct_audio(&root).is_none());
    }
}

#[cfg(test)]
mod network_tests {
    /// Run by hand: `cargo test --lib live_player -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn live_player_gives_direct_audio() {
        let agent = super::player_agent();
        let root = super::try_fetch_player(&agent, "dQw4w9WgXcQ").expect("player answer");
        match super::direct_audio(&root) {
            Some(audio) => println!("ok: {} {} ms", audio.ext, audio.duration_ms),
            None => panic!("{}", super::unplayable_reason(&root)),
        }
    }

    /// Run by hand: `cargo test --lib live_catalog_search -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the network"]
    fn live_catalog_search() {
        use super::super::model::BrowseTarget;

        let agent = super::agent();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let page = super::MusicApi::new(&agent, None, &cancelled)
            .page(&BrowseTarget::Search("Everlong".into()), None);
        println!("{:?}", page.map(|page| page.shelves.len()));
    }
}
