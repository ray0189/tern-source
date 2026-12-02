/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: CSS container queries need each size container's laid-out size. Style asks for
//! it (`query_container_size`), layout measures it, and script restyles a container's subtree
//! and lays out again when the size changed, as browsers interleave style and layout. Layout
//! runs on the script thread, so the measurements are handed over in a thread-local instead
//! of changing `ReflowResult` (in `layout_api`, which Tern does not vendor).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};

/// Set by style (on any thread) when a container query looked up a container size: layout
/// then measures containers. Pages without container queries pay nothing.
static QUERIED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static MEASURED: RefCell<Vec<(usize, i32, i32)>> = const { RefCell::new(Vec::new()) };
    static RELAYOUT_DEPTH: Cell<u8> = const { Cell::new(0) };
}

pub fn note_container_query() {
    QUERIED.store(true, Ordering::Relaxed);
}

/// Layout: whether containers need measuring.
pub fn containers_queried() -> bool {
    QUERIED.load(Ordering::Relaxed)
}

/// Layout: a size container's content size (opaque node address, app units).
pub fn push_measurement(node: usize, width: i32, height: i32) {
    MEASURED.with(|m| m.borrow_mut().push((node, width, height)));
}

pub(crate) fn take_measurements() -> Vec<(usize, i32, i32)> {
    MEASURED.with(|m| std::mem::take(&mut *m.borrow_mut()))
}

/// Script: run `f` (a reflow) as a container-query relayout, at most twice in a row.
pub(crate) fn relayout_allowed() -> bool {
    RELAYOUT_DEPTH.get() < 2
}

pub(crate) fn with_relayout<R>(f: impl FnOnce() -> R) -> R {
    RELAYOUT_DEPTH.set(RELAYOUT_DEPTH.get() + 1);
    let r = f();
    RELAYOUT_DEPTH.set(RELAYOUT_DEPTH.get() - 1);
    r
}
