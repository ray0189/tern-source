/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: `Range.getClientRects()` for a partially selected text node needs the rects of
//! the selected characters only. Layout runs on the script thread, so the character range is
//! handed to the box-areas query through this thread-local instead of changing the `Layout`
//! trait (in `layout_api`, which Tern does not vendor).

use std::cell::Cell;

use servo_base::text::{RangeAny, Utf32CodeUnits};

thread_local! {
    static TEXT_RANGE: Cell<Option<RangeAny<Utf32CodeUnits>>> = const { Cell::new(None) };
}

/// Run `f` (a box-areas query on a text node) restricted to `range` (offsets in the node's
/// text, in Unicode scalar values; open ends mean the start or end of the node).
pub fn with_text_range<R>(range: RangeAny<Utf32CodeUnits>, f: impl FnOnce() -> R) -> R {
    let previous = TEXT_RANGE.replace(Some(range));
    let result = f();
    TEXT_RANGE.set(previous);
    result
}

/// Layout: the character range of the current text box-areas query, if restricted.
pub fn current_text_range() -> Option<RangeAny<Utf32CodeUnits>> {
    TEXT_RANGE.get()
}
