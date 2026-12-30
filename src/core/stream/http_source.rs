use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::Duration;
use symphonia::core::io::MediaSource;

const PAGE_SIZE: usize = 256 * 1024;
const MAX_CACHED_PAGES: usize = 96;
pub const EXPIRED_URL: &str = "Срок действия ссылки на аудио истёк";
pub const NETWORK_ERROR: &str = "Ошибка HTTP-потока";

/// A page of the file, readable while the rest of it is still on its way.
#[derive(Default)]
struct Page {
    state: Mutex<PageState>,
    grown: Condvar,
}

#[derive(Default)]
struct PageState {
    data: Vec<u8>,
    /// Set once nothing more will come.
    end: Option<Result<(), (io::ErrorKind, String)>>,
}

impl Page {
    /// Copies what there is from `offset`, waiting for the first byte. The flag says that the
    /// whole page (`length` bytes) is here.
    fn read(&self, offset: usize, length: usize, buf: &mut [u8]) -> io::Result<(usize, bool)> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.data.len() > offset {
                let count = (state.data.len() - offset).min(buf.len());
                buf[..count].copy_from_slice(&state.data[offset..offset + count]);
                return Ok((count, state.data.len() == length));
            }
            match &state.end {
                Some(Err((kind, message))) => return Err(io::Error::new(*kind, message.clone())),
                Some(Ok(())) => return Err(invalid_range()),
                None => state = self.grown.wait(state).unwrap(),
            }
        }
    }

    fn failed(&self) -> bool {
        matches!(self.state.lock().unwrap().end, Some(Err(_)))
    }

    fn finish(&self, end: Result<(), io::Error>) {
        self.state.lock().unwrap().end = Some(end.map_err(|e| (e.kind(), e.to_string())));
        self.grown.notify_all();
    }

    /// Takes the body of an answer in as it arrives, up to `length` bytes of the page in all.
    fn fill(self: &Arc<Self>, body: impl Read, length: usize) -> io::Result<()> {
        // One byte more than asked for shows a server that sends the wrong range.
        let have = self.state.lock().unwrap().data.len();
        let mut body = body.take((length - have) as u64 + 1);
        let mut chunk = [0; 16 * 1024];
        loop {
            // The track was skipped: nobody will read the rest.
            if Arc::strong_count(self) == 1 {
                return Ok(());
            }
            let count = body.read(&mut chunk)?;
            let mut state = self.state.lock().unwrap();
            if count == 0 {
                return if state.data.len() == length {
                    Ok(())
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                };
            }
            if state.data.len() + count > length {
                return Err(invalid_range());
            }
            state.data.extend_from_slice(&chunk[..count]);
            drop(state);
            self.grown.notify_all();
        }
    }
}

pub struct RangeMediaSource {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    total_len: Option<u64>,
    sequential: Option<Mutex<ureq::BodyReader<'static>>>,
    pos: u64,
    cache: HashMap<u64, Arc<Page>>,
    lru: VecDeque<u64>,
    /// The page after the one being read, on its way in a thread of its own: the audio thread
    /// reads here, and a request of its own would eat up the decoded sound.
    ahead: Option<(u64, Arc<Page>)>,
}

/// One agent for all tracks: a page every quarter of a minute or so goes over the connection
/// that is already there, without a new TLS handshake.
static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .ip_family(crate::core::ytm::innertube::ip_family())
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(20)))
        .max_idle_age(Duration::from_secs(90))
        .build()
        .new_agent()
});

/// Beginnings of tracks that are likely to be played next, by URL.
static WARM: Mutex<Vec<(String, RangeMediaSource)>> = Mutex::new(Vec::new());
const MAX_WARM: usize = 2;

/// Opens the source of the next track beforehand: it then starts at once.
pub fn warm(url: &str, headers: &[(String, String)]) {
    if WARM.lock().unwrap().iter().any(|(known, _)| known == url) {
        return;
    }
    if let Ok(source) = RangeMediaSource::connect(url.to_owned(), headers.to_vec())
        && source.is_seekable()
    {
        let mut warm = WARM.lock().unwrap();
        if warm.len() == MAX_WARM {
            warm.remove(0);
        }
        warm.push((url.to_owned(), source));
    }
}

impl RangeMediaSource {
    pub fn open(url: String, headers: Vec<(String, String)>) -> io::Result<Self> {
        let ready = {
            let mut warm = WARM.lock().unwrap();
            let at = warm.iter().position(|(known, _)| *known == url);
            at.map(|at| warm.remove(at).1)
        };
        match ready {
            Some(source) if !source.cache[&0].failed() => Ok(source),
            _ => Self::connect(url, headers),
        }
    }

    fn connect(url: String, headers: Vec<(String, String)>) -> io::Result<Self> {
        let mut source = Self {
            agent: AGENT.clone(),
            url,
            headers,
            total_len: None,
            sequential: None,
            pos: 0,
            cache: HashMap::new(),
            lru: VecDeque::new(),
            ahead: None,
        };
        let end = PAGE_SIZE as u64 - 1;
        let response = request(&source.agent, &source.url, &source.headers, 0, end)?;
        if response.status().as_u16() == 200 {
            source.total_len = response
                .headers()
                .get("content-length")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok());
            source.sequential = Some(Mutex::new(response.into_body().into_reader()));
        } else {
            let total = check_range(&response, 0, end, None)?;
            source.total_len = Some(total);
            let page = source.spawn_page(0, &RETRIES, Some(response))?;
            source.insert_page(0, page);
        }
        Ok(source)
    }

    fn page_len(&self, index: u64) -> usize {
        let start = index * PAGE_SIZE as u64;
        (self.total_len.unwrap_or(0).saturating_sub(start)).min(PAGE_SIZE as u64) as usize
    }

    /// Starts loading a page; `answer` is a checked answer that already brings it.
    fn spawn_page(
        &self,
        index: u64,
        pauses: &'static [u64],
        answer: Option<ureq::http::Response<ureq::Body>>,
    ) -> io::Result<Arc<Page>> {
        let page = Arc::new(Page::default());
        let (agent, url, headers) = (self.agent.clone(), self.url.clone(), self.headers.clone());
        let (total, length) = (self.total_len.unwrap_or(0), self.page_len(index));
        let filled = page.clone();
        std::thread::Builder::new()
            .name("read-ahead".into())
            .spawn(move || {
                let end = load_page(
                    &agent, &url, &headers, index, total, length, pauses, answer, &filled,
                );
                filled.finish(end);
            })?;
        Ok(page)
    }

    fn insert_page(&mut self, index: u64, page: Arc<Page>) {
        if self.lru.len() == MAX_CACHED_PAGES
            && let Some(old) = self.lru.pop_front()
        {
            self.cache.remove(&old);
        }
        self.cache.insert(index, page);
        self.lru.push_back(index);
    }

    fn forget_page(&mut self, index: u64) {
        self.cache.remove(&index);
        self.lru.retain(|&page| page != index);
    }

    /// The page and whether it was asked for ahead of time.
    fn page(&mut self, index: u64) -> io::Result<(Arc<Page>, bool)> {
        if let Some(position) = self.lru.iter().position(|&page| page == index) {
            if position + 1 != self.lru.len() {
                self.lru.remove(position);
                self.lru.push_back(index);
            }
            return Ok((self.cache[&index].clone(), false));
        }
        let (page, early) = match self.ahead.take() {
            Some((ahead, page)) if ahead == index => (page, true),
            other => {
                self.ahead = other;
                (self.spawn_page(index, &RETRIES, None)?, false)
            }
        };
        self.insert_page(index, page.clone());
        Ok((page, early))
    }

    fn read_page(&mut self, index: u64, offset: usize, buf: &mut [u8]) -> io::Result<usize> {
        let length = self.page_len(index);
        let (page, early) = self.page(index)?;
        let mut read = page.read(offset, length, buf);
        if read.is_err() {
            self.forget_page(index);
            if early {
                // A page that has failed on its way here is asked for just once more: this thread
                // also has to hear Pause and Next.
                let page = self.spawn_page(index, &[], None)?;
                self.insert_page(index, page.clone());
                read = page.read(offset, length, buf);
                if read.is_err() {
                    self.forget_page(index);
                }
            }
        }
        let (count, whole) = read?;
        // The next page must not take the line from the one that is still coming.
        if whole {
            self.look_ahead(index + 1);
        }
        Ok(count)
    }

    fn look_ahead(&mut self, index: u64) {
        if self.page_len(index) == 0
            || self.cache.contains_key(&index)
            || self.ahead.as_ref().is_some_and(|(page, _)| *page == index)
        {
            return;
        }
        self.ahead = self
            .spawn_page(index, &RETRIES, None)
            .ok()
            .map(|page| (index, page));
    }
}

fn request(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    start: u64,
    end: u64,
) -> io::Result<ureq::http::Response<ureq::Body>> {
    let mut req = agent
        .get(url)
        .header("Accept-Encoding", "identity")
        .header("Range", &format!("bytes={start}-{end}"));
    for (key, value) in headers {
        if !key.eq_ignore_ascii_case("accept-encoding") && !key.eq_ignore_ascii_case("range") {
            req = req.header(key.as_str(), value.as_str());
        }
    }
    req.call().map_err(|error| match error {
        ureq::Error::StatusCode(403 | 410) => {
            io::Error::new(io::ErrorKind::PermissionDenied, EXPIRED_URL)
        }
        _ => io::Error::other(format!("{NETWORK_ERROR}: {error}")),
    })
}

/// Pauses before the tries that follow a lost connection, in milliseconds.
const RETRIES: [u64; 2] = [300, 1500];

/// One page. A lost connection (a phone going from Wi-Fi to mobile) is tried again after `pauses`,
/// from the byte where it broke off.
#[allow(clippy::too_many_arguments)]
fn load_page(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    index: u64,
    total: u64,
    length: usize,
    pauses: &[u64],
    mut answer: Option<ureq::http::Response<ureq::Body>>,
    page: &Arc<Page>,
) -> io::Result<()> {
    let start = index * PAGE_SIZE as u64;
    let end = start + length as u64 - 1;
    let mut pauses = pauses.iter().copied();
    loop {
        let from = start + page.state.lock().unwrap().data.len() as u64;
        let filled = match answer.take() {
            Some(response) => Ok(response),
            None => request(agent, url, headers, from, end).and_then(|response| {
                check_range(&response, from, end, Some(total)).map(|_| response)
            }),
        }
        .and_then(|response| page.fill(response.into_body().into_reader(), length));
        match filled {
            Ok(()) => return Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
                ) =>
            {
                return Err(error);
            }
            Err(error) => match pauses.next() {
                Some(pause) if Arc::strong_count(page) > 1 => {
                    std::thread::sleep(Duration::from_millis(pause));
                }
                _ => return Err(io::Error::other(format!("{NETWORK_ERROR}: {error}"))),
            },
        }
    }
}

fn invalid_range() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "Некорректный ответ HTTP Range (206 / Content-Range)",
    )
}

/// The answer brings exactly the range asked for; returns the length of the whole file.
fn check_range(
    response: &ureq::http::Response<ureq::Body>,
    start: u64,
    requested_end: u64,
    expected_total: Option<u64>,
) -> io::Result<u64> {
    if response.status().as_u16() != 206 {
        return Err(invalid_range());
    }
    let value = response
        .headers()
        .get("content-range")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes "))
        .ok_or_else(invalid_range)?;
    let (interval, total) = value.split_once('/').ok_or_else(invalid_range)?;
    let (from, to) = interval.split_once('-').ok_or_else(invalid_range)?;
    let total: u64 = total.parse().map_err(|_| invalid_range())?;
    let end = requested_end.min(total.saturating_sub(1));
    if total <= start
        || expected_total.is_some_and(|known| known != total)
        || from.parse() != Ok(start)
        || to.parse() != Ok(end)
    {
        return Err(invalid_range());
    }
    Ok(total)
}

impl Read for RangeMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(body) = &mut self.sequential {
            return body
                .get_mut()
                .map_err(|_| io::Error::other("HTTP-поток недоступен"))?
                .read(buf);
        }
        if buf.is_empty() || self.total_len.is_some_and(|len| self.pos >= len) {
            return Ok(0);
        }
        let offset = (self.pos % PAGE_SIZE as u64) as usize;
        let count = self.read_page(self.pos / PAGE_SIZE as u64, offset, buf)?;
        self.pos += count as u64;
        Ok(count)
    }
}

impl Seek for RangeMediaSource {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        if !self.is_seekable() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "HTTP-поток без перемотки",
            ));
        }
        self.pos = match style {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.total_len.unwrap().checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Некорректная позиция"))?;
        Ok(self.pos)
    }
}

impl MediaSource for RangeMediaSource {
    fn is_seekable(&self) -> bool {
        self.sequential.is_none()
    }

    fn byte_len(&self) -> Option<u64> {
        self.total_len
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::{self, JoinHandle};

    pub struct Server {
        pub url: String,
        requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl Server {
        pub fn start(respond: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let url = format!("http://{}/audio", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let (record, quit) = (requests.clone(), stop.clone());
            let worker = thread::spawn(move || {
                while !quit.load(Ordering::Acquire) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        Err(error) => panic!("{error}"),
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let mut buffer = BufReader::new(&stream);
                    let mut request = String::new();
                    loop {
                        let mut line = String::new();
                        match buffer.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) if line == "\r\n" => break,
                            Ok(_) => request.push_str(&line),
                        }
                    }
                    if !request.is_empty() {
                        record.lock().unwrap().push(request.clone());
                        let _ = stream.write_all(&respond(&request));
                    }
                }
            });
            Self {
                url,
                requests,
                stop,
                worker: Some(worker),
            }
        }

        pub fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.worker.take().unwrap().join().unwrap();
        }
    }

    pub fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    pub fn range(request: &str) -> (usize, usize) {
        let (start, end) = request
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("range: bytes=")
                    .and_then(|value| value.split_once('-'))
                    .map(|(start, end)| (start.parse().unwrap(), end.parse().unwrap()))
            })
            .expect("Range header");
        (start, end)
    }

    pub fn ranged_response(data: &[u8], request: &str) -> Vec<u8> {
        let (start, end) = range(request);
        let end = end.min(data.len() - 1);
        response(
            "206 Partial Content",
            &format!("Content-Range: bytes {start}-{end}/{}\r\n", data.len()),
            &data[start..=end],
        )
    }

    #[test]
    fn verifies_ranges_on_probe_and_every_fetch() {
        let data = [vec![11; PAGE_SIZE], vec![22; PAGE_SIZE], vec![33; 15]].concat();
        let server = Server::start(move |request| ranged_response(&data, request));
        let mut source = RangeMediaSource::open(server.url.clone(), Vec::new()).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64 - 2)).unwrap();
        let mut bytes = [0; 4];
        source.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [11, 11, 22, 22]);
        assert_eq!(
            source.seek(SeekFrom::End(-2)).unwrap(),
            (PAGE_SIZE * 2 + 13) as u64
        );
        source.read_exact(&mut bytes[..2]).unwrap();
        assert_eq!(&bytes[..2], &[33, 33]);
        assert_eq!(source.read(&mut bytes).unwrap(), 0);
        let starts: Vec<_> = server
            .requests()
            .iter()
            .map(|request| range(request).0)
            .collect();
        assert_eq!(starts, [0, PAGE_SIZE, 2 * PAGE_SIZE]);

        for (start, end, len, status) in [
            (1, PAGE_SIZE - 1, PAGE_SIZE * 2, "206 Partial Content"),
            (0, PAGE_SIZE - 2, PAGE_SIZE * 2, "206 Partial Content"),
            (0, PAGE_SIZE - 1, PAGE_SIZE * 2, "201 Created"),
        ] {
            let invalid = Server::start(move |_| {
                response(
                    status,
                    &format!("Content-Range: bytes {start}-{end}/{len}\r\n"),
                    &vec![0; PAGE_SIZE],
                )
            });
            assert!(
                matches!(RangeMediaSource::open(invalid.url.clone(), vec![]), Err(error) if error.kind() == io::ErrorKind::InvalidData)
            );
        }

        let later = Server::start(move |request| {
            let (start, _) = range(request);
            let status = if start == 0 {
                "206 Partial Content"
            } else {
                "200 OK"
            };
            response(
                status,
                &format!(
                    "Content-Range: bytes 0-{}/{}\r\n",
                    PAGE_SIZE - 1,
                    2 * PAGE_SIZE
                ),
                &vec![0; PAGE_SIZE],
            )
        });
        let mut source = RangeMediaSource::open(later.url.clone(), vec![]).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap();
        assert_eq!(
            source.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let bad_total = Server::start(move |request| {
            let (start, end) = range(request);
            let len = if start == 0 {
                2 * PAGE_SIZE
            } else {
                3 * PAGE_SIZE
            };
            response(
                "206 Partial Content",
                &format!("Content-Range: bytes {start}-{end}/{len}\r\n"),
                &vec![0; PAGE_SIZE],
            )
        });
        let mut source = RangeMediaSource::open(bad_total.url.clone(), vec![]).unwrap();
        source.seek(SeekFrom::Start(PAGE_SIZE as u64)).unwrap();
        assert_eq!(
            source.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn the_next_page_is_read_ahead_and_a_lost_connection_is_tried_again() {
        let data = vec![9; PAGE_SIZE * 3];
        let failures = Arc::new(AtomicBool::new(true));
        let broken = failures.clone();
        let server = Server::start(move |request| {
            // The first request for the third page breaks off.
            if range(request).0 == 2 * PAGE_SIZE && broken.swap(false, Ordering::AcqRel) {
                return Vec::new();
            }
            ranged_response(&data, request)
        });
        let mut source = RangeMediaSource::open(server.url.clone(), Vec::new()).unwrap();
        let mut page = vec![0; PAGE_SIZE];
        source.read_exact(&mut page).unwrap();
        // Nobody has read the second page yet, but it is on its way.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while server.requests().len() < 2 {
            assert!(std::time::Instant::now() < deadline, "no read-ahead");
            thread::sleep(Duration::from_millis(2));
        }
        source.read_exact(&mut page).unwrap();
        source.read_exact(&mut page).unwrap();
        assert_eq!(page[PAGE_SIZE - 1], 9);
        assert!(!failures.load(Ordering::Acquire));
        assert_eq!(server.requests().len(), 4);
    }

    /// A server that sends the first kilobytes, waits for `go`, then sends the rest.
    fn slow_server(data: Vec<u8>, first: usize) -> (String, std::sync::mpsc::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/audio", listener.local_addr().unwrap());
        let (go, wait) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            let _ = stream.read(&mut request);
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {0}\r\nContent-Range: bytes 0-{1}/{0}\r\n\r\n",
                data.len(),
                data.len() - 1
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&data[..first]).unwrap();
            let _ = wait.recv();
            let _ = stream.write_all(&data[first..]);
        });
        (url, go)
    }

    #[test]
    fn the_beginning_is_readable_while_the_page_is_still_coming() {
        let data: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();
        let (url, go) = slow_server(data.clone(), 20_000);
        let mut source = RangeMediaSource::open(url, Vec::new()).unwrap();
        // Would hang here if the whole page were waited for.
        let mut start = vec![0; 20_000];
        source.read_exact(&mut start).unwrap();
        assert_eq!(start, data[..20_000]);
        go.send(()).unwrap();
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, data[20_000..]);
    }

    #[test]
    fn a_page_that_breaks_off_goes_on_from_the_same_byte() {
        let data: Vec<u8> = (0..90_000u32).map(|n| (n % 241) as u8).collect();
        let (whole, broken) = (data.clone(), AtomicBool::new(true));
        let server = Server::start(move |request| {
            let mut answer = ranged_response(&whole, request);
            if broken.swap(false, Ordering::AcqRel) {
                answer.truncate(answer.len() - 50_000);
            }
            answer
        });
        let mut source = RangeMediaSource::open(server.url.clone(), Vec::new()).unwrap();
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, data);
        let starts: Vec<_> = server.requests().iter().map(|r| range(r).0).collect();
        assert_eq!(starts, [0, 40_000]);
    }

    #[test]
    fn a_warm_source_is_used_once() {
        let data = vec![4; 5_000];
        let server = Server::start(move |request| ranged_response(&data, request));
        warm(&server.url, &[]);
        warm(&server.url, &[]);
        assert_eq!(server.requests().len(), 1);
        for requests in [1, 2] {
            let mut source = RangeMediaSource::open(server.url.clone(), Vec::new()).unwrap();
            let mut bytes = Vec::new();
            source.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes.len(), 5_000);
            assert_eq!(server.requests().len(), requests);
        }
    }

    #[test]
    fn ignored_range_streams_the_original_body_once() {
        let data = [vec![5; PAGE_SIZE], vec![6; PAGE_SIZE], vec![7; 21]].concat();
        let expected = data.clone();
        let server = Server::start(move |_| response("200 OK", "", &data));
        let mut source = RangeMediaSource::open(server.url.clone(), Vec::new()).unwrap();
        assert!(!source.is_seekable());
        assert_eq!(
            source.seek(SeekFrom::Start(0)).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let mut received = Vec::new();
        source.read_to_end(&mut received).unwrap();
        assert_eq!(received, expected);
        assert_eq!(server.requests().len(), 1);
    }

    #[test]
    fn a_hit_promotes_the_page_before_lru_eviction() {
        let server = Server::start(move |request| {
            let (start, end) = range(request);
            let total = (MAX_CACHED_PAGES + 2) * PAGE_SIZE;
            response(
                "206 Partial Content",
                &format!("Content-Range: bytes {start}-{end}/{total}\r\n"),
                &vec![(start / PAGE_SIZE) as u8; PAGE_SIZE],
            )
        });
        let mut source = RangeMediaSource::open(server.url.clone(), vec![]).unwrap();
        fn read_page(source: &mut RangeMediaSource, page: usize) {
            source
                .seek(SeekFrom::Start((page * PAGE_SIZE) as u64))
                .unwrap();
            let mut byte = [0];
            source.read_exact(&mut byte).unwrap();
            assert_eq!(byte[0], page as u8);
        }
        for page in 1..MAX_CACHED_PAGES {
            read_page(&mut source, page);
        }
        read_page(&mut source, 0);
        read_page(&mut source, MAX_CACHED_PAGES);
        assert_eq!(source.cache.len(), MAX_CACHED_PAGES);
        read_page(&mut source, 0);
        read_page(&mut source, 1);
        let starts: Vec<_> = server
            .requests()
            .iter()
            .map(|request| range(request).0)
            .collect();
        assert_eq!(starts.iter().filter(|&&start| start == 0).count(), 1);
        assert_eq!(
            starts.iter().filter(|&&start| start == PAGE_SIZE).count(),
            2
        );
    }

    #[test]
    fn random_access_m4a_reports_missing_range() {
        use crate::core::audio::decode::TrackDecoder;
        use crate::core::types::{Playable, TrackSource};
        let mdat_before_moov = [
            b"\x00\x00\x00\x18ftypM4A \x00\x00\x00\x00isomM4A ".as_slice(),
            b"\x00\x00\x00\x08mdat",
        ]
        .concat();
        let server = Server::start(move |_| response("200 OK", "", &mdat_before_moov));
        let playable = Playable {
            track_id: 1,
            title: "Test".into(),
            artist: String::new(),
            duration_ms: None,
            source: TrackSource::HttpVod {
                url: server.url.clone(),
                ext: "m4a".into(),
                headers: Vec::new(),
                cover_url: None,
            },
        };
        let error = TrackDecoder::open(&playable, 48_000, 1, None)
            .err()
            .unwrap();
        assert!(
            error.contains("M4A") && error.contains("HTTP Range"),
            "{error}"
        );
        assert_eq!(server.requests().len(), 1);
    }
}
