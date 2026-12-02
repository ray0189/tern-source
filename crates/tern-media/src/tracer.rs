//! The in-process GStreamer tracer that feeds [`crate::snapshot`].

use std::time::Instant;

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;
use gstreamer::subclass::prelude::*;

use crate::{DecoderInfo, PadRole, PipelineStats, family_of, record_buffering, record_frame, root_name, state};

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TernTracer;

    #[glib::object_subclass]
    impl ObjectSubclass for TernTracer {
        const NAME: &'static str = "TernMediaTracer";
        type Type = super::TernTracer;
        type ParentType = gst::Tracer;
    }

    impl ObjectImpl for TernTracer {
        fn constructed(&self) {
            self.parent_constructed();
            self.register_hook(TracerHook::BinAddPost);
            self.register_hook(TracerHook::PadChainPre);
            self.register_hook(TracerHook::PadChainListPre);
            self.register_hook(TracerHook::PadPushPre);
            self.register_hook(TracerHook::ElementPostMessagePre);
        }
    }
    impl GstObjectImpl for TernTracer {}

    impl TracerImpl for TernTracer {
        fn bin_add_post(&self, _ts: u64, bin: &gst::Bin, element: &gst::Element, success: bool) {
            if !success {
                return;
            }
            // A bin may arrive already populated (e.g. a sink bin built before the tracer was
            // installed in a content process), so register the leaf sinks inside it too.
            if let Some(inner) = element.downcast_ref::<gst::Bin>() {
                let mut s = state().lock().unwrap();
                for child in inner.iterate_recurse().into_iter().flatten() {
                    let klass = child.element_class().metadata(gst::ELEMENT_METADATA_KLASS).unwrap_or_default();
                    if klass.contains("Sink") && !child.is::<gst::Bin>() && child.num_src_pads() == 0 {
                        for pad in child.sink_pads() {
                            s.pads.entry(pad.as_ptr() as usize).or_insert((String::new(), PadRole::OtherSink));
                        }
                    }
                }
            }
            // Elements built with g_object_new (not a factory) have no factory, so read the
            // klass from the element class and fall back to the GType name.
            let klass = element.element_class().metadata(gst::ELEMENT_METADATA_KLASS).unwrap_or_default().to_string();
            let fname = element.factory().map(|f| f.name().to_string()).unwrap_or_else(|| element.type_().name().to_lowercase());
            // Leaf sinks are registered even inside not-yet-named sub-bins (playsink's vbin);
            // their pipeline is resolved when buffers flow.
            if klass.contains("Sink") && !element.is::<gst::Bin>() && element.num_src_pads() == 0 {
                if std::env::var_os("TERN_MEDIA_DEBUG").is_some() {
                    eprintln!("tern-media[{}]: sink {fname} klass={klass} added to {:?}", std::process::id(), crate::object_name(bin));
                }
                let mut s = state().lock().unwrap();
                for pad in element.sink_pads() {
                    s.pads.insert(pad.as_ptr() as usize, (String::new(), PadRole::OtherSink));
                }
                return;
            }
            let Some(pipeline) = root_name(bin) else { return };
            let Some(element_name) = crate::object_name(element) else { return };
            let mut s = state().lock().unwrap();
            let entry = s.pipelines.entry(pipeline.clone()).or_insert_with(|| PipelineStats {
                pipeline: pipeline.clone(),
                created: Some(Instant::now()),
                ..Default::default()
            });
            if klass.contains("Decoder") {
                let index = entry.decoders.len();
                entry.decoders.push(DecoderInfo {
                    element: element_name,
                    hardware: crate::is_verified_hw(&fname, &klass),
                    family: family_of(&fname).to_owned(),
                    factory: fname,
                    klass,
                    output_caps: String::new(),
                    frames_out: 0,
                });
                for pad in element.src_pads() {
                    s.pads.insert(pad.as_ptr() as usize, (pipeline.clone(), PadRole::DecoderSrc(index)));
                }
                // Decoders may add src pads later (e.g. after caps negotiation).
                let pipeline2 = pipeline.clone();
                element.connect_pad_added(move |_, pad| {
                    if pad.direction() == gst::PadDirection::Src {
                        state()
                            .lock()
                            .unwrap()
                            .pads
                            .insert(pad.as_ptr() as usize, (pipeline2.clone(), PadRole::DecoderSrc(index)));
                    }
                });
            }
        }

        fn pad_push_pre(&self, _ts: u64, pad: &gst::Pad, _buffer: &gst::Buffer) {
            let key = pad.as_ptr() as usize;
            let mut s = state().lock().unwrap();
            let Some((pipeline, PadRole::DecoderSrc(i))) = s.pads.get(&key).cloned() else { return };
            if let Some(d) = s.pipelines.get_mut(&pipeline).and_then(|p| p.decoders.get_mut(i)) {
                d.frames_out += 1;
                if d.output_caps.is_empty() {
                    if let Some(caps) = pad.current_caps() {
                        d.output_caps = caps.to_string();
                    }
                }
            }
        }

        // Some elements (e.g. GStreamer GL ones) push buffer lists, which skip the per-buffer hook.
        fn pad_chain_list_pre(&self, ts: u64, pad: &gst::Pad, list: &gst::BufferList) {
            for buffer in list.iter_owned() {
                self.pad_chain_pre(ts, pad, &buffer);
            }
        }

        fn pad_chain_pre(&self, _ts: u64, pad: &gst::Pad, buffer: &gst::Buffer) {
            let key = pad.as_ptr() as usize;
            let role = state().lock().unwrap().pads.get(&key).cloned();
            let Some((pipeline, role)) = role else { return };
            let pipeline = if pipeline.is_empty() { root_name(pad).unwrap_or_default() } else { pipeline };
            if role == PadRole::OtherSink {
                // Classify the sink once we know what it receives.
                let is_video = pad.current_caps().is_some_and(|c| c.to_string().starts_with("video/"));
                let mut s = state().lock().unwrap();
                if is_video {
                    s.pads.insert(key, (pipeline.clone(), PadRole::VideoSink));
                    if let Some(p) = s.pipelines.get_mut(&pipeline) {
                        p.video_caps_at_sink = pad.current_caps().map(|c| c.to_string()).unwrap_or_default();
                    }
                } else {
                    s.pads.remove(&key);
                    return;
                }
            } else if role != PadRole::VideoSink {
                return;
            }
            // Lateness: how far behind the pipeline clock this frame arrived at the sink.
            let lateness_ms = pad.parent_element().and_then(|sink| {
                let now = sink.current_running_time()?;
                let seg = pad.sticky_event::<gst::event::Segment>(0)?;
                let seg = seg.segment().downcast_ref::<gst::ClockTime>()?.clone();
                let pts = buffer.pts()?;
                let rt = seg.to_running_time(pts)?;
                Some((now.nseconds() as f64 - rt.nseconds() as f64) / 1e6)
            });
            let frame_ms = buffer.duration().map(|d| d.nseconds() as f64 / 1e6).unwrap_or(16.7);
            let mut s = state().lock().unwrap();
            let p = s.pipelines.entry(pipeline.clone()).or_insert_with(|| PipelineStats {
                pipeline: pipeline.clone(),
                created: Some(Instant::now()),
                ..Default::default()
            });
            if *p.video_sink_pad.get_or_insert(key) != key {
                return;
            }
            {
                record_frame(p);
                // Ignore discontinuities (loop, seek, new segment) which show up as huge values.
                if let Some(l) = lateness_ms.filter(|l| (0.0..1000.0).contains(l)) {
                    if l > frame_ms {
                        p.late_frames += 1;
                    }
                    if l > p.max_lateness_ms {
                        p.max_lateness_ms = l;
                    }
                }
            }
        }

        fn element_post_message_pre(&self, _ts: u64, element: &gst::Element, message: &gst::Message) {
            use gst::MessageView;
            let interesting = matches!(
                message.view(),
                MessageView::Qos(_) | MessageView::Buffering(_) | MessageView::Error(_) | MessageView::Warning(_)
            );
            if !interesting {
                return;
            }
            let Some(pipeline) = root_name(element) else { return };
            let element_name = crate::object_name(element).unwrap_or_default();
            let mut s = state().lock().unwrap();
            let Some(p) = s.pipelines.get_mut(&pipeline) else { return };
            match message.view() {
                MessageView::Qos(q) => {
                    let (processed, dropped) = q.stats();
                    p.qos_processed = p.qos_processed.max(processed.value() as u64);
                    p.qos_dropped = p.qos_dropped.max(dropped.value() as u64);
                },
                MessageView::Buffering(b) => record_buffering(p, b.percent()),
                MessageView::Error(e) => p.errors.push(format!("{element_name}: {}", e.error())),
                MessageView::Warning(w) => {
                    if p.warnings.len() < 20 {
                        p.warnings.push(format!("{element_name}: {}", w.error()));
                    }
                },
                _ => {},
            }
        }
    }
}

glib::wrapper! {
    pub struct TernTracer(ObjectSubclass<imp::TernTracer>) @extends gst::Tracer, gst::Object;
}

/// Install the tracer for this process. Call after GStreamer is initialised (Servo initialises
/// it while building `Servo`). Safe to call more than once.
pub fn install() -> bool {
    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *INSTALLED.get_or_init(|| {
        if gst::init().is_err() {
            return false;
        }
        let tracer = glib::Object::new::<TernTracer>();
        // The tracing subsystem keeps hooks registered for the life of the process.
        std::mem::forget(tracer);
        true
    })
}
