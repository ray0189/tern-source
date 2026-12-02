/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::{Deref, DerefMut};

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{GenericCallback, GenericSender};
use servo_url::ImmutableOrigin;

use crate::client_storage::StorageProxyMap;

#[derive(Debug, Deserialize, Serialize)]
pub enum CacheStorageError<T> {
    Internal(T),
}

#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct CacheStorageThreadHandle {
    sender: GenericSender<CacheStorageThreadMessage>,
}

impl CacheStorageThreadHandle {
    pub fn new(sender: GenericSender<CacheStorageThreadMessage>) -> Self {
        CacheStorageThreadHandle { sender }
    }
}

impl From<CacheStorageThreadHandle> for GenericSender<CacheStorageThreadMessage> {
    fn from(handle: CacheStorageThreadHandle) -> Self {
        handle.sender
    }
}

impl From<GenericSender<CacheStorageThreadMessage>> for CacheStorageThreadHandle {
    fn from(sender: GenericSender<CacheStorageThreadMessage>) -> Self {
        CacheStorageThreadHandle::new(sender)
    }
}

impl Deref for CacheStorageThreadHandle {
    type Target = GenericSender<CacheStorageThreadMessage>;

    fn deref(&self) -> &Self::Target {
        &self.sender
    }
}

impl DerefMut for CacheStorageThreadHandle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sender
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum CacheStorageThreadMessage {
    /// <https://w3c.github.io/ServiceWorker/#cache-storage-has>
    HasCache {
        cache_name: String,
        callback: GenericCallback<CacheStorageThreadResponse>,
        proxy: StorageProxyMap,
        origin: ImmutableOrigin,
    },
    /// <https://w3c.github.io/ServiceWorker/#cache-storage-open>
    OpenCache {
        cache_name: String,
        callback: GenericCallback<CacheStorageThreadResponse>,
        proxy: StorageProxyMap,
        origin: ImmutableOrigin,
    },
    /// <https://w3c.github.io/ServiceWorker/#cache-keys>
    Keys {
        cache_name: String,
        callback: GenericCallback<CacheStorageThreadResponse>,
        origin: ImmutableOrigin,
    },
    DeleteCache {
        cache_name: String,
        callback: GenericCallback<CacheStorageThreadResponse>,
        proxy: StorageProxyMap,
        origin: ImmutableOrigin,
    },
    /// Tern patch: <https://w3c.github.io/ServiceWorker/#cache-matchall> (and `match`); with
    /// `cache_name: None`, search every cache of the origin (CacheStorage.match).
    MatchAll {
        cache_name: Option<String>,
        query: Option<CacheQuery>,
        callback: GenericCallback<CacheStorageThreadResponse>,
        origin: ImmutableOrigin,
    },
    /// Tern patch: <https://w3c.github.io/ServiceWorker/#cache-put> (also add/addAll).
    PutAll {
        cache_name: String,
        entries: Vec<(CachedRequest, CachedResponse)>,
        callback: GenericCallback<CacheStorageThreadResponse>,
        origin: ImmutableOrigin,
    },
    /// Tern patch: <https://w3c.github.io/ServiceWorker/#cache-delete>
    DeleteEntries {
        cache_name: String,
        query: CacheQuery,
        callback: GenericCallback<CacheStorageThreadResponse>,
        origin: ImmutableOrigin,
    },
    /// Tern patch: <https://w3c.github.io/ServiceWorker/#cache-storage-keys>
    CacheNames {
        callback: GenericCallback<CacheStorageThreadResponse>,
        origin: ImmutableOrigin,
    },
    /// Tern patch: delete every cache of origins whose host is `site` or a subdomain of it
    /// (`None`: every origin). Used by "Clear browsing data".
    ClearForSites(Option<Vec<String>>, GenericSender<()>),
    Exit(GenericSender<()>),
}

/// Tern patch: a request as stored in a cache (what matching needs).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CachedRequest {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, Vec<u8>)>,
}

/// Tern patch: a response as stored in a cache.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CachedResponse {
    pub url: String,
    /// "basic", "cors", "default" or "opaque".
    pub response_type: String,
    pub status: u16,
    pub status_text: Vec<u8>,
    pub headers: Vec<(String, Vec<u8>)>,
    pub body: Vec<u8>,
}

/// Tern patch: a cache query (<https://w3c.github.io/ServiceWorker/#query-cache>).
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CacheQuery {
    pub request: CachedRequest,
    pub ignore_search: bool,
    pub ignore_method: bool,
    pub ignore_vary: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum CacheStorageThreadResponse {
    HasCacheResult(Result<bool, String>),
    OpenCacheResult {
        result: Result<(), String>,
        cache_name: String,
    },
    KeysResult(Result<Vec<String>, String>),
    DeleteCacheResult(Result<bool, String>),
    /// Tern patch.
    MatchAllResult(Result<Vec<CachedResponse>, String>),
    PutAllResult(Result<(), String>),
    DeleteEntriesResult(Result<bool, String>),
    CacheNamesResult(Result<Vec<String>, String>),
}
