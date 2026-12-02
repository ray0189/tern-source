/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! <https://w3c.github.io/ServiceWorker/#client-interface>. Tern: a client is a window
//! (pipeline) of the service worker's origin, as reported by the constellation.

use crossbeam_channel::Sender;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::JSObject;
use js::rust::{CustomAutoRooterGuard, HandleValue};
use script_bindings::error::ErrorResult;
use script_bindings::reflector::Reflector;
use servo_base::id::ServiceWorkerId;

use crate::dom::bindings::codegen::Bindings::ClientBinding::{ClientMethods, FrameType};
use crate::dom::bindings::codegen::Bindings::ClientsBinding::ClientType;
use crate::dom::bindings::codegen::Bindings::MessagePortBinding::StructuredSerializeOptions;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::serviceworker_manager::Internal;
use crate::dom::serviceworkerglobalscope::{ClientData, WorkerToManager};

#[dom_struct]
pub(crate) struct Client {
    reflector_: Reflector,
    #[no_trace]
    #[ignore_malloc_size_of = "channel"]
    manager_sender: Sender<Internal>,
    #[no_trace]
    data: ClientData,
    #[no_trace]
    source: ServiceWorkerId,
}

impl Client {
    pub(crate) fn new_inherited(
        manager_sender: Sender<Internal>,
        data: ClientData,
        source: ServiceWorkerId,
    ) -> Client {
        Client {
            reflector_: Reflector::new(),
            manager_sender,
            data,
            source,
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>
    fn post_message_impl(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        let data = structuredclone::write(cx, message, Some(transfer))?;
        self.manager_sender
            .send(Internal::FromWorker(WorkerToManager::PostMessage {
                client: self.data.pipeline_id,
                data,
                source: self.source,
            }))
            .map_err(|_| Error::Type(c"Failed to send message to the client".to_owned()))
    }
}

impl ClientMethods<crate::DomTypeHolder> for Client {
    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage>
    fn PostMessage(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        self.post_message_impl(cx, message, transfer)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>
    fn PostMessage_(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        options: &StructuredSerializeOptions,
    ) -> ErrorResult {
        auto_root!(&in(cx) let guard =
            options
                .transfer
                .iter()
                .map(|js| js.get())
                .collect::<Vec<_>>());
        self.post_message_impl(cx, message, guard)
    }

    /// <https://w3c.github.io/ServiceWorker/#client-url-attribute>
    fn Url(&self) -> USVString {
        USVString(self.data.url.as_str().to_owned())
    }

    /// <https://w3c.github.io/ServiceWorker/#client-frametype>
    fn FrameType(&self) -> FrameType {
        if self.data.top_level {
            FrameType::Top_level
        } else {
            FrameType::Nested
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#client-id>
    fn Id(&self) -> DOMString {
        self.data.pipeline_id.to_string().into()
    }

    /// <https://w3c.github.io/ServiceWorker/#client-type>
    fn Type(&self) -> ClientType {
        ClientType::Window
    }
}
