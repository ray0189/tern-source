use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize};

use super::*;

/// A tiny HTTP/1.1 test server. Each request is answered by `handler(path, headers)`, which
/// returns raw bytes to write (status line, headers and body), or `None` to drop the
/// connection after writing nothing.
struct Server {
    port: u16,
    log: Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>,
}

type Handler = dyn Fn(&str, &[(String, String)], &mut TcpStream) + Send + Sync;

impl Server {
    fn start(handler: impl Fn(&str, &[(String, String)], &mut TcpStream) + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Arc<Mutex<Vec<(String, Vec<(String, String)>)>>> = Arc::default();
        let handler: Arc<Handler> = Arc::new(handler);
        let log2 = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let handler = handler.clone();
                let log = log2.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        return;
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let mut headers = Vec::new();
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':') {
                            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
                        }
                    }
                    log.lock().unwrap().push((path.clone(), headers.clone()));
                    handler(&path, &headers, &mut stream);
                    let _ = stream.flush();
                });
            }
        });
        Server { port, log }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn requests(&self) -> Vec<(String, Vec<(String, String)>)> {
        self.log.lock().unwrap().clone()
    }
}

fn get<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.write_all(body);
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

fn manager(dir: &Path) -> (Manager, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    (Manager::new(dir, Arc::new(move || { w.fetch_add(1, Ordering::SeqCst); })), wakes)
}

fn req(url: String) -> Request {
    Request { url, ..Default::default() }
}

#[test]
fn http_download_uses_content_disposition_and_reports_progress() {
    let body = payload(300_000);
    let b2 = body.clone();
    let server = Server::start(move |_, _, s| {
        respond(
            s,
            "200 OK",
            &[
                ("Content-Type", "application/octet-stream".into()),
                ("Content-Length", b2.len().to_string()),
                ("Content-Disposition", "attachment; filename=\"report.bin\"".into()),
            ],
            &b2,
        )
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, wakes) = manager(dir.path());
    m.start(7, Request { suggested_name: Some("ignored.txt".into()), ..req(server.url("/dl?id=1")) });
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(7).unwrap();
    assert_eq!(d.state, State::Completed, "{:?}", d.error);
    assert_eq!(d.filename, "report.bin");
    assert_eq!(d.total, Some(body.len() as u64));
    assert_eq!(d.received, body.len() as u64);
    assert_eq!(fs::read(dir.path().join("report.bin")).unwrap(), body);
    assert!(!dir.path().join("report.bin.part").exists());
    assert!(wakes.load(Ordering::SeqCst) >= 2, "workers must wake the UI");
}

#[test]
fn same_name_twice_gets_a_numbered_copy() {
    let server = Server::start(|_, _, s| respond(s, "200 OK", &[("Content-Length", "2".into())], b"hi"));
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/notes.txt")));
    m.start(2, req(server.url("/notes.txt")));
    assert!(m.wait_idle(Duration::from_secs(10)));
    let mut names: Vec<_> = m.items().map(|d| d.filename.clone()).collect();
    names.sort();
    assert_eq!(names, ["notes (1).txt", "notes.txt"]);
}

#[test]
fn redirects_are_followed_and_cookies_stay_on_their_origin() {
    let other = Server::start(|_, _, s| respond(s, "200 OK", &[("Content-Length", "5".into())], b"other"));
    let other_url = other.url("/elsewhere/final.txt");
    let origin = Server::start(move |path, _, s| match path {
        "/start" => respond(s, "302 Found", &[("Location", "/mid".into()), ("Content-Length", "0".into())], b""),
        "/mid" => respond(s, "302 Found", &[("Location", other_url.clone()), ("Content-Length", "0".into())], b""),
        _ => respond(s, "404 Not Found", &[("Content-Length", "0".into())], b""),
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(
        1,
        Request {
            cookies: Some("session=secret".into()),
            referrer: Some("https://page.example/".into()),
            user_agent: Some("TernTest/1".into()),
            ..req(origin.url("/start"))
        },
    );
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(1).unwrap();
    assert_eq!(d.state, State::Completed, "{:?}", d.error);
    assert_eq!(d.filename, "final.txt");
    for (_, h) in origin.requests() {
        assert_eq!(get(&h, "cookie"), Some("session=secret"));
        assert_eq!(get(&h, "user-agent"), Some("TernTest/1"));
    }
    let (_, h) = &other.requests()[0];
    assert_eq!(get(h, "cookie"), None, "cookies must not follow a cross-origin redirect");
    assert_eq!(get(h, "referer"), Some("https://page.example/"));
}

#[test]
fn http_errors_and_truncated_bodies_fail() {
    let server = Server::start(|path, _, s| match path {
        "/missing" => respond(s, "404 Not Found", &[("Content-Length", "0".into())], b""),
        // Claims 1000 bytes, sends 10 and closes.
        _ => respond(s, "200 OK", &[("Content-Length", "1000".into())], b"0123456789"),
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/missing")));
    m.start(2, req(server.url("/short.bin")));
    assert!(m.wait_idle(Duration::from_secs(10)));
    assert_eq!(m.get(1).unwrap().state, State::Failed);
    assert_eq!(m.get(1).unwrap().error.as_deref(), Some("HTTP 404"));
    let short = m.get(2).unwrap();
    assert_eq!(short.state, State::Failed);
    assert!(!dir.path().join("short.bin").exists(), "an incomplete file must not be finalised");
}

#[test]
fn retry_resumes_with_a_range_request() {
    let body = payload(200_000);
    let b2 = body.clone();
    let first = Arc::new(AtomicBool::new(true));
    let server = Server::start(move |_, headers, s| {
        let range = get(headers, "range").and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse::<usize>().ok());
        match range {
            Some(start) => respond(
                s,
                "206 Partial Content",
                &[
                    ("Content-Length", (b2.len() - start).to_string()),
                    ("Content-Range", format!("bytes {start}-{}/{}", b2.len() - 1, b2.len())),
                ],
                &b2[start..],
            ),
            None if first.swap(false, Ordering::SeqCst) => {
                // First attempt: send half, then drop the connection.
                respond(s, "200 OK", &[("Content-Length", b2.len().to_string()), ("Accept-Ranges", "bytes".into())], &b2[..100_000]);
            },
            None => respond(s, "200 OK", &[("Content-Length", b2.len().to_string())], &b2),
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/big.dat")));
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(1).unwrap();
    assert_eq!(d.state, State::Failed);
    assert!(d.can_resume(), "partial data is kept after a failure");
    m.retry(1);
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(1).unwrap();
    assert_eq!(d.state, State::Completed, "{:?}", d.error);
    assert_eq!(fs::read(dir.path().join("big.dat")).unwrap(), body);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(get(&reqs[1].1, "range"), Some("bytes=100000-"));
}

#[test]
fn server_without_range_support_restarts_cleanly() {
    let body = payload(50_000);
    let b2 = body.clone();
    let first = Arc::new(AtomicBool::new(true));
    let server = Server::start(move |_, _, s| {
        let n = if first.swap(false, Ordering::SeqCst) { 20_000 } else { b2.len() };
        respond(s, "200 OK", &[("Content-Length", b2.len().to_string())], &b2[..n]);
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/x.bin")));
    assert!(m.wait_idle(Duration::from_secs(10)));
    m.retry(1);
    assert!(m.wait_idle(Duration::from_secs(10)));
    assert_eq!(m.get(1).unwrap().state, State::Completed);
    // A 200 to a Range request means "whole file": it must overwrite, not append.
    assert_eq!(fs::read(dir.path().join("x.bin")).unwrap(), body);
}

#[test]
fn malformed_resume_responses_preserve_the_partial_file() {
    for range in [
        "bytes 4-1/8", "bytes 4-7/4", "bytes 4-6/8", "bytes 4-7/unknown",
        "bytes 4-garbage/8", "bytes 4-18446744073709551615/*",
    ] {
        let server = Server::start(move |_, headers, s| {
            if get(headers, "range").is_some() {
                respond(s, "206 Partial Content", &[
                    ("Content-Length", "4".into()), ("Content-Range", range.into()),
                ], b"efgh");
            } else {
                respond(s, "200 OK", &[("Content-Length", "8".into())], b"abcd");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let (mut m, _) = manager(dir.path());
        m.start(1, req(server.url("/file.bin")));
        assert!(m.wait_idle(Duration::from_secs(10)));
        assert_eq!(m.get(1).unwrap().state, State::Failed);
        m.retry(1);
        assert!(m.wait_idle(Duration::from_secs(10)));
        assert_eq!(m.get(1).unwrap().state, State::Failed, "accepted {range}");
        assert_eq!(fs::read(dir.path().join("file.bin.part")).unwrap(), b"abcd", "{range}");
        assert!(!dir.path().join("file.bin").exists());
    }
}

#[test]
fn not_modified_is_not_a_completed_download() {
    let server = Server::start(|_, _, s| respond(s, "304 Not Modified", &[], b""));
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/file.bin")));
    assert!(m.wait_idle(Duration::from_secs(10)));
    assert_eq!(m.get(1).unwrap().state, State::Failed);
    assert!(!dir.path().join("file.bin").exists());
}

#[test]
fn resumed_ranges_without_content_length_check_the_body_extent() {
    for (range, body, expected) in [
        ("bytes 4-7/8", &b"efgh"[..], State::Completed),
        ("bytes 4-7/*", &b"efgh"[..], State::Completed),
        ("bytes 4-6/8", &b"efgh"[..], State::Failed),
        ("bytes 4-7/8", &b"efg"[..], State::Failed),
    ] {
        let server = Server::start(move |_, headers, s| {
            if get(headers, "range").is_some() {
                respond(s, "206 Partial Content", &[("Content-Range", range.into())], body);
            } else {
                respond(s, "200 OK", &[("Content-Length", "8".into())], b"abcd");
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let (mut m, _) = manager(dir.path());
        m.start(1, req(server.url("/file.bin")));
        assert!(m.wait_idle(Duration::from_secs(10)));
        m.retry(1);
        assert!(m.wait_idle(Duration::from_secs(10)));
        assert_eq!(m.get(1).unwrap().state, expected, "{range}");
        if expected == State::Completed {
            assert_eq!(fs::read(dir.path().join("file.bin")).unwrap(), b"abcdefgh");
        } else {
            assert!(!dir.path().join("file.bin").exists());
        }
    }
}

#[test]
fn cancel_stops_the_transfer_and_removes_partial_data() {
    let server = Server::start(|_, _, s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000000\r\n\r\n");
        let chunk = [7u8; 8192];
        for _ in 0..10_000 {
            if s.write_all(&chunk).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/huge.iso")));
    let t = Instant::now();
    while m.get(1).unwrap().received < 50_000 && t.elapsed() < Duration::from_secs(10) {
        m.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(m.get(1).unwrap().received > 0);
    assert!(dir.path().join("huge.iso.part").exists());
    m.cancel(1);
    assert!(m.wait_idle(Duration::from_secs(10)));
    assert_eq!(m.get(1).unwrap().state, State::Cancelled);
    assert!(!dir.path().join("huge.iso.part").exists());
    assert!(!dir.path().join("huge.iso").exists());
}

#[test]
fn shutdown_keeps_partial_data_for_the_next_session() {
    let server = Server::start(|_, _, s| {
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000000\r\n\r\n");
        for _ in 0..10_000 {
            if s.write_all(&[1u8; 8192]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, req(server.url("/big.iso")));
    while m.get(1).unwrap().received == 0 {
        m.poll();
        std::thread::sleep(Duration::from_millis(10));
    }
    m.shutdown();
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(1).unwrap();
    assert_eq!(d.state, State::Failed);
    assert_eq!(d.error.as_deref(), Some("Interrupted"));
    assert!(d.can_resume());
}

#[test]
fn data_urls_are_decoded_locally() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.start(1, Request { suggested_name: Some("hello".into()), ..req("data:text/plain;base64,SGVsbG8sIFRlcm4h".into()) });
    m.start(2, req("data:,a%20b".into()));
    assert!(m.wait_idle(Duration::from_secs(5)));
    assert_eq!(m.get(1).unwrap().filename, "hello.txt");
    assert_eq!(fs::read_to_string(dir.path().join("hello.txt")).unwrap(), "Hello, Tern!");
    assert_eq!(fs::read_to_string(dir.path().join("download.txt")).unwrap(), "a b");
}

#[test]
fn unsupported_schemes_fail_without_touching_disk() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("never-created");
    let (mut m, _) = manager(&sub);
    m.start(1, req("file:///etc/passwd".into()));
    m.start(2, req("blob:https://example.com/1234".into()));
    assert!(m.wait_idle(Duration::from_secs(5)));
    assert!(m.items().all(|d| d.state == State::Failed));
    assert!(!sub.exists());
}

#[test]
fn history_entries_restore_and_interrupted_ones_fail() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    m.restore([
        Download::from_history(1, "https://a/x".into(), "x".into(), None, None, 5, Some(5), State::Completed, None, 1, Some(2)),
        Download::from_history(2, "https://a/y".into(), "y".into(), None, None, 1, Some(5), State::InProgress, None, 1, None),
    ]);
    assert_eq!(m.active_count(), 0);
    assert_eq!(m.get(2).unwrap().state, State::Failed);
    assert_eq!(m.get(2).unwrap().error.as_deref(), Some("Interrupted"));
    // Newest first.
    assert_eq!(m.items().next().unwrap().id, 2);
    assert_eq!(m.clear_finished(), vec![1, 2]);
    assert_eq!(m.items().count(), 0);
}

#[test]
fn byte_formatting() {
    assert_eq!(format_bytes(999), "999 B");
    assert_eq!(format_bytes(1_500), "1.5 KB");
    assert_eq!(format_bytes(2_340_000_000), "2.3 GB");
}

fn stream_request(url: &str, total: Option<u64>) -> (Request, crossbeam_channel::Sender<Chunk>) {
    let (tx, rx) = crossbeam_channel::bounded(4);
    let request = Request {
        url: url.into(),
        content_disposition: Some("attachment; filename=\"result.csv\"".into()),
        method: Some("POST".into()),
        stream: Some(BodyStream::new(rx, total)),
        ..Default::default()
    };
    (request, tx)
}

#[test]
fn streamed_bodies_are_saved_without_a_fetch() {
    // Nothing listens on this port: the transfer must not touch the network.
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    let body = payload(100_000);
    let (request, tx) = stream_request("http://127.0.0.1:9/submit", Some(body.len() as u64));
    m.start(1, request);
    let b2 = body.clone();
    std::thread::spawn(move || {
        for chunk in b2.chunks(7_000) {
            tx.send(Ok(chunk.to_vec())).unwrap();
        }
        tx.send(Ok(Vec::new())).unwrap();
    });
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(1).unwrap();
    assert_eq!(d.state, State::Completed, "{:?}", d.error);
    assert_eq!(d.filename, "result.csv");
    assert_eq!(fs::read(dir.path().join("result.csv")).unwrap(), body);
}

#[test]
fn streams_cut_off_or_short_fail_and_post_retries_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    let (request, tx) = stream_request("http://127.0.0.1:9/submit", None);
    m.start(1, request);
    tx.send(Ok(b"abc".to_vec())).unwrap();
    drop(tx);
    assert!(m.wait_idle(Duration::from_secs(10)));
    assert_eq!(m.get(1).unwrap().state, State::Failed);

    let (request, tx) = stream_request("http://127.0.0.1:9/submit", Some(10));
    m.start(2, request);
    tx.send(Ok(b"abc".to_vec())).unwrap();
    tx.send(Ok(Vec::new())).unwrap();
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(2).unwrap();
    assert_eq!(d.state, State::Failed);
    assert!(d.error.as_deref().unwrap().contains("incomplete"), "{:?}", d.error);

    // The stream is used up; a POST cannot be repeated with GET.
    m.retry(2);
    assert!(m.wait_idle(Duration::from_secs(10)));
    let d = m.get(2).unwrap();
    assert_eq!(d.state, State::Failed);
    assert!(d.error.as_deref().unwrap().contains("POST"), "{:?}", d.error);
}

#[test]
fn cancelling_a_stream_drops_the_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let (mut m, _) = manager(dir.path());
    let (request, tx) = stream_request("http://127.0.0.1:9/submit", None);
    m.start(1, request);
    tx.send(Ok(b"abc".to_vec())).unwrap();
    m.cancel(1);
    assert!(m.wait_idle(Duration::from_secs(10)));
    assert_eq!(m.get(1).unwrap().state, State::Cancelled);
    // The engine sees the disconnect and stops its fetch.
    let deadline = Instant::now() + Duration::from_secs(5);
    while tx.send(Ok(b"x".to_vec())).is_ok() {
        assert!(Instant::now() < deadline, "receiver still alive after cancel");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!dir.path().join("result.csv.part").exists());
}
