//! The protection check's CLI must start with exactly the whitelisted
//! environment, never with whatever proxy variables the app inherited (#57).
//!
//! This spawns a real child process, so it is an integration target rather than a
//! lib test: `cargo test` runs test binaries one after another, which keeps this
//! spawn away from the load-sensitive in-process timing tests in the lib target.
#![cfg(windows)]
use listen::cloud::{child_environment, query_with};
use std::{
    fs,
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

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

#[test]
fn the_real_child_process_disables_the_cli_self_update() {
    // #59: the spawned process must receive the npm offline switches and the
    // CLI's own self-update switch, not just the pure function's return value.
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
    for (key, expected) in [
        ("npm_config_offline", "true"),
        ("npm_config_audit", "false"),
        ("npm_config_fund", "false"),
        ("npm_config_update_notifier", "false"),
        ("NO_UPDATE_NOTIFIER", "1"),
    ] {
        let line = printed
            .lines()
            .find(|line| {
                line.split('=')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case(key))
            })
            .unwrap_or_else(|| panic!("the child is missing {key}"));
        assert_eq!(
            line.split_once('=').map(|(_, value)| value),
            Some(expected),
            "{line}"
        );
    }
}

#[test]
fn a_cli_that_tries_to_self_update_still_answers_within_the_deadline() {
    // #59 reproduction: the CLI really invokes `npm install -g`, which took
    // 56.7 s online on this machine, so a real self-update used to be killed at
    // the 12 s QUERY_DEADLINE. The fake npm honors the offline switch: it returns
    // at once when the switch is set and otherwise blocks past the deadline. The
    // fake CLI calls it unconditionally, so the worst case is covered even for a
    // CLI version that ignores NO_UPDATE_NOTIFIER.
    //
    // This lives in an integration target (not the lib) for the same reason as
    // the #57 child-process test: `cargo test` runs test binaries one after
    // another, keeping process creation away from the load-sensitive in-process
    // timing tests.
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "listen-59-self-update-{}-{unique}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("a scratch directory can be created");
    fs::write(
        dir.join("npm.cmd"),
        "@echo off\r\n\
         if \"%npm_config_offline%\"==\"true\" goto offline\r\n\
         goto hang\r\n\
         :offline\r\n\
         echo ran>\"%~dp0npm-ran.txt\"\r\n\
         exit /b 0\r\n\
         :hang\r\n\
         ping -n 31 127.0.0.1 >nul\r\n\
         exit /b 1\r\n",
    )
    .expect("the fake npm can be written");
    fs::write(
        dir.join("bl.cmd"),
        "@echo off\r\n\
         call \"%~dp0npm.cmd\" install -g bailian-cli@latest\r\n\
         echo [{\"workspaceId\":\"w\",\"default\":true}]\r\n",
    )
    .expect("the fake CLI can be written");
    let parent_path = std::env::var("PATH").unwrap_or_default();
    let child_path = format!("{};{parent_path}", dir.display());
    let started = Instant::now();
    let bytes = query_with("bl.cmd", &["workspace", "list"], |key| {
        if key.eq_ignore_ascii_case("PATH") {
            Some(child_path.clone())
        } else if key.eq_ignore_ascii_case("SystemRoot") {
            std::env::var("SystemRoot").ok()
        } else {
            None
        }
    })
    .expect("a self-updating CLI must still answer the read-only query");
    assert!(
        started.elapsed() < Duration::from_secs(12),
        "the query was killed at the deadline after {:?}",
        started.elapsed()
    );
    assert!(
        dir.join("npm-ran.txt").is_file(),
        "the fake self-update must really run for this reproduction to count"
    );
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).expect("the answer is JSON");
    assert_eq!(parsed[0]["workspaceId"], "w");
    let _ = fs::remove_dir_all(&dir);
}
