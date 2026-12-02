/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Tern patch: <https://w3c.github.io/media-capabilities/#media-capabilities-interface>.
//! Answers come from the GStreamer decoders actually present (`tern_mse::decoding_info`).

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::RootedPromise;
use crate::dom::bindings::codegen::Bindings::MediaCapabilitiesBinding::{
    MediaCapabilitiesDecodingInfo, MediaCapabilitiesEncodingInfo, MediaCapabilitiesInfo,
    MediaCapabilitiesMethods, MediaDecodingConfiguration, MediaDecodingType,
    MediaEncodingConfiguration,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::Promise;

#[dom_struct]
pub(crate) struct MediaCapabilities {
    reflector_: Reflector,
}

impl MediaCapabilities {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(MediaCapabilities { reflector_: Reflector::new() }), global)
    }
}

/// <https://w3c.github.io/media-capabilities/#valid-video-mime-type>: a parseable MIME type
/// with exactly one codec.
fn single_codec(content_type: &str) -> bool {
    tern_mse::parse_type(content_type).is_some_and(|t| t.codecs.len() == 1)
}

impl MediaCapabilitiesMethods<crate::DomTypeHolder> for MediaCapabilities {
    /// <https://w3c.github.io/media-capabilities/#dom-mediacapabilities-decodinginfo>
    fn DecodingInfo(&self, cx: &mut JSContext, configuration: &MediaDecodingConfiguration) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        let video = configuration.parent.video.as_ref();
        let audio = configuration.parent.audio.as_ref();
        // Step 1-2: a valid configuration has audio or video, each with a valid MIME type.
        if video.is_none() && audio.is_none() {
            promise.reject_error(cx, Error::Type(c"audio or video configuration required".to_owned()));
            return promise;
        }
        if video.is_some_and(|v| !single_codec(&v.contentType.str())) ||
            audio.is_some_and(|a| !single_codec(&a.contentType.str()))
        {
            promise.reject_error(cx, Error::Type(c"contentType must name exactly one codec".to_owned()));
            return promise;
        }
        if video.is_some_and(|v| !v.framerate.is_finite() || *v.framerate <= 0.0) {
            promise.reject_error(cx, Error::Type(c"invalid framerate".to_owned()));
            return promise;
        }
        // WebRTC decoding is not available in this engine.
        let mut info = tern_mse::DecodingInfo { supported: true, smooth: true, power_efficient: true };
        if configuration.type_ == MediaDecodingType::Webrtc {
            info = tern_mse::DecodingInfo { supported: false, smooth: false, power_efficient: false };
        } else {
            if let Some(v) = video {
                let r = tern_mse::decoding_info(
                    &v.contentType.str(),
                    Some((v.width, v.height, *v.framerate, v.bitrate)),
                );
                info.supported &= r.supported;
                info.smooth &= r.smooth;
                info.power_efficient &= r.power_efficient;
            }
            if let Some(a) = audio {
                let r = tern_mse::decoding_info(&a.contentType.str(), None);
                info.supported &= r.supported;
                info.smooth &= r.smooth;
                // Audio decoding is cheap; only video decides power efficiency.
                if video.is_none() {
                    info.power_efficient = r.supported;
                }
            }
            if !info.supported {
                info.smooth = false;
                info.power_efficient = false;
            }
        }
        let result = MediaCapabilitiesDecodingInfo {
            parent: MediaCapabilitiesInfo {
                supported: info.supported,
                smooth: info.smooth,
                powerEfficient: info.power_efficient,
            },
        };
        promise.resolve_native(cx, &result);
        promise
    }

    /// <https://w3c.github.io/media-capabilities/#dom-mediacapabilities-encodinginfo>
    /// Encoding (MediaRecorder, WebRTC) is not implemented: everything is unsupported.
    fn EncodingInfo(&self, cx: &mut JSContext, configuration: &MediaEncodingConfiguration) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        if configuration.parent.video.is_none() && configuration.parent.audio.is_none() {
            promise.reject_error(cx, Error::Type(c"audio or video configuration required".to_owned()));
            return promise;
        }
        let result = MediaCapabilitiesEncodingInfo {
            parent: MediaCapabilitiesInfo { supported: false, smooth: false, powerEfficient: false },
        };
        promise.resolve_native(cx, &result);
        promise
    }
}
