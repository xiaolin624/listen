//! A bound target that is only temporarily read-only (#58). The host keeps its
//! composer read-only while it is still generating its own reply, and accepts output
//! again once it stops. A delivery must wait, bounded, for that same bound editor
//! instead of falling back to the result panel at the first refusal.
//!
//! Only the recognition sessions and the bound editor are substituted. Every assertion
//! is a user-visible state, the target draft, or a durable record observed through
//! `Application::dispatch`, `poll` and `snapshot`; no audio device or network is used.
#![cfg(windows)]

use listen::{
    AppResult, Application, Control, Delivery, Phase, Snapshot, Target, TargetReadiness,
    TargetSelection, Timing,
    recognition::{SessionEvent, SessionId, SessionResult, SessionUpdate},
    testing::{ScriptedControl, ScriptedSessions},
};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Runtime(PathBuf);
impl Runtime {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "listen-readonly-wait-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The one bound editor. `unwritable_probes` is how many readiness probes still report
/// the host's composer as read-only (a host that is still generating its reply);
/// `usize::MAX` means it never becomes writable again.
struct Editor {
    draft: Mutex<String>,
    unwritable_probes: usize,
    probes: AtomicUsize,
    replaces: AtomicUsize,
}

impl Editor {
    fn new(draft: &str, unwritable_probes: usize) -> Arc<Self> {
        Arc::new(Self {
            draft: Mutex::new(draft.into()),
            unwritable_probes,
            probes: AtomicUsize::new(0),
            replaces: AtomicUsize::new(0),
        })
    }

    fn draft(&self) -> String {
        self.draft.lock().unwrap().clone()
    }

    fn probes(&self) -> usize {
        self.probes.load(Ordering::SeqCst)
    }

    fn replaces(&self) -> usize {
        self.replaces.load(Ordering::SeqCst)
    }
}

struct Selection(Arc<Editor>);
struct Bound(Arc<Editor>);

impl TargetSelection for Selection {
    fn focused_target(&self) -> AppResult<Option<Box<dyn Target>>> {
        Ok(Some(Box::new(Bound(self.0.clone()))))
    }
}

impl Target for Bound {
    fn content(&mut self) -> AppResult<String> {
        Ok(self.0.draft())
    }

    fn readiness(&mut self) -> TargetReadiness {
        let probes = self.0.probes.fetch_add(1, Ordering::SeqCst) + 1;
        if probes <= self.0.unwritable_probes {
            TargetReadiness::TemporarilyUnwritable
        } else {
            TargetReadiness::Ready
        }
    }

    fn replace(&mut self, expected: &str, replacement: &str) -> AppResult<()> {
        self.0.replaces.fetch_add(1, Ordering::SeqCst);
        // A host that still reports its composer read-only refuses the write too.
        if self.0.probes() <= self.0.unwritable_probes {
            return Err("The original target is read-only".into());
        }
        let mut draft = self.0.draft.lock().unwrap();
        if *draft != expected {
            return Err("the draft changed during output; no replacement".into());
        }
        *draft = replacement.into();
        Ok(())
    }
}

struct Harness {
    runtime: Runtime,
    app: Application,
    script: ScriptedControl,
    editor: Arc<Editor>,
}

impl Harness {
    fn new(draft: &str, unwritable_probes: usize) -> Self {
        let runtime = Runtime::new();
        let editor = Editor::new(draft, unwritable_probes);
        let adapter = ScriptedSessions::new();
        let script = adapter.control();
        let app =
            Application::with_recognition_sessions(Box::new(adapter), runtime.0.clone(), Ok(()))
                .with_targets(Arc::new(Selection(editor.clone())));
        Self {
            runtime,
            app,
            script,
            editor,
        }
    }

    fn start(&mut self) -> SessionId {
        self.app.dispatch(Control::Start);
        assert_eq!(
            self.app.snapshot().phase,
            Phase::Capturing,
            "start must capture: {:?}",
            self.app.snapshot()
        );
        self.script.last().id()
    }

    fn stop(&mut self) {
        self.app.dispatch(Control::Stop);
    }

    fn finish(&self, index: usize, id: SessionId, text: &str) {
        self.script.session(index).send_event(SessionEvent {
            id,
            update: SessionUpdate::Finished(SessionResult {
                text: text.into(),
                description: "scripted playback".into(),
                timing: Timing::default(),
                stopped_at: None,
                recovered: false,
            }),
        });
    }

    /// One complete capture, stopped, whose scripted result is then handed to the
    /// application. The delivery itself runs off the application thread.
    fn finish_one_capture(&mut self, text: &str) -> Snapshot {
        let id = self.start();
        self.stop();
        self.finish(0, id, text);
        self.wait_for_result()
    }

    fn wait_for_result(&mut self) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            self.app.poll();
            let state = self.app.snapshot();
            if state.phase == Phase::Result {
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "expected the result phase, observed {state:?}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// The latency record the delivery just persisted.
    fn latency(&self) -> serde_json::Value {
        let record =
            fs::read_to_string(self.runtime.0.join("latency.jsonl")).expect("a latency record");
        serde_json::from_str(record.lines().next().expect("one latency line"))
            .expect("valid latency json")
    }

    /// One durable delivery record from `delivery.json`, if the file exists.
    fn delivery_record(&self, sequence: u64) -> Option<serde_json::Value> {
        let bytes = fs::read(self.runtime.0.join("delivery.json")).ok()?;
        let index: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        index["segments"]
            .as_array()?
            .iter()
            .find(|record| record["sequence"] == sequence)
            .cloned()
    }
}

#[test]
fn a_temporarily_read_only_target_is_waited_for_and_then_written_directly() {
    // The host keeps its composer read-only for the first two probes (it is still
    // generating its reply), then accepts output again.
    let mut harness = Harness::new("原有草稿", 2);
    let result = harness.finish_one_capture("第一行：Rust 和 WASAPI。");

    assert_eq!(result.delivery, Some(Delivery::Appended), "{result:?}");
    assert_eq!(harness.editor.draft(), "原有草稿\n第一行：Rust 和 WASAPI。");
    assert_eq!(
        harness.editor.replaces(),
        1,
        "the target is written directly once it accepts output"
    );
    assert_eq!(
        harness.editor.probes(),
        3,
        "two read-only probes, then the writable one: {result:?}"
    );
    let waited = result
        .timing
        .delivery_target_wait_ms
        .expect("the wait is measured");
    assert!(
        (150..1_500).contains(&waited),
        "two 100 ms steps are waited and recorded, got {waited} ms: {:?}",
        result.timing
    );
    let latency = harness.latency();
    assert_eq!(latency["delivery"], "Some(Appended)", "{latency}");
    assert_eq!(latency["delivery_target_wait_ms"], waited, "{latency}");
}

#[test]
fn a_target_that_stays_unwritable_falls_back_with_the_wait_explained() {
    // The host keeps its composer read-only for the whole budget (for example, it is
    // still generating a reply), so the delivery falls back to the panel.
    let mut harness = Harness::new("草稿", usize::MAX);
    let result = harness.finish_one_capture("完整但未写入的转写。");

    assert_eq!(result.delivery, Some(Delivery::Fallback), "{result:?}");
    assert!(
        result
            .detail
            .contains("stayed read-only or disabled for 3 seconds"),
        "the fallback explains the bounded wait: {result:?}"
    );
    assert!(
        result.detail.contains("still generating its reply"),
        "the fallback names the usual cause: {result:?}"
    );
    assert!(
        result.detail.contains("expanded result panel"),
        "the fallback points at the panel: {result:?}"
    );
    assert_eq!(
        harness.editor.replaces(),
        0,
        "nothing is written while the bound target refuses output"
    );
    assert_eq!(harness.editor.draft(), "草稿");
    let waited = result
        .timing
        .delivery_target_wait_ms
        .expect("the wait is measured");
    assert!(
        (3_000..6_000).contains(&waited),
        "the full 3 s budget is recorded, got {waited} ms"
    );
    assert!(
        harness.editor.probes() >= 30,
        "the bound editor was asked repeatedly, got {} probes",
        harness.editor.probes()
    );
    let latency = harness.latency();
    assert_eq!(latency["delivery"], "Some(Fallback)", "{latency}");
    assert_eq!(latency["delivery_target_wait_ms"], waited, "{latency}");
    // `delivery.json`'s contract is unchanged: a fallback is still the conservative
    // terminal state for this segment.
    let record = harness
        .delivery_record(1)
        .expect("a durable delivery record");
    assert_eq!(record["state"], "fallback", "{record}");
}

#[test]
fn a_writable_target_is_probed_once_and_never_waited_for() {
    let mut harness = Harness::new("原有草稿", 0);
    let result = harness.finish_one_capture("第一行：Rust 和 WASAPI。");

    assert_eq!(result.delivery, Some(Delivery::Appended), "{result:?}");
    assert_eq!(harness.editor.draft(), "原有草稿\n第一行：Rust 和 WASAPI。");
    assert_eq!(
        harness.editor.replaces(),
        1,
        "the direct write happens exactly once"
    );
    assert_eq!(
        harness.editor.probes(),
        1,
        "an already writable target is asked once and never waited for: {result:?}"
    );
    assert_eq!(
        result.timing.delivery_target_wait_ms,
        Some(0),
        "no wait happens for a writable target: {:?}",
        result.timing
    );
    let latency = harness.latency();
    assert_eq!(latency["delivery"], "Some(Appended)", "{latency}");
    assert_eq!(latency["delivery_target_wait_ms"], 0, "{latency}");
}
