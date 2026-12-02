//! Tern's download manager.
//!
//! Servo 0.8 has no download support. Tern's patched Servo tells the embedder *that* a
//! navigation is a download (see `third_party/PATCHES.md`); this crate then does the transfer
//! on a worker thread:
//!
//! * `http(s)` with the page's cookies (sent only to the original origin, never across a
//!   cross-origin redirect), its `Referer` and Servo's `User-Agent`; redirects are followed by
//!   hand for that reason.
//! * A navigation that turned into a download arrives as a [`BodyStream`]: the engine's own
//!   fetch, with its original method, body and cookies, so POST results and one-time URLs
//!   work and nothing is fetched twice. A retry re-fetches with GET (and refuses for non-GET
//!   requests, which cannot be replayed).
//! * `data:` URLs are decoded locally.
//! * Data goes to `<name>.part` and is renamed when complete, so a half-written file is never
//!   mistaken for a finished one. Names are sanitised and de-duplicated (`name (1).ext`).
//! * Cancel deletes the partial file. A failed download keeps it, and **retry resumes** with an
//!   HTTP `Range` request when the server supports it (otherwise it restarts).
//!
//! The manager is polled from the UI thread; workers wake it through a caller-supplied
//! callback, so it costs nothing while idle.

pub mod naming;

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use url::Url;

pub use naming::{choose_filename, parse_content_disposition, sanitize_filename};

/// What the page (or the user) asked to download.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub url: String,
    /// `<a download="...">` value or another hint; the server's `Content-Disposition` wins.
    pub suggested_name: Option<String>,
    pub referrer: Option<String>,
    /// A ready `Cookie:` header value for `url`'s origin.
    pub cookies: Option<String>,
    pub user_agent: Option<String>,
    /// MIME type Servo saw, used for the extension if the transfer does not provide one.
    pub mime_hint: Option<String>,
    /// The content itself, when the engine already has it (`blob:` URLs); no fetch is made.
    pub body: Option<std::sync::Arc<Vec<u8>>>,
    /// The engine's in-flight response body (navigation downloads); used once.
    pub stream: Option<BodyStream>,
    /// `Content-Disposition` of the streamed response.
    pub content_disposition: Option<String>,
    /// Method of the original request when it was not GET (a retry cannot replay it).
    pub method: Option<String>,
}

/// One item of a [`BodyStream`]: data, `Ok(empty)` once at the end, or an error. A
/// disconnect without the end item means the transfer was cut off.
pub type Chunk = Result<Vec<u8>, String>;

/// A response body that is already being received by someone else (the engine). Dropping
/// the receiver tells the sender to stop (cancel).
#[derive(Clone)]
pub struct BodyStream {
    receiver: Arc<Mutex<Option<crossbeam_channel::Receiver<Chunk>>>>,
    /// Size of the body, if known.
    pub total: Option<u64>,
}

impl BodyStream {
    pub fn new(receiver: crossbeam_channel::Receiver<Chunk>, total: Option<u64>) -> Self {
        Self { receiver: Arc::new(Mutex::new(Some(receiver))), total }
    }

    fn take(&self) -> Option<crossbeam_channel::Receiver<Chunk>> {
        self.receiver.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

impl std::fmt::Debug for BodyStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BodyStream").field("total", &self.total).finish_non_exhaustive()
    }
}

impl PartialEq for BodyStream {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.receiver, &other.receiver)
    }
}

impl Eq for BodyStream {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    InProgress,
    Completed,
    Failed,
    Cancelled,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::InProgress => "in_progress",
            State::Completed => "completed",
            State::Failed => "failed",
            State::Cancelled => "cancelled",
        }
    }
    pub fn parse(s: &str) -> State {
        match s {
            "in_progress" => State::InProgress,
            "completed" => State::Completed,
            "cancelled" => State::Cancelled,
            _ => State::Failed,
        }
    }
    pub fn is_finished(self) -> bool {
        self != State::InProgress
    }
}

#[derive(Clone, Debug)]
pub struct Download {
    /// Chosen by the caller (Tern uses the `downloads` table row id).
    pub id: i64,
    pub request: Request,
    pub filename: String,
    /// Final path; set once the response headers arrive.
    pub path: Option<PathBuf>,
    pub mime: Option<String>,
    pub received: u64,
    pub total: Option<u64>,
    pub state: State,
    pub error: Option<String>,
    /// Smoothed transfer rate in bytes per second.
    pub rate: f64,
    pub started: i64,
    pub finished: Option<i64>,
    cancel: Arc<AtomicU8>,
    sample: Option<(Instant, u64)>,
}

impl Download {
    fn new(id: i64, request: Request) -> Self {
        let filename = request
            .suggested_name
            .as_deref()
            .map(sanitize_filename)
            .or_else(|| Url::parse(&request.url).ok().as_ref().and_then(naming::filename_from_url))
            .map(|n| sanitize_filename(&n))
            .unwrap_or_else(|| "download".into());
        Self {
            id,
            request,
            filename,
            path: None,
            mime: None,
            received: 0,
            total: None,
            state: State::InProgress,
            error: None,
            rate: 0.0,
            started: unix_now(),
            finished: None,
            cancel: Arc::new(AtomicU8::new(STOP_NONE)),
            sample: None,
        }
    }

    /// A finished entry loaded from history (shown in the list, can be retried).
    #[allow(clippy::too_many_arguments)]
    pub fn from_history(
        id: i64,
        url: String,
        filename: String,
        path: Option<PathBuf>,
        mime: Option<String>,
        received: u64,
        total: Option<u64>,
        state: State,
        error: Option<String>,
        started: i64,
        finished: Option<i64>,
    ) -> Self {
        let mut d = Self::new(id, Request { url, ..Default::default() });
        d.filename = filename;
        d.path = path;
        d.mime = mime;
        d.received = received;
        d.total = total;
        // Anything still "in progress" from a previous run was interrupted.
        d.state = if state == State::InProgress { State::Failed } else { state };
        d.error = if state == State::InProgress { Some("Interrupted".into()) } else { error };
        d.started = started;
        d.finished = finished;
        d
    }

    /// Fraction done, if the size is known.
    pub fn fraction(&self) -> Option<f32> {
        self.total.filter(|&t| t > 0).map(|t| (self.received as f64 / t as f64).min(1.0) as f32)
    }

    /// Whether the partial file is still on disk, so a retry can resume.
    pub fn can_resume(&self) -> bool {
        self.state == State::Failed && self.path.as_deref().is_some_and(|p| naming::part_path(p).exists())
    }
}

enum Msg {
    Headers { filename: String, path: PathBuf, mime: Option<String>, total: Option<u64>, offset: u64 },
    Progress(u64),
    Done(Result<PathBuf, Failure>),
}

#[derive(Debug)]
enum Failure {
    Cancelled,
    Error(String),
}

impl<E: std::fmt::Display> From<E> for Failure {
    fn from(e: E) -> Self {
        Failure::Error(e.to_string())
    }
}

pub type Waker = Arc<dyn Fn() + Send + Sync>;

pub struct Manager {
    dir: PathBuf,
    items: Vec<Download>,
    tx: Sender<(i64, Msg)>,
    rx: Receiver<(i64, Msg)>,
    waker: Waker,
    agent: ureq::Agent,
    /// Final paths claimed by running downloads but not yet on disk.
    reserved: Arc<Mutex<HashSet<PathBuf>>>,
}

/// What changed in [`Manager::poll`], for persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Name, path or size became known.
    Named(i64),
    /// Reached a final state.
    Finished(i64),
}

impl Manager {
    pub fn new(dir: impl Into<PathBuf>, waker: Waker) -> Self {
        let (tx, rx) = channel();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            // An idle timeout, not a total one: big files may take hours.
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build()
            .into();
        Self { dir: dir.into(), items: Vec::new(), tx, rx, waker, agent, reserved: Arc::default() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn set_dir(&mut self, dir: impl Into<PathBuf>) {
        self.dir = dir.into();
    }

    /// Newest first.
    pub fn items(&self) -> impl DoubleEndedIterator<Item = &Download> {
        self.items.iter().rev()
    }

    pub fn get(&self, id: i64) -> Option<&Download> {
        self.items.iter().find(|d| d.id == id)
    }

    pub fn active_count(&self) -> usize {
        self.items.iter().filter(|d| d.state == State::InProgress).count()
    }

    /// Add finished entries from history (oldest first).
    pub fn restore(&mut self, history: impl IntoIterator<Item = Download>) {
        for d in history {
            if self.get(d.id).is_none() {
                self.items.push(d);
            }
        }
    }

    pub fn start(&mut self, id: i64, request: Request) {
        let d = Download::new(id, request);
        self.spawn(&d, None);
        self.items.retain(|x| x.id != id);
        self.items.push(d);
    }

    pub fn cancel(&mut self, id: i64) {
        if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
            if d.state == State::InProgress {
                d.cancel.store(STOP_CANCEL, Ordering::SeqCst);
            } else if d.state == State::Failed {
                // Give up on resuming: discard the partial data.
                if let Some(p) = &d.path {
                    let _ = fs::remove_file(naming::part_path(p));
                }
                d.state = State::Cancelled;
            }
        }
    }

    /// Change the stored request (e.g. refreshed cookies) before a retry.
    pub fn update_request(&mut self, id: i64, f: impl FnOnce(&mut Request)) {
        if let Some(d) = self.items.iter_mut().find(|d| d.id == id) {
            f(&mut d.request);
        }
    }

    /// Restart a failed or cancelled download, resuming from the partial file when possible.
    pub fn retry(&mut self, id: i64) {
        let Some(i) = self.items.iter().position(|d| d.id == id && d.state.is_finished()) else { return };
        if self.items[i].state == State::Completed {
            return;
        }
        let resume = self.items[i].can_resume().then(|| self.items[i].path.clone()).flatten();
        let d = &mut self.items[i];
        d.cancel = Arc::new(AtomicU8::new(STOP_NONE));
        d.state = State::InProgress;
        d.error = None;
        d.finished = None;
        d.rate = 0.0;
        d.sample = None;
        if resume.is_none() {
            d.received = 0;
        }
        let d = self.items[i].clone();
        self.spawn(&d, resume);
    }

    /// Forget an entry (the file on disk is kept). Running downloads are cancelled first.
    pub fn remove(&mut self, id: i64) {
        self.cancel(id);
        self.items.retain(|d| d.id != id || d.state == State::InProgress);
    }

    /// Forget all finished entries; returns their ids.
    pub fn clear_finished(&mut self) -> Vec<i64> {
        let ids = self.items.iter().filter(|d| d.state.is_finished()).map(|d| d.id).collect();
        self.items.retain(|d| !d.state.is_finished());
        ids
    }

    fn spawn(&self, d: &Download, resume: Option<PathBuf>) {
        let job = Job {
            id: d.id,
            request: d.request.clone(),
            dir: self.dir.clone(),
            resume,
            cancel: d.cancel.clone(),
            reserved: self.reserved.clone(),
            agent: self.agent.clone(),
            tx: self.tx.clone(),
            waker: self.waker.clone(),
        };
        std::thread::Builder::new()
            .name(format!("tern-download-{}", d.id))
            .spawn(move || job.run())
            .expect("spawn download thread");
    }

    /// Apply worker updates. Cheap when nothing happened.
    pub fn poll(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        while let Ok((id, msg)) = self.rx.try_recv() {
            let Some(d) = self.items.iter_mut().find(|d| d.id == id) else { continue };
            match msg {
                Msg::Headers { filename, path, mime, total, offset } => {
                    d.filename = filename;
                    d.path = Some(path);
                    d.mime = mime.or(d.mime.take());
                    d.total = total;
                    d.received = offset;
                    d.sample = Some((Instant::now(), offset));
                    changes.push(Change::Named(id));
                },
                Msg::Progress(received) => {
                    let now = Instant::now();
                    if let Some((t, r)) = d.sample {
                        let dt = now.duration_since(t).as_secs_f64();
                        if dt >= 0.25 {
                            let inst = received.saturating_sub(r) as f64 / dt;
                            d.rate = if d.rate == 0.0 { inst } else { d.rate * 0.7 + inst * 0.3 };
                            d.sample = Some((now, received));
                        }
                    } else {
                        d.sample = Some((now, received));
                    }
                    d.received = received;
                },
                Msg::Done(result) => {
                    d.finished = Some(unix_now());
                    d.rate = 0.0;
                    match result {
                        Ok(path) => {
                            d.state = State::Completed;
                            d.filename = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            d.path = Some(path);
                            if d.total.is_none() {
                                d.total = Some(d.received);
                            }
                        },
                        Err(Failure::Cancelled) => {
                            d.state = State::Cancelled;
                            d.error = None;
                        },
                        Err(Failure::Error(e)) => {
                            d.state = State::Failed;
                            d.error = Some(e);
                        },
                    }
                    changes.push(Change::Finished(id));
                },
            }
        }
        changes
    }

    /// Block until no download is running or `timeout` passes (tests and shutdown).
    pub fn wait_idle(&mut self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            self.poll();
            if self.active_count() == 0 {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Cancel everything that is running (browser shutdown). Partial files are kept so the
    /// next session can offer a resume.
    pub fn shutdown(&mut self) {
        for d in &self.items {
            if d.state == State::InProgress {
                d.cancel.store(STOP_SHUTDOWN, Ordering::SeqCst);
            }
        }
    }
}

struct Job {
    id: i64,
    request: Request,
    dir: PathBuf,
    resume: Option<PathBuf>,
    cancel: Arc<AtomicU8>,
    reserved: Arc<Mutex<HashSet<PathBuf>>>,
    agent: ureq::Agent,
    tx: Sender<(i64, Msg)>,
    waker: Waker,
}

const STOP_NONE: u8 = 0;
const STOP_CANCEL: u8 = 1;
const STOP_SHUTDOWN: u8 = 2;
const MAX_REDIRECTS: usize = 10;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

impl Job {
    fn send(&self, msg: Msg) {
        let _ = self.tx.send((self.id, msg));
        (self.waker)();
    }

    fn run(self) {
        let mut claimed = None;
        let result = self.transfer(&mut claimed);
        if let Some(p) = &claimed {
            self.reserved.lock().unwrap().remove(p);
        }
        let result = match result {
            Err(Failure::Cancelled) if self.cancel.load(Ordering::SeqCst) == STOP_SHUTDOWN => {
                // Keep the partial file: the next session lists this as interrupted and can resume.
                Err(Failure::Error("Interrupted".into()))
            },
            Err(Failure::Cancelled) => {
                if let Some(p) = &claimed {
                    let _ = fs::remove_file(naming::part_path(p));
                }
                Err(Failure::Cancelled)
            },
            other => other,
        };
        self.send(Msg::Done(result));
    }

    /// Claim a free final path for `name` in the downloads folder.
    fn claim(&self, name: &str, claimed: &mut Option<PathBuf>) -> Result<PathBuf, Failure> {
        fs::create_dir_all(&self.dir)?;
        let mut reserved = self.reserved.lock().unwrap();
        let path = naming::unique_path(&self.dir, name, |p| reserved.contains(p));
        reserved.insert(path.clone());
        *claimed = Some(path.clone());
        Ok(path)
    }

    fn transfer(&self, claimed: &mut Option<PathBuf>) -> Result<PathBuf, Failure> {
        let url = Url::parse(&self.request.url)?;
        if let Some(receiver) = self.request.stream.as_ref().and_then(BodyStream::take) {
            return self.transfer_stream(&url, receiver, claimed);
        }
        if let Some(method) = self.request.method.as_deref().filter(|m| !m.eq_ignore_ascii_case("GET")) {
            return Err(Failure::Error(format!(
                "cannot repeat a {method} request; submit the form on the page again"
            )));
        }
        match url.scheme() {
            "data" => self.transfer_data(&url, claimed),
            "http" | "https" => self.transfer_http(url, claimed),
            // blob: data is read by the page's process at click time and handed over.
            "blob" => self.transfer_body(claimed),
            other => Err(Failure::Error(format!("cannot download {other}: URLs"))),
        }
    }

    /// Save a body the engine is already receiving.
    fn transfer_stream(
        &self,
        url: &Url,
        receiver: crossbeam_channel::Receiver<Chunk>,
        claimed: &mut Option<PathBuf>,
    ) -> Result<PathBuf, Failure> {
        let mime = self.request.mime_hint.clone();
        let total = self.request.stream.as_ref().and_then(|s| s.total);
        let name = choose_filename(
            self.request.content_disposition.as_deref(),
            self.request.suggested_name.as_deref(),
            Some(url),
            mime.as_deref(),
        );
        let path = self.claim(&name, claimed)?;
        self.send(Msg::Headers { filename: file_name(&path), path: path.clone(), mime, total, offset: 0 });
        let part = naming::part_path(&path);
        let mut file = File::create(&part)?;
        let mut received = 0u64;
        let mut last = Instant::now();
        loop {
            if self.cancel.load(Ordering::SeqCst) != STOP_NONE {
                // Dropping the receiver stops the engine's fetch.
                return Err(Failure::Cancelled);
            }
            match receiver.recv_timeout(Duration::from_millis(200)) {
                Ok(Ok(data)) if data.is_empty() => break,
                Ok(Ok(data)) => {
                    file.write_all(&data)?;
                    received += data.len() as u64;
                    if last.elapsed() >= PROGRESS_INTERVAL {
                        last = Instant::now();
                        self.send(Msg::Progress(received));
                    }
                },
                Ok(Err(e)) => return Err(Failure::Error(e)),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {},
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    return Err(Failure::Error("connection closed before the download finished".into()));
                },
            }
        }
        file.sync_all()?;
        drop(file);
        self.send(Msg::Progress(received));
        if let Some(t) = total.filter(|&t| t != received) {
            return Err(Failure::Error(format!("incomplete: {received} of {t} bytes")));
        }
        finish(&part, &path)
    }

    fn transfer_body(&self, claimed: &mut Option<PathBuf>) -> Result<PathBuf, Failure> {
        let bytes = self
            .request
            .body
            .clone()
            .ok_or("the blob: URL was revoked or belongs to another origin")?;
        let mime = self.request.mime_hint.clone();
        let name = choose_filename(None, self.request.suggested_name.as_deref(), None, mime.as_deref());
        let path = self.claim(&name, claimed)?;
        self.send(Msg::Headers {
            filename: file_name(&path),
            path: path.clone(),
            mime,
            total: Some(bytes.len() as u64),
            offset: 0,
        });
        let part = naming::part_path(&path);
        fs::write(&part, bytes.as_slice())?;
        self.send(Msg::Progress(bytes.len() as u64));
        finish(&part, &path)
    }

    fn transfer_data(&self, url: &Url, claimed: &mut Option<PathBuf>) -> Result<PathBuf, Failure> {
        let (mime, bytes) = decode_data_url(url.as_str()).ok_or("malformed data: URL")?;
        let name = choose_filename(None, self.request.suggested_name.as_deref(), None, Some(&mime));
        let path = self.claim(&name, claimed)?;
        self.send(Msg::Headers {
            filename: file_name(&path),
            path: path.clone(),
            mime: Some(mime),
            total: Some(bytes.len() as u64),
            offset: 0,
        });
        let part = naming::part_path(&path);
        fs::write(&part, &bytes)?;
        self.send(Msg::Progress(bytes.len() as u64));
        finish(&part, &path)
    }

    fn transfer_http(&self, start: Url, claimed: &mut Option<PathBuf>) -> Result<PathBuf, Failure> {
        let origin = start.origin();
        let mut offset = self
            .resume
            .as_deref()
            .and_then(|p| fs::metadata(naming::part_path(p)).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        let mut url = start;
        let mut hops = 0;
        let mut response = loop {
            if self.cancel.load(Ordering::SeqCst) != STOP_NONE {
                return Err(Failure::Cancelled);
            }
            let mut req = self.agent.get(url.as_str());
            if let Some(ua) = &self.request.user_agent {
                req = req.header("User-Agent", ua);
            }
            if let Some(r) = &self.request.referrer {
                req = req.header("Referer", r);
            }
            if let Some(c) = self.request.cookies.as_ref().filter(|_| url.origin() == origin) {
                req = req.header("Cookie", c);
            }
            if offset > 0 {
                req = req.header("Range", &format!("bytes={offset}-"));
            }
            let resp = req.call()?;
            let status = resp.status().as_u16();
            if (300..400).contains(&status) && status != 304 {
                let location = header(&resp, "location").ok_or("redirect without Location")?;
                hops += 1;
                if hops > MAX_REDIRECTS {
                    return Err(Failure::Error("too many redirects".into()));
                }
                url = url.join(&location)?;
                if !matches!(url.scheme(), "http" | "https") {
                    return Err(Failure::Error("redirected to a non-HTTP URL".into()));
                }
                continue;
            }
            if status == 416 && offset > 0 {
                // The server will not resume from here; start over.
                offset = 0;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(Failure::Error(format!("HTTP {status}")));
            }
            break resp;
        };

        let status = response.status().as_u16();
        let length = header(&response, "content-length").and_then(|v| v.trim().parse::<u64>().ok());
        // Validate the entire range before opening (or truncating) the partial file.
        // Checking only its start allows contradictory metadata to finalise corrupt data.
        let range = if status == 206 {
            let range = header(&response, "content-range")
                .and_then(|v| content_range(&v))
                .filter(|r| offset > 0 && r.start == offset)
                .filter(|r| length.is_none_or(|n| n == r.end - r.start + 1))
                .ok_or("invalid partial response")?;
            Some(range)
        } else {
            None
        };
        let resumed = range.is_some();
        if !resumed {
            offset = 0;
        }
        let mime = header(&response, "content-type");
        let total = if let Some(range) = &range {
            Some(range.total.unwrap_or(range.end + 1))
        } else {
            length
        };

        let path = match &self.resume {
            Some(p) => {
                self.reserved.lock().unwrap().insert(p.clone());
                *claimed = Some(p.clone());
                p.clone()
            },
            None => {
                let name = choose_filename(
                    header(&response, "content-disposition").as_deref(),
                    self.request.suggested_name.as_deref(),
                    Some(&url),
                    mime.as_deref().or(self.request.mime_hint.as_deref()),
                );
                self.claim(&name, claimed)?
            },
        };
        self.send(Msg::Headers { filename: file_name(&path), path: path.clone(), mime, total, offset });

        let part = naming::part_path(&path);
        let mut file = if resumed {
            OpenOptions::new().append(true).open(&part)?
        } else {
            File::create(&part)?
        };
        let mut reader = response.body_mut().as_reader();
        let mut buf = vec![0u8; 64 * 1024];
        let mut received = offset;
        let mut last = Instant::now();
        loop {
            if self.cancel.load(Ordering::SeqCst) != STOP_NONE {
                drop(file);
                return Err(Failure::Cancelled);
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            received += n as u64;
            if last.elapsed() >= PROGRESS_INTERVAL {
                last = Instant::now();
                self.send(Msg::Progress(received));
            }
        }
        file.sync_all()?;
        drop(file);
        self.send(Msg::Progress(received));
        if let Some(t) = total {
            if received != t {
                return Err(Failure::Error(format!("incomplete: {received} of {t} bytes")));
            }
        }
        if range.is_some_and(|r| received != r.end + 1) {
            return Err(Failure::Error("partial response length does not match Content-Range".into()));
        }
        finish(&part, &path)
    }
}

/// Move the finished `.part` into place. If something else took the name meanwhile, use the
/// next free one instead of overwriting it.
fn finish(part: &Path, path: &Path) -> Result<PathBuf, Failure> {
    let target = if path.exists() {
        let dir = path.parent().unwrap_or(Path::new("."));
        naming::unique_path(dir, &file_name(path), |p| p == path)
    } else {
        path.to_owned()
    };
    fs::rename(part, &target)?;
    Ok(target)
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn header(resp: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

struct ContentRange {
    start: u64,
    end: u64,
    total: Option<u64>,
}

/// Parse a satisfied byte range, rejecting inconsistent or overflowing positions.
fn content_range(value: &str) -> Option<ContentRange> {
    let (positions, total) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = positions.split_once('-')?;
    let decimal = |s: &str| -> Option<u64> {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok()).flatten()
    };
    let start = decimal(start)?;
    let end = decimal(end)?;
    let total = if total == "*" { None } else { Some(decimal(total)?) };
    if start > end || end.checked_add(1).is_none() || total.is_some_and(|t| end >= t) {
        return None;
    }
    Some(ContentRange { start, end, total })
}

/// Decode `data:[<mime>][;base64],<payload>`. Returns the MIME type (default `text/plain`)
/// and the bytes.
pub fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let base64 = meta.to_ascii_lowercase().ends_with(";base64");
    let mime = meta.trim_end_matches(";base64").trim_end_matches(";BASE64");
    let mime = mime.split(';').next().unwrap_or("").trim();
    let mime = if mime.is_empty() { "text/plain".to_owned() } else { mime.to_owned() };
    let raw: Vec<u8> = percent_encoding::percent_decode_str(payload).collect();
    let bytes = if base64 {
        let cleaned: Vec<u8> = raw.into_iter().filter(|b| !b.is_ascii_whitespace()).collect();
        base64::engine::general_purpose::STANDARD
            .decode(&cleaned)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&cleaned))
            .ok()?
    } else {
        raw
    };
    Some((mime, bytes))
}

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Human-readable size: "1.4 MB".
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

#[cfg(test)]
mod tests;
