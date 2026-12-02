/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crossbeam_channel::Sender;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::WindowClientBinding::WindowClientMethods;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::str::USVString;
use servo_base::id::ServiceWorkerId;

use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::client::Client;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::serviceworker_manager::Internal;
use crate::dom::serviceworkerglobalscope::ClientData;

#[dom_struct]
pub(crate) struct WindowClient {
    client: Client,
}

impl WindowClient {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        manager_sender: Sender<Internal>,
        data: ClientData,
        source: ServiceWorkerId,
    ) -> DomRoot<WindowClient> {
        reflect_dom_object(
            cx,
            Box::new(WindowClient {
                client: Client::new_inherited(manager_sender, data, source),
            }),
            global,
        )
    }
}

impl WindowClientMethods<crate::DomTypeHolder> for WindowClient {
    /// <https://w3c.github.io/ServiceWorker/#dom-windowclient-focus>
    fn Focus(&self, cx: &mut JSContext) -> RootedPromise {
        // Step 1: not allowed without transient activation (service workers in Tern never have
        // one: notifications are not supported).
        let promise = Promise::new(cx, &self.global());
        promise.reject_error(cx, Error::InvalidAccess(None));
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-windowclient-navigate>
    fn Navigate(&self, cx: &mut JSContext, _url: USVString) -> RootedPromise {
        // Tern: not supported yet.
        let promise = Promise::new(cx, &self.global());
        promise.reject_error(cx, Error::Type(c"WindowClient.navigate() is not supported".to_owned()));
        promise
    }
}
