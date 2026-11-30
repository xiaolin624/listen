//! The protection check's CLI must start with exactly the whitelisted
//! environment, never with whatever proxy variables the app inherited (#57).
//!
//! This spawns a real child process, so it is an integration target rather than a
//! lib test: `cargo test` runs test binaries one after another, which keeps this
//! spawn away from the load-sensitive in-process timing tests in the lib target.
#![cfg(windows)]
use listen::cloud::child_environment;
use std::process::{Command, Stdio};

/// The parent lookup injects the proxy variables this machine really carries, so
/// a leak into the child would show up instead of being masked by a clean runner.
fn parent(key: &str) -> Option<String> {
    if key.eq_ignore_ascii_case("HTTP_PROXY")
        || key.eq_ignore_ascii_case("HTTPS_PROXY")
        || key.eq_ignore_ascii_case("ALL_PROXY")
    {
        return Some("http://127.0.0.1:7897".to_owned());
    }
    std::env::var(key).ok()
}

#[test]
fn the_real_child_process_starts_without_any_proxy_variable() {
    let output = Command::new("cmd.exe")
        .args(["/d", "/s", "/c", "set"])
        .env_clear()
        .envs(child_environment(parent))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .expect("a real child process must start");
    let printed = String::from_utf8_lossy(&output.stdout);
    for line in printed.lines() {
        let name = line.split('=').next().unwrap_or_default();
        assert!(
            !name.eq_ignore_ascii_case("HTTP_PROXY")
                && !name.eq_ignore_ascii_case("HTTPS_PROXY")
                && !name.eq_ignore_ascii_case("ALL_PROXY"),
            "the real child process inherited {line}"
        );
    }
    let no_proxy = printed
        .lines()
        .find(|line| line.to_ascii_uppercase().starts_with("NO_PROXY="))
        .expect("the child sees NO_PROXY");
    assert!(no_proxy.contains("aliyun.com"), "{no_proxy}");
    assert!(
        printed.lines().any(|line| line.starts_with("USERPROFILE=")),
        "the CLI's login lives in %USERPROFILE%\\.bailian"
    );
}
