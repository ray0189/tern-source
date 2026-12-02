//! Confine a child process with the real content-process policy and check, from inside, that
//! the things it must not do fail and the things it needs still work.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::path::PathBuf;
use std::process::Command;

const CHILD: &str = "TERN_SANDBOX_PROBE_CHILD";

#[test]
fn content_process_policy_blocks_escapes() {
    if std::env::var_os(CHILD).is_some() {
        return child();
    }
    let home = tempfile::tempdir().unwrap();
    let relay = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let secret = home.path().join("cookies.sqlite");
    std::fs::write(&secret, b"secret").unwrap();

    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "content_process_policy_blocks_escapes", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("PROBE_SECRET", &secret)
        .env("PROBE_RELAY", relay.path())
        .env("PROBE_ELSEWHERE", elsewhere.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    println!("{text}");
    assert!(out.status.success(), "child failed:\n{text}");
    assert!(text.contains("PROBE-DONE"), "{text}");
    assert!(!text.contains("PROBE-FAIL"), "{text}");
    assert!(!elsewhere.path().join("tern-sandbox-probe").exists());
}

fn child() {
    let env = |k| PathBuf::from(std::env::var_os(k).unwrap());
    let relay = env("PROBE_RELAY");
    let report = tern_sandbox::apply(&tern_sandbox::Policy::content_process(Some(&relay))).expect("apply");
    println!("sandbox: {}", report.summary());
    assert!(report.is_confined());
    let results = tern_sandbox::probe(&env("PROBE_SECRET"), &relay, &env("PROBE_ELSEWHERE"));
    for r in &results {
        let ok = r.blocked == r.should_block;
        // Landlock-dependent checks are only enforced when the kernel has Landlock.
        let landlock_only = r.name.contains("outside policy");
        let tag = if ok || (landlock_only && !report.seatbelt && report.landlock_abi == 0) { "PROBE-OK" } else { "PROBE-FAIL" };
        println!("{tag} {} (blocked={} expected={}) {}", r.name, r.blocked, r.should_block, r.detail);
    }
    println!("PROBE-DONE");
}
