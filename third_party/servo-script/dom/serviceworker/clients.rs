/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern: <https://w3c.github.io/ServiceWorker/#clients-interface>. Queries are answered by the
//! service worker manager (which asks the constellation for the origin's windows).

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::ClientsBinding::{
    ClientQueryOptions, ClientType, ClientsMethods,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::serviceworkerglobalscope::{ClientsQuery, ServiceWorkerGlobalScope};

#[dom_struct]
pub(crate) struct Clients {
    reflector_: Reflector,
}

impl Clients {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Clients> {
        reflect_dom_object(
            cx,
            Box::new(Clients {
                reflector_: Reflector::new(),
            }),
            global,
        )
    }

    fn scope(&self) -> DomRoot<ServiceWorkerGlobalScope> {
        DomRoot::downcast::<ServiceWorkerGlobalScope>(self.global())
            .expect("Clients only exist in service workers")
    }
}

impl ClientsMethods<crate::DomTypeHolder> for Clients {
    /// <https://w3c.github.io/ServiceWorker/#clients-get>
    fn Get(&self, cx: &mut JSContext, id: DOMString) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        self.scope()
            .query_clients(&promise, ClientsQuery::Get(id.to_string()));
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#clients-matchall>
    fn MatchAll(&self, cx: &mut JSContext, options: &ClientQueryOptions) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        if !matches!(options.type_, ClientType::Window | ClientType::All) {
            // Tern: only window clients are tracked.
            promise.resolve_native(cx, &Vec::<DomRoot<crate::dom::client::Client>>::new());
            return promise;
        }
        self.scope().query_clients(
            &promise,
            ClientsQuery::MatchAll {
                include_uncontrolled: options.includeUncontrolled,
            },
        );
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#clients-openwindow>
    fn OpenWindow(&self, cx: &mut JSContext, _url: USVString) -> RootedPromise {
        // Step 4: without transient activation, reject with "InvalidAccessError".
        let promise = Promise::new(cx, &self.global());
        promise.reject_error(cx, Error::InvalidAccess(None));
        promise
    }

    /// <https://w3c.github.io/ServiceWorker/#clients-claim>
    fn Claim(&self, cx: &mut JSContext) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        self.scope().query_clients(&promise, ClientsQuery::Claim);
        promise
    }
}
