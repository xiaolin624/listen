//! Live, read-only checks using the existing logged-in CLI. This never changes
//! protection, reads a key, starts a model task or accepts a local verified flag.
use super::{AliSettings, CloudError, FreeOnlyPolicy};
use serde_json::Value;
use std::{
    io::Read,
    os::windows::{io::AsRawHandle, process::CommandExt},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_NO_MORE_FILES, HANDLE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject, TerminateJobObject,
            },
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, GetProcessIdOfThread, OpenThread, ResumeThread,
                THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
            },
        },
    },
    core::PCWSTR,
};

const MAX_OUTPUT: u64 = 64 * 1024;
const QUERY_DEADLINE: Duration = Duration::from_secs(12);

/// The subprocess is an external dependency; fixtures replace only its outputs.
pub trait FreeOnlyStatusSource: Send + Sync {
    fn checked_at(&self) -> Result<SystemTime, CloudError> {
        Ok(SystemTime::now())
    }
    fn workspaces(&self) -> Result<Vec<u8>, CloudError>;
    /// Queried for the exact model the task will use (#56), never a fixed one.
    fn quota(&self, model: &str) -> Result<Vec<u8>, CloudError>;
}
pub(super) struct CliStatusSource;
impl FreeOnlyStatusSource for CliStatusSource {
    fn workspaces(&self) -> Result<Vec<u8>, CloudError> {
        query(&["workspace", "list"])
    }
    fn quota(&self, model: &str) -> Result<Vec<u8>, CloudError> {
        query(&["usage", "free", "--model", model])
    }
}

pub(super) fn verify(
    source: &dyn FreeOnlyStatusSource,
    settings: &AliSettings,
) -> Result<FreeOnlyPolicy, CloudError> {
    settings.validate()?;
    let workspaces = source.workspaces()?;
    let workspaces = parse(&workspaces)?;
    let entries = workspaces
        .as_array()
        .ok_or(CloudError::ProtectionUnavailable)?;
    let mut matching = 0;
    let mut defaults = 0;
    for entry in entries {
        let id = entry["workspaceId"]
            .as_str()
            .ok_or(CloudError::ProtectionUnavailable)?;
        let is_default = entry["default"]
            .as_bool()
            .ok_or(CloudError::ProtectionUnavailable)?;
        matching += usize::from(id == settings.workspace_id);
        defaults += usize::from(is_default);
        if is_default && id != settings.workspace_id {
            return Err(CloudError::ProtectionUnavailable);
        }
    }
    if matching != 1 || defaults != 1 {
        return Err(CloudError::ProtectionUnavailable);
    }
    let quota = single_record(source.quota(&settings.model)?)?;
    let now = source
        .checked_at()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CloudError::ProtectionUnavailable)?
        .as_secs();
    let expires = quota["expires"]
        .as_str()
        .and_then(date)
        .ok_or(CloudError::ProtectionUnavailable)?;
    let remaining = quota["remaining"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or(CloudError::ProtectionUnavailable)?;
    let total = quota["total"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or(CloudError::ProtectionUnavailable)?;
    if quota["model"].as_str() != Some(settings.model.as_str())
        || quota["type"].as_str() != Some("Audio")
        || quota["autoStop"].as_bool() != Some(true)
        || remaining > total
        // CLI exposes a date, not an expiry instant. Keep at least two Beijing
        // dates for the 1 GiB capture allowance and its bounded finalization.
        || expires <= beijing_date(now.checked_add(86400).ok_or(CloudError::ProtectionUnavailable)?)?
    {
        return Err(CloudError::ProtectionUnavailable);
    }
    Ok(FreeOnlyPolicy {
        model: settings.model.clone(),
        region: settings.region.clone(),
        evidence: "Live Beijing domestic CLI: unique matching default workspace; positive unexpired exact-model quota; autoStop=true. The actual key is authenticated by the selected workspace-exclusive WSS host before run-task. https://help.aliyun.com/zh/model-studio/new-free-quota/ ; https://help.aliyun.com/zh/model-studio/base-url ; https://help.aliyun.com/zh/model-studio/qwen-asr-message-websocket-api".into(),
        verified_on: format!("live read at Unix {now}"),
    })
}
fn parse(bytes: &[u8]) -> Result<Value, CloudError> {
    if bytes.len() as u64 > MAX_OUTPUT {
        return Err(CloudError::ProtectionUnavailable);
    }
    first_json(bytes)
}
/// The installed CLI prints a one-element array for a single-model free quota.
/// Accept that real shape (and a bare object for compatibility), but never pick
/// among several records: an ambiguous answer must not authorize an upload.
fn single_record(bytes: Vec<u8>) -> Result<Value, CloudError> {
    match parse(&bytes)? {
        Value::Array(mut items) if items.len() == 1 => {
            items.pop().ok_or(CloudError::ProtectionUnavailable)
        }
        Value::Array(_) => Err(CloudError::ProtectionUnavailable),
        record => Ok(record),
    }
}
fn leap(year: u32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}
fn month_days(year: u32, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if leap(year) { 29 } else { 28 }),
        _ => None,
    }
}
fn date(text: &str) -> Option<(u32, u32, u32)> {
    let bytes = text.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        return None;
    }
    let year = text[..4].parse().ok()?;
    let month = text[5..7].parse().ok()?;
    let day = text[8..].parse().ok()?;
    (year >= 1970 && day > 0 && day <= month_days(year, month)?).then_some((year, month, day))
}
fn beijing_date(seconds: u64) -> Result<(u32, u32, u32), CloudError> {
    let mut days = seconds
        .checked_add(8 * 3600)
        .ok_or(CloudError::ProtectionUnavailable)?
        / 86400;
    let mut year = 1970;
    while year < 9999 {
        let count = if leap(year) { 366 } else { 365 };
        if days < count {
            break;
        }
        days -= count;
        year += 1;
    }
    let mut month = 1;
    while month <= 12 {
        let count = u64::from(month_days(year, month).ok_or(CloudError::ProtectionUnavailable)?);
        if days < count {
            return Ok((year, month, days as u32 + 1));
        }
        days -= count;
        month += 1;
    }
    Err(CloudError::ProtectionUnavailable)
}

/// Alibaba service hosts that the CLI must reach directly. They are appended to
/// the inherited `NO_PROXY` so a leftover local proxy that no longer runs cannot
/// block the protection check (#57). The model path already goes direct (WinHTTP,
/// system proxy off on the reported machine), so the check uses the same path.
const ALI_NO_PROXY: [&str; 6] = [
    "aliyuncs.com",
    ".aliyuncs.com",
    "alibabacloud.com",
    ".alibabacloud.com",
    "aliyun.com",
    ".aliyun.com",
];

/// The `NO_PROXY` value handed to the CLI: the inherited entries are kept in
/// order, the Alibaba hosts are appended, and no entry is listed twice. Entries
/// are compared without case because `NO_PROXY` host matching is case-insensitive.
/// Nothing is removed, so a proxy that is genuinely needed keeps working.
fn merged_no_proxy(inherited: Option<&str>) -> String {
    let mut entries: Vec<&str> = Vec::new();
    for entry in inherited.unwrap_or_default().split(',') {
        let entry = entry.trim();
        if !entry.is_empty() && !entries.iter().any(|kept| kept.eq_ignore_ascii_case(entry)) {
            entries.push(entry);
        }
    }
    for host in ALI_NO_PROXY {
        if !entries.iter().any(|kept| kept.eq_ignore_ascii_case(host)) {
            entries.push(host);
        }
    }
    entries.join(",")
}

/// CLI failures that mean the request never reached Alibaba. The CLI is Node +
/// undici, so a dead local proxy surfaces as one of these codes.
const CONNECTION_FAILURES: [&str; 5] = [
    "ECONNREFUSED",
    "ETIMEDOUT",
    "ENOTFOUND",
    "EHOSTUNREACH",
    "ECONNRESET",
];

/// Why a failed CLI invocation failed, judged only from its stderr. The two
/// classes need different repairs, so they must not share one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliFailure {
    /// No connection was made at all: a local proxy or the network is the cause.
    Network,
    /// Anything else, including a service answer about quota or protection.
    Protection,
}

fn classify_cli_failure(stderr: &str) -> CliFailure {
    let upper = stderr.to_ascii_uppercase();
    if CONNECTION_FAILURES.iter().any(|code| upper.contains(*code)) {
        CliFailure::Network
    } else {
        CliFailure::Protection
    }
}

/// Turn a failed CLI invocation into the user-visible error. A connection code on
/// stderr means nothing was sent to Alibaba, so naming quota or protection would
/// send the user to the wrong repair.
fn cli_failure(stderr: &[u8]) -> CloudError {
    let stderr = String::from_utf8_lossy(stderr);
    match classify_cli_failure(&stderr) {
        CliFailure::Network => CloudError::CliNetwork,
        CliFailure::Protection => CloudError::ProtectionUnavailable,
    }
}

/// Parent variables the CLI genuinely needs: a shell to run `bl.cmd`, node's
/// home (the CLI keeps its login in `%USERPROFILE%\.bailian`), and its temp
/// directory. Nothing else is inherited, so no proxy variable can leak in.
const INHERITED_CHILD_KEYS: [&str; 10] = [
    "PATH",
    "SystemRoot",
    "PATHEXT",
    "ComSpec",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOME",
    "APPDATA",
    "LOCALAPPDATA",
];

/// #59: the CLI checks npm for a newer version at most once a day and, when it
/// finds one, runs `npm install -g` inside the read-only query. That install took
/// ~57 s on this machine, far past `QUERY_DEADLINE`. `npm_config_offline` keeps
/// npm off the network (a warm cache resolves in ~2.2 s, a cold cache fails at
/// once instead of hanging); audit, fund and the update notifier remove npm's
/// other network round trips. `NO_UPDATE_NOTIFIER=1` is the CLI's own switch
/// (2.20.0 skips the whole check), so the query never reaches npm at all; the
/// npm switches remain for a CLI version that ignores that switch.
const SELF_UPDATE_GUARD: [(&str, &str); 5] = [
    ("npm_config_offline", "true"),
    ("npm_config_audit", "false"),
    ("npm_config_fund", "false"),
    ("npm_config_update_notifier", "false"),
    ("NO_UPDATE_NOTIFIER", "1"),
];

/// Pure: the complete environment for the CLI. `parent` is the case-insensitive
/// lookup the caller provides (on Windows `std::env::var` already is one).
///
/// Proxy variables are deliberately absent rather than inherited: the model path
/// itself is direct (WinHTTP, system proxy off on the reported machine), a
/// leftover local proxy must not block a read-only check (#57), and duplicate
/// `HTTP_PROXY`/`http_proxy` keys are avoided entirely. A machine that really
/// needs a proxy then reports the network failure it has, instead of a quota lie.
pub fn child_environment(parent: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let mut environment: Vec<(String, String)> = INHERITED_CHILD_KEYS
        .iter()
        .filter_map(|key| parent(key).map(|value| ((*key).to_owned(), value)))
        .collect();
    let inherited_no_proxy = parent("NO_PROXY");
    let no_proxy = merged_no_proxy(inherited_no_proxy.as_deref());
    environment.push(("NO_PROXY".to_owned(), no_proxy.clone()));
    environment.push(("no_proxy".to_owned(), no_proxy));
    environment.push(("BAILIAN_CALLER_TYPE".to_owned(), "script".to_owned()));
    environment.push(("BAILIAN_CALLER_NAME".to_owned(), "codex".to_owned()));
    environment.push(("NO_COLOR".to_owned(), "1".to_owned()));
    for (key, value) in SELF_UPDATE_GUARD {
        environment.push((key.to_owned(), value.to_owned()));
    }
    environment
}

/// The first JSON value in `bytes`, ignoring anything after it. The CLI prints
/// one value and may append a second, non-fatal one (for example a self-update
/// warning); only the first value is the answer.
fn first_json(bytes: &[u8]) -> Result<Value, CloudError> {
    serde_json::Deserializer::from_slice(bytes)
        .into_iter::<Value>()
        .next()
        .ok_or(CloudError::ProtectionUnavailable)?
        .map_err(|_| CloudError::ProtectionUnavailable)
}

fn query(arguments: &[&str]) -> Result<Vec<u8>, CloudError> {
    query_with("bl.cmd", arguments, |key| std::env::var(key).ok())
}

/// The injectable form of `query`: `program` is the CLI command and `parent` is
/// the environment lookup. The integration test uses it to run the real
/// spawn/Job/deadline path with a fake CLI that tries to self-update (#59).
pub fn query_with(
    program: &str,
    arguments: &[&str],
    parent: impl Fn(&str) -> Option<String>,
) -> Result<Vec<u8>, CloudError> {
    // #57: the CLI must not inherit the parent environment. A leftover local
    // proxy (and the duplicate `HTTP_PROXY`/`http_proxy` keys this machine
    // carries) turned every check into a connection failure, while the model path
    // itself is direct (WinHTTP, system proxy off). Only what the CLI needs is
    // passed, so the read-only check uses the same network path as the model.
    let environment = child_environment(parent);
    let mut child = Command::new("cmd.exe")
        .args(["/d", "/s", "/c", program])
        .args(arguments)
        .args([
            "--console-region",
            "cn-beijing",
            "--console-site",
            "domestic",
            "--output",
            "json",
            "--timeout",
            "10",
        ])
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // No CLI code can spawn an unowned descendant before Job assignment.
        .creation_flags(CREATE_NO_WINDOW.0 | CREATE_SUSPENDED.0)
        .spawn()
        .map_err(|_| CloudError::ProtectionUnavailable)?;
    let job = match QueryJob::new(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill();
            let _ = child.try_wait();
            return Err(error);
        }
    };
    if let Err(error) = resume_query(&child) {
        drop(job);
        let _ = child.kill();
        let _ = child.try_wait();
        return Err(error);
    }
    let output = child
        .stdout
        .take()
        .ok_or(CloudError::ProtectionUnavailable)?;
    let error_output = child
        .stderr
        .take()
        .ok_or(CloudError::ProtectionUnavailable)?;
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
            .map_err(|_| CloudError::ProtectionUnavailable);
        let _ = send.send(result);
    });
    // Read the other pipe concurrently too: the CLI writes its error there, and an
    // unread pipe could block the very command whose failure we must classify.
    let (send_error, receive_error) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = error_output
            .take(MAX_OUTPUT + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
            .map_err(|_| CloudError::ProtectionUnavailable);
        let _ = send_error.send(result);
    });
    let started = Instant::now();
    let result = (|| {
        let mut output = None;
        loop {
            if let Ok(bytes) = receive.try_recv() {
                let bytes = bytes?;
                if bytes.len() as u64 > MAX_OUTPUT {
                    return Err(CloudError::ProtectionUnavailable);
                }
                output = Some(bytes);
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|_| CloudError::ProtectionUnavailable)?
            {
                if !status.success() {
                    // The command has exited. Terminate any remaining descendants
                    // before waiting for pipe EOF; then the CLI's own stderr says
                    // whether it ever reached Alibaba (#57).
                    unsafe {
                        let _ = TerminateJobObject(job.0, 1);
                    }
                    let stderr = match receive_error.recv_timeout(Duration::from_millis(250)) {
                        Ok(Ok(bytes)) => bytes,
                        _ => Vec::new(),
                    };
                    return Err(cli_failure(&stderr));
                }
                // The command has exited. Terminate any remaining descendants
                // before waiting for pipe EOF; they may still own inherited
                // stdout handles even though the shell returned successfully.
                unsafe {
                    let _ = TerminateJobObject(job.0, 1);
                }
                let bytes = match output {
                    Some(bytes) => bytes,
                    None => receive
                        .recv_timeout(Duration::from_millis(250))
                        .map_err(|_| CloudError::ProtectionUnavailable)??,
                };
                if bytes.len() as u64 > MAX_OUTPUT {
                    return Err(CloudError::ProtectionUnavailable);
                }
                return Ok(bytes);
            }
            if started.elapsed() >= QUERY_DEADLINE {
                // A hung CLI may have already written a connection error; kill the
                // tree so the error pipe reaches EOF, then classify what it said.
                unsafe {
                    let _ = TerminateJobObject(job.0, 1);
                }
                let stderr = match receive_error.recv_timeout(Duration::from_millis(250)) {
                    Ok(Ok(bytes)) => bytes,
                    _ => Vec::new(),
                };
                return Err(cli_failure(&stderr));
            }
            thread::sleep(Duration::from_millis(10));
        }
    })();
    drop(job); // Kill the command tree on every exit, including timeout/overflow.
    let _ = child.try_wait();
    result
}
struct QueryJob(HANDLE);
struct QueryHandle(HANDLE);
impl Drop for QueryHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn resume_query(child: &Child) -> Result<(), CloudError> {
    let snapshot = QueryHandle(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }
            .map_err(|_| CloudError::ProtectionUnavailable)?,
    );
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    unsafe { Thread32First(snapshot.0, &mut entry) }
        .map_err(|_| CloudError::ProtectionUnavailable)?;
    let mut primary = None;
    loop {
        if entry.th32OwnerProcessID == child.id() {
            if primary.replace(entry.th32ThreadID).is_some() {
                // A new suspended command must have exactly one main thread.
                return Err(CloudError::ProtectionUnavailable);
            }
        }
        match unsafe { Thread32Next(snapshot.0, &mut entry) } {
            Ok(()) => (),
            Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => break,
            Err(_) => return Err(CloudError::ProtectionUnavailable),
        }
    }
    let thread = QueryHandle(
        unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
                false,
                primary.ok_or(CloudError::ProtectionUnavailable)?,
            )
        }
        .map_err(|_| CloudError::ProtectionUnavailable)?,
    );
    // Verify ownership again after opening the enumerated thread ID. Never
    // resume an ambiguous/reused thread, or run before the Job is assigned.
    if unsafe { GetProcessIdOfThread(thread.0) } != child.id()
        || unsafe { ResumeThread(thread.0) } != 1
    {
        return Err(CloudError::ProtectionUnavailable);
    }
    Ok(())
}
impl QueryJob {
    fn new(child: &Child) -> Result<Self, CloudError> {
        let job = Self(
            unsafe { CreateJobObjectW(None, PCWSTR::null()) }
                .map_err(|_| CloudError::ProtectionUnavailable)?,
        );
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
            .map_err(|_| CloudError::ProtectionUnavailable)?;
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))
                .map_err(|_| CloudError::ProtectionUnavailable)?;
        }
        Ok(job)
    }
}
impl Drop for QueryJob {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const ALI_HOSTS: &str =
        "aliyuncs.com,.aliyuncs.com,alibabacloud.com,.alibabacloud.com,aliyun.com,.aliyun.com";

    #[test]
    fn a_missing_no_proxy_gets_only_the_alibaba_hosts() {
        assert_eq!(merged_no_proxy(None), ALI_HOSTS);
        // An inherited blank value is the same as no value: the CLI must never
        // receive an empty NO_PROXY entry.
        assert_eq!(merged_no_proxy(Some("")), ALI_HOSTS);
        assert_eq!(merged_no_proxy(Some(" , ,")), ALI_HOSTS);
    }

    #[test]
    fn an_inherited_no_proxy_keeps_its_entries_and_gains_the_alibaba_hosts() {
        assert_eq!(
            merged_no_proxy(Some(" localhost ,127.0.0.1,api.deepseek.com ")),
            format!("localhost,127.0.0.1,api.deepseek.com,{ALI_HOSTS}")
        );
    }

    #[test]
    fn alibaba_hosts_already_present_are_not_duplicated() {
        // The machine already carries these two forms; only the remaining four
        // Alibaba entries may be appended.
        assert_eq!(
            merged_no_proxy(Some("localhost,aliyuncs.com,.aliyuncs.com")),
            "localhost,aliyuncs.com,.aliyuncs.com,alibabacloud.com,.alibabacloud.com,aliyun.com,.aliyun.com"
        );
        // Host matching is case-insensitive, so an upper-case entry already
        // covers the lower-case host. The dot form is a separate entry and is
        // still appended.
        assert_eq!(
            merged_no_proxy(Some("ALIYUNCS.COM")),
            "ALIYUNCS.COM,.aliyuncs.com,alibabacloud.com,.alibabacloud.com,aliyun.com,.aliyun.com"
        );
    }

    #[test]
    fn a_connection_layer_cli_failure_is_classified_as_unreachable() {
        for code in CONNECTION_FAILURES {
            // The shape the installed CLI really prints on stderr when the
            // leftover local proxy refuses the connection.
            let stderr = format!(
                "(node:1) [UNDICI-EHPA] Warning: EnvHttpProxyAgent is experimental\n\
                 {{\"error\":{{\"code\":6,\"message\":\"Network request failed: {code}: connect {code} 127.0.0.1:7897\"}}}}"
            );
            assert_eq!(
                classify_cli_failure(&stderr),
                CliFailure::Network,
                "the CLI never connected: {code}"
            );
        }
    }

    #[test]
    fn a_service_answer_is_not_classified_as_a_network_failure() {
        // The CLI reached Alibaba and something about the account/quota/protection
        // was refused, or the CLI failed locally for another reason: retrying the
        // network would not help, so the protection wording keeps applying.
        for stderr in [
            "",
            "Blade: command not found",
            "{\"error\":{\"code\":3,\"message\":\"invalid model\"}}",
            "{\"error\":{\"message\":\"free quota exhausted for this workspace\"}}",
        ] {
            assert_eq!(
                classify_cli_failure(stderr),
                CliFailure::Protection,
                "{stderr}"
            );
        }
    }

    #[test]
    fn the_error_code_case_does_not_change_the_classification() {
        assert_eq!(
            classify_cli_failure("connect econnrefused 127.0.0.1:9"),
            CliFailure::Network
        );
        assert_eq!(
            classify_cli_failure("getaddrinfo enotfound api.aliyuncs.com"),
            CliFailure::Network
        );
    }

    #[test]
    fn an_unreachable_cli_names_the_network_instead_of_quota_or_protection() {
        // The two causes need different repairs, so they must not share a message.
        let network = CloudError::CliNetwork.to_string();
        let protection = CloudError::ProtectionUnavailable.to_string();
        assert!(network.contains("could not reach the network"), "{network}");
        assert!(network.contains("proxy"), "{network}");
        assert_ne!(network, protection);
        assert!(protection.contains("free-only protection"), "{protection}");
    }

    /// A parent environment with case-insensitive lookup, like Windows.
    fn parent_with(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = entries
            .iter()
            .map(|(key, value)| (key.to_ascii_lowercase(), (*value).to_owned()))
            .collect();
        move |key| map.get(&key.to_ascii_lowercase()).cloned()
    }

    const CLI_NEEDS: [(&str, &str); 10] = [
        ("PATH", r"C:\node"),
        ("SystemRoot", r"C:\Windows"),
        ("PATHEXT", ".COM;.EXE;.BAT;.CMD"),
        ("ComSpec", r"C:\Windows\System32\cmd.exe"),
        ("TEMP", r"C:\Temp"),
        ("TMP", r"C:\Temp"),
        ("USERPROFILE", r"C:\Users\me"),
        ("HOME", r"C:\Users\me"),
        ("APPDATA", r"C:\Users\me\AppData\Roaming"),
        ("LOCALAPPDATA", r"C:\Users\me\AppData\Local"),
    ];

    #[test]
    fn the_child_environment_carries_no_proxy_variable_at_all() {
        let mut entries = CLI_NEEDS.to_vec();
        entries.extend([
            ("HTTP_PROXY", "http://127.0.0.1:7897"),
            ("HTTPS_PROXY", "http://127.0.0.1:7897"),
            ("ALL_PROXY", "http://127.0.0.1:7897"),
            ("http_proxy", "http://127.0.0.1:7897"),
            ("https_proxy", "http://127.0.0.1:7897"),
            ("all_proxy", "http://127.0.0.1:7897"),
        ]);
        let environment = child_environment(parent_with(&entries));
        for proxy in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            assert!(
                !environment
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case(proxy)),
                "{proxy} leaked into the CLI environment: {environment:?}"
            );
        }
        let value = |key: &str| {
            environment
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(value("PATH"), Some(r"C:\node"));
        assert_eq!(value("USERPROFILE"), Some(r"C:\Users\me"));
        assert_eq!(value("BAILIAN_CALLER_TYPE"), Some("script"));
        assert_eq!(value("BAILIAN_CALLER_NAME"), Some("codex"));
        assert_eq!(value("NO_COLOR"), Some("1"));
        let no_proxy = value("NO_PROXY").expect("NO_PROXY is always set");
        assert!(no_proxy.contains("aliyuncs.com"), "{no_proxy}");
        assert!(no_proxy.contains("alibabacloud.com"), "{no_proxy}");
        assert!(no_proxy.contains("aliyun.com"), "{no_proxy}");
        assert_eq!(value("no_proxy"), Some(no_proxy));
    }

    #[test]
    fn the_child_environment_disables_the_cli_self_update() {
        // #59: the CLI checks for a newer version at most once a day and can run
        // `npm install -g` inside the read-only query. Both npm's network switches
        // and the CLI's own self-update switch must be present before the spawn.
        let environment = child_environment(parent_with(&CLI_NEEDS));
        let value = |key: &str| {
            environment
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        for (key, expected) in [
            ("npm_config_offline", "true"),
            ("npm_config_audit", "false"),
            ("npm_config_fund", "false"),
            ("npm_config_update_notifier", "false"),
            ("NO_UPDATE_NOTIFIER", "1"),
        ] {
            assert_eq!(value(key), Some(expected), "{key}");
        }
    }

    #[test]
    fn a_missing_parent_variable_is_left_out_instead_of_passed_empty() {
        let environment = child_environment(parent_with(&[("PATH", r"C:\node")]));
        assert!(!environment.iter().any(|(key, _)| key == "USERPROFILE"));
        // The derived NO_PROXY is still complete, and the CLI still gets its own
        // fixed variables.
        let value = |key: &str| {
            environment
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        assert!(value("NO_PROXY").unwrap().contains("aliyun.com"));
        assert_eq!(value("BAILIAN_CALLER_TYPE"), Some("script"));
    }

    #[test]
    fn a_trailing_second_json_value_is_not_fatal() {
        // bl 2.14.0 prints one JSON array and may append a warning value.
        let bytes =
            br#"[{"workspaceId":"w","default":true}]{"warning":"a newer CLI is available"}"#;
        let parsed = parse(bytes).expect("the first value is the answer");
        assert_eq!(parsed[0]["workspaceId"].as_str(), Some("w"));
        assert_eq!(
            single_record(bytes.to_vec()).unwrap()["default"].as_bool(),
            Some(true)
        );
    }

    #[test]
    fn a_missing_first_json_value_is_still_a_protection_failure() {
        for bytes in [&b""[..], b"not json", b"{"] {
            assert_eq!(
                parse(bytes).err(),
                Some(CloudError::ProtectionUnavailable),
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
        }
    }
}
