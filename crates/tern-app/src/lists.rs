//! Background filter-list maintenance: download stale lists and compile a new engine off
//! the main thread, then hand the result back through the event loop.

use std::time::Duration;

use tern_shield::{ListSource, RebuildJob};
use winit::event_loop::EventLoopProxy;

use crate::app::AppEvent;

/// Lists older than this are refreshed at startup.
pub const MAX_LIST_AGE: Duration = Duration::from_secs(4 * 24 * 3600);

pub fn spawn_download(proxy: EventLoopProxy<AppEvent>, lists: Vec<&'static ListSource>) {
    if lists.is_empty() {
        return;
    }
    std::thread::Builder::new()
        .name("tern-lists".into())
        .spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .user_agent("Tern-Browser-ListUpdater/0.1")
                .build()
                .into();
            let mut results = Vec::new();
            for list in lists {
                let outcome = agent
                    .get(list.url)
                    .call()
                    .and_then(|mut r| r.body_mut().with_config().limit(16 * 1024 * 1024).read_to_string());
                match outcome {
                    Ok(text) if looks_like_filter_list(&text) => results.push((list.id, Ok(text))),
                    Ok(_) => results.push((list.id, Err("response was not a filter list".to_owned()))),
                    Err(e) => results.push((list.id, Err(e.to_string()))),
                }
            }
            let _ = proxy.send_event(AppEvent::ListsDownloaded(results));
        })
        .expect("spawn list thread");
}

pub fn spawn_rebuild(proxy: EventLoopProxy<AppEvent>, job: RebuildJob) {
    std::thread::Builder::new()
        .name("tern-engine".into())
        .spawn(move || {
            let built = job.run();
            let _ = proxy.send_event(AppEvent::EngineBuilt(Box::new(built)));
        })
        .expect("spawn engine thread");
}

fn looks_like_filter_list(text: &str) -> bool {
    let head = text.trim_start();
    !head.starts_with("<!") && !head.to_ascii_lowercase().starts_with("<html") && text.lines().count() > 3
}
