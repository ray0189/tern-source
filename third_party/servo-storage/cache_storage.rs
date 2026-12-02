/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::fmt::Debug;
use std::path::PathBuf;
use std::thread;

use log::error;
use servo_base::generic_channel::{self, GenericReceiver, GenericSender};
use servo_url::ImmutableOrigin;
use storage_traits::cache_storage::{
    CacheQuery, CacheStorageError, CacheStorageThreadHandle, CacheStorageThreadMessage,
    CacheStorageThreadResponse, CachedRequest, CachedResponse,
};
use storage_traits::client_storage::StorageProxyMap;

trait CacheStorageEngine {
    type Error: Debug;

    /// <https://w3c.github.io/ServiceWorker/#cache-storage-has>
    fn has_cache(
        &mut self,
        origin: ImmutableOrigin,
        cache_name: &str,
    ) -> Result<bool, CacheStorageError<Self::Error>>;

    /// <https://w3c.github.io/ServiceWorker/#cache-storage-open>
    fn open_cache(
        &mut self,
        origin: ImmutableOrigin,
        cache_name: String,
        proxy_map: &StorageProxyMap,
    ) -> Result<(), CacheStorageError<Self::Error>>;

    /// <https://w3c.github.io/ServiceWorker/#cache-keys>
    fn keys(
        &mut self,
        origin: ImmutableOrigin,
        cache_name: &str,
    ) -> Result<Vec<String>, CacheStorageError<Self::Error>>;

    /// <https://w3c.github.io/ServiceWorker/#dom-cachestorage-delete>
    fn delete_cache(
        &mut self,
        origin: ImmutableOrigin,
        cache_name: &str,
        proxy_map: &StorageProxyMap,
    ) -> Result<bool, CacheStorageError<Self::Error>>;
}

/// Tern patch: a cache is a list of stored (request, response) pairs, in insertion order.
/// <https://w3c.github.io/ServiceWorker/#dfn-request-response-list>
type RequestResponseList = Vec<(CachedRequest, CachedResponse)>;

/// Tern patch: Cache Storage with request/response storage, matching and persistence.
/// The map is written to `storage_dir/caches.postcard` after every change (absent for
/// in-memory storage).
pub struct MemCacheStorageEngine {
    /// <https://w3c.github.io/ServiceWorker/#dfn-name-to-cache-map>, per origin, in creation order.
    name_to_cache_map: Vec<((ImmutableOrigin, String), RequestResponseList)>,
    storage_file: Option<PathBuf>,
}

/// Upper bound on what one origin may store (bytes of bodies + headers), like a quota.
const MAX_BYTES_PER_ORIGIN: usize = 256 * 1024 * 1024;

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

fn strip_query(url: &str) -> &str {
    let url = strip_fragment(url);
    url.split('?').next().unwrap_or(url)
}

fn header<'a>(headers: &'a [(String, Vec<u8>)], name: &str) -> Option<&'a [u8]> {
    headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_slice())
}

/// <https://w3c.github.io/ServiceWorker/#request-matches-cached-item-algorithm>
fn request_matches(query: &CacheQuery, stored: &CachedRequest, response: &CachedResponse) -> bool {
    if !query.ignore_method && !query.request.method.eq_ignore_ascii_case("GET") {
        return false;
    }
    let (a, b) = if query.ignore_search {
        (strip_query(&query.request.url), strip_query(&stored.url))
    } else {
        (strip_fragment(&query.request.url), strip_fragment(&stored.url))
    };
    if a != b {
        return false;
    }
    if query.ignore_vary {
        return true;
    }
    let Some(vary) = header(&response.headers, "vary") else { return true };
    for name in String::from_utf8_lossy(vary).split(',').map(str::trim).filter(|n| !n.is_empty()) {
        if name == "*" {
            return false;
        }
        if header(&query.request.headers, name) != header(&stored.headers, name) {
            return false;
        }
    }
    true
}

fn entry_size(entry: &(CachedRequest, CachedResponse)) -> usize {
    let h = |hs: &[(String, Vec<u8>)]| hs.iter().map(|(n, v)| n.len() + v.len()).sum::<usize>();
    entry.0.url.len() + h(&entry.0.headers) + entry.1.body.len() + h(&entry.1.headers) + entry.1.url.len()
}

impl MemCacheStorageEngine {
    fn new(storage_file: Option<PathBuf>) -> Self {
        let name_to_cache_map = storage_file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|bytes| postcard::from_bytes(&bytes).ok())
            .unwrap_or_default();
        MemCacheStorageEngine { name_to_cache_map, storage_file }
    }

    fn persist(&self) {
        let Some(file) = &self.storage_file else { return };
        match postcard::to_allocvec(&self.name_to_cache_map) {
            Ok(bytes) => {
                // Write-then-rename so a crash never leaves a truncated store.
                let tmp = file.with_extension("tmp");
                if std::fs::write(&tmp, bytes).is_ok() {
                    let _ = std::fs::rename(&tmp, file);
                }
            },
            Err(e) => error!("CacheStorage: could not serialize caches: {e:?}"),
        }
    }

    fn cache(&self, origin: &ImmutableOrigin, name: &str) -> Option<&RequestResponseList> {
        self.name_to_cache_map
            .iter()
            .find(|((o, n), _)| o == origin && n == name)
            .map(|(_, list)| list)
    }

    fn cache_mut(&mut self, origin: &ImmutableOrigin, name: &str) -> Option<&mut RequestResponseList> {
        self.name_to_cache_map
            .iter_mut()
            .find(|((o, n), _)| o == origin && n == name)
            .map(|(_, list)| list)
    }

    fn origin_bytes(&self, origin: &ImmutableOrigin) -> usize {
        self.name_to_cache_map
            .iter()
            .filter(|((o, _), _)| o == origin)
            .flat_map(|(_, list)| list.iter())
            .map(entry_size)
            .sum()
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-matchall> parallel steps.
    fn match_all(
        &self,
        origin: &ImmutableOrigin,
        cache_name: Option<&str>,
        query: Option<&CacheQuery>,
    ) -> Result<Vec<CachedResponse>, String> {
        let lists: Vec<&RequestResponseList> = match cache_name {
            Some(name) => vec![self.cache(origin, name).ok_or("no such cache")?],
            None => self
                .name_to_cache_map
                .iter()
                .filter(|((o, _), _)| o == origin)
                .map(|(_, l)| l)
                .collect(),
        };
        let mut out = Vec::new();
        for list in lists {
            for (req, resp) in list {
                if query.is_none_or(|q| request_matches(q, req, resp)) {
                    out.push(resp.clone());
                }
            }
            // CacheStorage.match returns the first match in cache-creation order.
            if cache_name.is_none() && !out.is_empty() {
                break;
            }
        }
        Ok(out)
    }

    /// <https://w3c.github.io/ServiceWorker/#batch-cache-operations-algorithm> (put).
    fn put_all(
        &mut self,
        origin: &ImmutableOrigin,
        cache_name: &str,
        entries: Vec<(CachedRequest, CachedResponse)>,
    ) -> Result<(), String> {
        let added: usize = entries.iter().map(entry_size).sum();
        if self.origin_bytes(origin) + added > MAX_BYTES_PER_ORIGIN {
            return Err("QuotaExceededError".into());
        }
        let list = self.cache_mut(origin, cache_name).ok_or("no such cache")?;
        for (request, response) in entries {
            // Remove existing entries matching this request (Vary ignored, per spec).
            let query = CacheQuery { request: request.clone(), ignore_search: false, ignore_method: false, ignore_vary: true };
            list.retain(|(r, s)| !request_matches(&query, r, s));
            list.push((request, response));
        }
        self.persist();
        Ok(())
    }

    fn delete_entries(&mut self, origin: &ImmutableOrigin, cache_name: &str, query: &CacheQuery) -> Result<bool, String> {
        let Some(list) = self.cache_mut(origin, cache_name) else { return Ok(false) };
        let before = list.len();
        list.retain(|(r, s)| !request_matches(query, r, s));
        let removed = list.len() != before;
        if removed {
            self.persist();
        }
        Ok(removed)
    }

    fn clear_for_sites(&mut self, sites: Option<&[String]>) {
        let before = self.name_to_cache_map.len();
        self.name_to_cache_map.retain(|((origin, _), _)| {
            let Some(sites) = sites else { return false };
            let host = match origin {
                ImmutableOrigin::Tuple(_, host, _) => host.to_string(),
                ImmutableOrigin::Opaque(_) => return true,
            };
            !sites.iter().any(|site| host == *site || host.ends_with(&format!(".{site}")))
        });
        if self.name_to_cache_map.len() != before {
            self.persist();
        }
    }

    fn cache_names(&self, origin: &ImmutableOrigin) -> Vec<String> {
        self.name_to_cache_map.iter().filter(|((o, _), _)| o == origin).map(|((_, n), _)| n.clone()).collect()
    }
}

impl CacheStorageEngine for MemCacheStorageEngine {
    type Error = ();

    /// <https://w3c.github.io/ServiceWorker/#cache-storage-has>
    fn has_cache(&mut self, origin: ImmutableOrigin, cache_name: &str) -> Result<bool, CacheStorageError<Self::Error>> {
        Ok(self.cache(&origin, cache_name).is_some())
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-storage-open>
    fn open_cache(
        &mut self,
        origin: ImmutableOrigin,
        cache_name: String,
        proxy_map: &StorageProxyMap,
    ) -> Result<(), CacheStorageError<Self::Error>> {
        if self.cache(&origin, &cache_name).is_some() {
            return Ok(());
        }
        let Ok(response) = proxy_map.handle.create_database(proxy_map.bottle_id, cache_name.clone()).recv() else {
            return Err(CacheStorageError::Internal(()));
        };
        if response.is_err() {
            return Err(CacheStorageError::Internal(()));
        }
        self.name_to_cache_map.push(((origin, cache_name), Vec::new()));
        self.persist();
        Ok(())
    }

    /// <https://w3c.github.io/ServiceWorker/#cache-keys>
    fn keys(&mut self, origin: ImmutableOrigin, cache_name: &str) -> Result<Vec<String>, CacheStorageError<Self::Error>> {
        let Some(list) = self.cache(&origin, cache_name) else {
            return Err(CacheStorageError::Internal(()));
        };
        Ok(list.iter().map(|(request, _)| request.url.clone()).collect())
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-cachestorage-delete>
    fn delete_cache(
        &mut self,
        origin: ImmutableOrigin,
        cache_name: &str,
        proxy: &StorageProxyMap,
    ) -> Result<bool, CacheStorageError<Self::Error>> {
        let before = self.name_to_cache_map.len();
        self.name_to_cache_map.retain(|((o, n), _)| !(o == &origin && n == cache_name));
        let has = self.name_to_cache_map.len() != before;
        if has {
            let _ = proxy.handle.delete_database(proxy.bottle_id, cache_name.to_string()).recv();
            self.persist();
        }
        Ok(has)
    }
}

pub trait CacheStorageThreadFactory {
    fn new(config_dir: Option<PathBuf>, temporary_storage: bool) -> Self;
}

impl CacheStorageThreadFactory for CacheStorageThreadHandle {
    fn new(config_dir: Option<PathBuf>, temporary_storage: bool) -> CacheStorageThreadHandle {
        let (generic_sender, generic_receiver) = generic_channel::channel().unwrap();
        let mut temp_dir: Option<tempfile::TempDir> = None;
        let base_dir = config_dir
            .unwrap_or_else(|| {
                let tmp_dir = tempfile::tempdir().unwrap();
                let path = tmp_dir.path().to_path_buf();
                temp_dir = Some(tmp_dir);
                path
            })
            .join("cachestorage");
        let storage_dir = if temporary_storage {
            let unique_id = uuid::Uuid::new_v4().to_string();
            base_dir.join("temporary").join(unique_id)
        } else {
            base_dir.join("default_v1")
        };
        std::fs::create_dir_all(&storage_dir)
            .expect("Failed to create CacheStorage storage directory");
        let sender_clone = generic_sender.clone();
        thread::Builder::new()
            .name("CacheStorageThread".to_owned())
            .spawn(move || {
                // Keep temp_dir alive while the thread runs.
                let _ = temp_dir;
                let engine = MemCacheStorageEngine::new(Some(storage_dir.join("caches.postcard")));
                let mut cache_storage_thread =
                    CacheStorageThread::new(sender_clone, generic_receiver, engine);
                cache_storage_thread.start();
            })
            .expect("Thread spawning failed");

        CacheStorageThreadHandle::new(generic_sender)
    }
}

struct CacheStorageThread {
    receiver: GenericReceiver<CacheStorageThreadMessage>,
    // Note: a sender to self might be required later for the storage engine.
    _sender: GenericSender<CacheStorageThreadMessage>,
    engine: MemCacheStorageEngine,
}

impl CacheStorageThread {
    pub fn new(
        _sender: GenericSender<CacheStorageThreadMessage>,
        receiver: GenericReceiver<CacheStorageThreadMessage>,
        engine: MemCacheStorageEngine,
    ) -> CacheStorageThread {
        CacheStorageThread {
            _sender,
            receiver,
            engine,
        }
    }

    pub fn start(&mut self) {
        while let Ok(message) = self.receiver.recv() {
            match message {
                CacheStorageThreadMessage::HasCache {
                    cache_name,
                    callback,
                    proxy: _,
                    origin,
                } => {
                    let result = self.engine.has_cache(origin.clone(), &cache_name);
                    if callback
                        .send(CacheStorageThreadResponse::HasCacheResult(
                            result.map_err(|e| format!("{:?}", e)),
                        ))
                        .is_err()
                    {
                        error!("Failed to send response to script for HasCache message.");
                    }
                },
                CacheStorageThreadMessage::OpenCache {
                    cache_name,
                    callback,
                    proxy,
                    origin,
                } => {
                    let result = self
                        .engine
                        .open_cache(origin.clone(), cache_name.clone(), &proxy);
                    if callback
                        .send(CacheStorageThreadResponse::OpenCacheResult {
                            result: result.map_err(|e| format!("{:?}", e)),
                            cache_name,
                        })
                        .is_err()
                    {
                        error!("Failed to send response to script for OpenCache message.");
                    }
                },
                CacheStorageThreadMessage::Keys {
                    cache_name,
                    callback,
                    origin,
                } => {
                    let result = self.engine.keys(origin.clone(), &cache_name);
                    if callback
                        .send(CacheStorageThreadResponse::KeysResult(
                            result.map_err(|e| format!("{:?}", e)),
                        ))
                        .is_err()
                    {
                        error!("Failed to send response to script for Keys message.");
                    }
                },
                CacheStorageThreadMessage::DeleteCache {
                    cache_name,
                    callback,
                    proxy,
                    origin,
                } => {
                    let result = self
                        .engine
                        .delete_cache(origin.clone(), &cache_name, &proxy);
                    if callback
                        .send(CacheStorageThreadResponse::DeleteCacheResult(
                            result.map_err(|e| format!("{:?}", e)),
                        ))
                        .is_err()
                    {
                        error!("Failed to send response to script for DeleteCache message.");
                    }
                },
                CacheStorageThreadMessage::MatchAll { cache_name, query, callback, origin } => {
                    let result = self.engine.match_all(&origin, cache_name.as_deref(), query.as_ref());
                    let _ = callback.send(CacheStorageThreadResponse::MatchAllResult(result));
                },
                CacheStorageThreadMessage::PutAll { cache_name, entries, callback, origin } => {
                    let result = self.engine.put_all(&origin, &cache_name, entries);
                    let _ = callback.send(CacheStorageThreadResponse::PutAllResult(result));
                },
                CacheStorageThreadMessage::DeleteEntries { cache_name, query, callback, origin } => {
                    let result = self.engine.delete_entries(&origin, &cache_name, &query);
                    let _ = callback.send(CacheStorageThreadResponse::DeleteEntriesResult(result));
                },
                CacheStorageThreadMessage::CacheNames { callback, origin } => {
                    let _ = callback.send(CacheStorageThreadResponse::CacheNamesResult(Ok(self.engine.cache_names(&origin))));
                },
                CacheStorageThreadMessage::ClearForSites(sites, sender) => {
                    self.engine.clear_for_sites(sites.as_deref());
                    let _ = sender.send(());
                },
                CacheStorageThreadMessage::Exit(sender) => {
                    let _ = sender.send(());
                    break;
                },
            }
        }
    }
}
