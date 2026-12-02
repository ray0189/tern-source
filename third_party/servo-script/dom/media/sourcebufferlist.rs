/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: `SourceBufferList` (<https://w3c.github.io/media-source/#sourcebufferlist>).

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;

use script_bindings::cell::DomRefCell;
use crate::dom::bindings::codegen::Bindings::SourceBufferListBinding::SourceBufferListMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::eventtarget::EventTarget;
use crate::dom::sourcebuffer::SourceBuffer;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct SourceBufferList {
    eventtarget: EventTarget,
    buffers: DomRefCell<Vec<Dom<SourceBuffer>>>,
}

impl SourceBufferList {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<SourceBufferList> {
        reflect_dom_object(
            cx,
            Box::new(SourceBufferList { eventtarget: EventTarget::new_inherited(), buffers: DomRefCell::new(Vec::new()) }),
            window,
        )
    }

    pub(crate) fn push(&self, sb: &SourceBuffer) {
        self.buffers.borrow_mut().push(Dom::from_ref(sb));
    }

    pub(crate) fn remove(&self, sb: &SourceBuffer) -> bool {
        let mut v = self.buffers.borrow_mut();
        let before = v.len();
        v.retain(|b| !std::ptr::eq(&**b, sb));
        v.len() != before
    }

    pub(crate) fn find(&self, id: tern_mse::SourceBufferId) -> Option<DomRoot<SourceBuffer>> {
        self.buffers.borrow().iter().find(|b| b.id() == id).map(|b| DomRoot::from_ref(&**b))
    }
}

impl SourceBufferListMethods<crate::DomTypeHolder> for SourceBufferList {
    fn Length(&self) -> u32 {
        self.buffers.borrow().len() as u32
    }

    event_handler!(addsourcebuffer, GetOnaddsourcebuffer, SetOnaddsourcebuffer);
    event_handler!(removesourcebuffer, GetOnremovesourcebuffer, SetOnremovesourcebuffer);

    fn IndexedGetter(&self, index: u32) -> Option<DomRoot<SourceBuffer>> {
        self.buffers.borrow().get(index as usize).map(|b| DomRoot::from_ref(&**b))
    }
}
