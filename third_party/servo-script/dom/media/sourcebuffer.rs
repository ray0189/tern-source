/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: `SourceBuffer` (<https://w3c.github.io/media-source/#sourcebuffer>).

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;

use crate::dom::bindings::buffer_source::get_buffer_source_copy;
use crate::dom::bindings::codegen::Bindings::SourceBufferBinding::{AppendMode, SourceBufferMethods};
use crate::dom::bindings::codegen::UnionTypes::ArrayBufferViewOrArrayBuffer;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::mediasource::{mse_error, type_error};
use crate::dom::timeranges::{TimeRanges, TimeRangesContainer};
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct SourceBuffer {
    eventtarget: EventTarget,
    #[no_trace]
    #[ignore_malloc_size_of = "GStreamer object"]
    inner: tern_mse::SourceBuffer,
    append_window_start: Cell<f64>,
    append_window_end: Cell<f64>,
}

impl SourceBuffer {
    pub(crate) fn new(cx: &mut JSContext, window: &Window, inner: tern_mse::SourceBuffer) -> DomRoot<SourceBuffer> {
        reflect_dom_object(
            cx,
            Box::new(SourceBuffer {
                eventtarget: EventTarget::new_inherited(),
                inner,
                append_window_start: Cell::new(0.0),
                append_window_end: Cell::new(f64::INFINITY),
            }),
            window,
        )
    }

    pub(crate) fn inner(&self) -> &tern_mse::SourceBuffer {
        &self.inner
    }

    pub(crate) fn id(&self) -> tern_mse::SourceBufferId {
        self.inner.id()
    }
}

impl SourceBufferMethods<crate::DomTypeHolder> for SourceBuffer {
    fn Mode(&self) -> AppendMode {
        match self.inner.mode() {
            tern_mse::AppendMode::Segments => AppendMode::Segments,
            tern_mse::AppendMode::Sequence => AppendMode::Sequence,
        }
    }

    fn SetMode(&self, mode: AppendMode) -> ErrorResult {
        let mode = match mode {
            AppendMode::Segments => tern_mse::AppendMode::Segments,
            AppendMode::Sequence => tern_mse::AppendMode::Sequence,
        };
        self.inner.set_mode(mode).map_err(mse_error)
    }

    fn Updating(&self) -> bool {
        self.inner.updating()
    }

    fn Buffered(&self, cx: &mut JSContext) -> DomRoot<TimeRanges> {
        let mut ranges = TimeRangesContainer::default();
        for (start, end) in self.inner.buffered().unwrap_or_default() {
            let _ = ranges.add(start, end);
        }
        let global = self.global();
        TimeRanges::new(cx, global.as_window(), ranges)
    }

    fn TimestampOffset(&self) -> Finite<f64> {
        Finite::wrap(self.inner.timestamp_offset())
    }

    fn SetTimestampOffset(&self, value: Finite<f64>) -> ErrorResult {
        self.inner.set_timestamp_offset(*value).map_err(mse_error)
    }

    fn AppendWindowStart(&self) -> Finite<f64> {
        Finite::wrap(self.append_window_start.get())
    }

    fn SetAppendWindowStart(&self, value: Finite<f64>) -> ErrorResult {
        if *value < 0.0 || *value >= self.append_window_end.get() {
            return Err(type_error("invalid appendWindowStart"));
        }
        self.append_window_start.set(*value);
        Ok(())
    }

    fn AppendWindowEnd(&self) -> f64 {
        self.append_window_end.get()
    }

    fn SetAppendWindowEnd(&self, value: f64) -> ErrorResult {
        if value.is_nan() || value <= self.append_window_start.get() {
            return Err(type_error("invalid appendWindowEnd"));
        }
        self.append_window_end.set(value);
        Ok(())
    }

    event_handler!(updatestart, GetOnupdatestart, SetOnupdatestart);
    event_handler!(update, GetOnupdate, SetOnupdate);
    event_handler!(updateend, GetOnupdateend, SetOnupdateend);
    event_handler!(error, GetOnerror, SetOnerror);
    event_handler!(abort, GetOnabort, SetOnabort);

    fn AppendBuffer(&self, data: ArrayBufferViewOrArrayBuffer) -> ErrorResult {
        let bytes = match &data {
            ArrayBufferViewOrArrayBuffer::ArrayBufferView(view) => get_buffer_source_copy(view.into()),
            ArrayBufferViewOrArrayBuffer::ArrayBuffer(buffer) => get_buffer_source_copy(buffer.into()),
        };
        self.inner.append(&bytes).map_err(mse_error)
    }

    fn Abort(&self) -> ErrorResult {
        self.inner.abort().map_err(mse_error)
    }

    fn ChangeType(&self, type_: DOMString) -> ErrorResult {
        self.inner.change_type(&type_.str()).map_err(mse_error)
    }

    fn Remove(&self, start: Finite<f64>, end: f64) -> ErrorResult {
        self.inner.remove(*start, end).map_err(mse_error)
    }
}
