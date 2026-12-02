/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: navigation responses that became downloads.
//!
//! When a navigation response is a download, the network layer (`servo-net`, main process)
//! keeps the fetch running and streams its body into a bounded channel registered here,
//! instead of letting the page's script thread abort it. The script thread learns the token
//! from a marker header on the response, passes it to the embedder in
//! [`crate::DownloadRequest::stream`], and the embedder claims the stream with [`claim`].
//! The download is therefore one fetch with the original method, body and cookies, and it
//! survives the navigating content process exiting after the load is aborted.
//!
//! The registry is process-local and only populated in the process that runs the network
//! layer (the embedder's). Tokens are the fetch's random `RequestId`, which only the process
//! that made the request knows; a claim must also name the same `WebView`.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use servo_base::id::WebViewId;
use url::Url;

/// Response header the network layer sets (and strips from server responses) to tell the
/// script thread that the response body has been handed over. Its value is the token.
pub const MARKER_HEADER: &str = "x-tern-download-stream";

/// One item of a body stream: `Ok(bytes)` with data, `Ok(empty)` once at the end, `Err` on a
/// network error. A disconnect without the end item means the transfer was cut off.
pub type Chunk = Result<Vec<u8>, String>;

/// Chunks buffered before the network layer waits for the embedder (back-pressure).
pub const CHANNEL_CAPACITY: usize = 64;

/// Unclaimed streams are dropped (which cancels their fetch) after this long.
const UNCLAIMED_TIMEOUT: Duration = Duration::from_secs(60);

/// A response body waiting for (or owned by) the embedder.
pub struct DownloadStream {
    pub webview_id: Option<WebViewId>,
    /// Final URL of the response.
    pub url: Url,
    /// Method of the request that produced the response (`POST` for form results).
    pub method: String,
    /// Size of the decoded body, when the response says so (`Content-Length` without a
    /// `Content-Encoding`).
    pub total: Option<u64>,
    pub receiver: Receiver<Chunk>,
    registered: Instant,
}

static STREAMS: LazyLock<Mutex<HashMap<String, DownloadStream>>> = LazyLock::new(Default::default);

/// Network layer: register a stream under `token`. Also drops streams nobody claimed in time.
pub fn register(
    token: String,
    webview_id: Option<WebViewId>,
    url: Url,
    method: String,
    total: Option<u64>,
    receiver: Receiver<Chunk>,
) {
    let mut streams = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    streams.retain(|_, s| s.registered.elapsed() < UNCLAIMED_TIMEOUT);
    streams.insert(
        token,
        DownloadStream {
            webview_id,
            url,
            method,
            total,
            receiver,
            registered: Instant::now(),
        },
    );
}

/// Embedder: take the stream for `token`, if it exists and belongs to `webview_id`.
pub fn claim(token: &str, webview_id: WebViewId) -> Option<DownloadStream> {
    let mut streams = STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    let matches = streams
        .get(token)
        .is_some_and(|s| s.webview_id.is_none_or(|id| id == webview_id));
    if matches { streams.remove(token) } else { None }
}

/// Drop an unclaimed stream (cancels its fetch).
pub fn discard(token: &str) {
    STREAMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(token);
}
