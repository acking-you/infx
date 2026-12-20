//! Code mode: a command the agent runs calls the agent's tools, application
//! tools included, through `fxtool`. The bridge runs on Linux, macOS, and
//! Windows, where fx runs commands in Git Bash.
mod support;
use infx::{
    Harness, Result, Value, json,
    tool::{BoxFuture, Tool, ToolCall, ToolOutput, ToolSpec},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

struct Lookup(Arc<AtomicUsize>);
impl Tool for Lookup {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "lookup_inventory".into(),
            description: "Read inventory by SKU".into(),
            parameters: json!({"type":"object","properties":{"sku":{"type":"string"}},"required":["sku"],"additionalProperties":false}),
            read_only: true,
        }
    }
    fn execute(&self, call: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        Box::pin(async move {
            assert_eq!(call.arguments["sku"], "demo");
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::text("inventory=7"))
        })
    }
}

/// A harness builder whose fx keeps `fxtool` in the build's own temporary
/// folder, or, where fx does not trust that folder, in another of its own.
/// fx's tool bridge is one per process, and on Linux and macOS it otherwise
/// keeps `fxtool` in the cache folder of the user who runs the tests. On
/// Windows each bridge keeps `fxtool` in its own folder, so the cache folder
/// does not matter there.
fn cached_builder(workspace: &std::path::Path) -> infx::Builder {
    Harness::builder(workspace).env(
        "XDG_CACHE_HOME",
        concat!(env!("CARGO_TARGET_TMPDIR"), "/cache"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_calls_an_application_tool_through_fxtool() {
    tokio::time::timeout(Duration::from_secs(60), async {
        // fxtool's own exit status, not tr's, in bash or zsh.
        let model = support::running(
            "out=$(fxtool lookup_inventory '{\"sku\":\"demo\"}'); rc=$?; \
             printf '%s\\n' \"$out\" | tr = :; echo rc=$rc",
        )
        .await;
        let count = Arc::new(AtomicUsize::new(0));
        let workspace = tempfile::tempdir().unwrap();
        let harness = cached_builder(workspace.path())
            .tool(Lookup(count.clone()))
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let answer = harness
            .session()
            .await
            .unwrap()
            .ask("Count the demo inventory from bash")
            .await
            .unwrap();
        assert!(answer.text.contains("inventory:7"), "{}", answer.text);
        assert!(answer.text.contains("rc=0"), "{}", answer.text);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let requests = support::turn_requests(&model);
        assert_eq!(requests.len(), 2);
        // The model is told about fxtool.
        assert!(requests[0].to_string().contains("fxtool"));
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("code mode turn timed out");
}

/// Runs a turn whose command looks for fxtool, with code mode turned off at
/// build time or on the running harness, and checks the command found none.
async fn expect_no_fxtool(off_at_build: bool) {
    let model = support::running(
        "command -v fxtool >/dev/null; echo found=$?; echo socket=${FX_TOOL_SOCKET-unset}",
    )
    .await;
    let workspace = tempfile::tempdir().unwrap();
    let mut builder = cached_builder(workspace.path())
        .model("openai/gpt-5")
        .base_url(&model.url)
        .api_key("test-key");
    if off_at_build {
        builder = builder.code_mode(false);
    }
    let harness = builder.build().await.unwrap();
    if !off_at_build {
        let result = harness.code_mode(false).await.unwrap();
        assert_eq!(result["codeMode"], false, "{result}");
    }
    let answer = harness
        .session()
        .await
        .unwrap()
        .ask("Look for the tool helper")
        .await
        .unwrap();
    assert!(answer.text.contains("found=1"), "{}", answer.text);
    assert!(answer.text.contains("socket=unset"), "{}", answer.text);
    assert!(
        !support::turn_requests(&model)[0]
            .to_string()
            .contains("fxtool")
    );
    harness.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn with_code_mode_off_a_command_finds_no_fxtool() {
    tokio::time::timeout(Duration::from_secs(60), expect_no_fxtool(true))
        .await
        .expect("code mode off turn timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turning_code_mode_off_on_a_running_harness_takes_fxtool_away() {
    tokio::time::timeout(Duration::from_secs(60), expect_no_fxtool(false))
        .await
        .expect("code mode toggle turn timed out");
}

/// An application tool that answers once the test releases it.
struct SlowLookup(Arc<tokio::sync::Notify>);
impl Tool for SlowLookup {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "slow_lookup".into(),
            description: "Read inventory slowly".into(),
            parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            read_only: true,
        }
    }
    fn execute(&self, _: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        Box::pin(async move {
            self.0.notified().await;
            Ok(ToolOutput::text("inventory=7"))
        })
    }
}

/// A command's `fxtool` call belongs to the command, not to the turn that
/// started it: a call still running when that turn ends gets its answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_that_outlives_its_turn_gets_its_tool_answer() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let model = support::Model::start(move |_, body| {
            if body["tools"].to_string().contains("permission_decision") {
                support::tool(
                    "permission_decision",
                    json!({"risk":"low","decision":"clear","rationale":"explicit test request"}),
                )
            } else if !support::tool_outputs(body).is_empty() {
                support::text("started")
            } else {
                support::tool(
                    "exec_command",
                    json!({
                        "cmd": "fxtool slow_lookup '{}' > lookup.txt; echo rc=$? >> lookup.txt",
                        "login": false,
                        "yield_time_ms": 300,
                    }),
                )
            }
        })
        .await;
        let workspace = tempfile::tempdir().unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        let harness = cached_builder(workspace.path())
            .tool(SlowLookup(release.clone()))
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let answer = session
            .ask("Start the slow lookup in the background")
            .await
            .unwrap();
        assert!(answer.text.contains("started"), "{}", answer.text);
        // The turn has ended; only now does the tool answer.
        release.notify_one();
        let output = workspace.path().join("lookup.txt");
        let mut seen = String::new();
        for _ in 0..200 {
            seen = std::fs::read_to_string(&output).unwrap_or_default();
            if seen.contains("rc=") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(seen.contains("inventory=7"), "{seen:?}");
        assert!(seen.contains("rc=0"), "{seen:?}");
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("background command turn timed out");
}

/// The text of the last user message in a model request.
fn last_prompt(body: &Value) -> String {
    body["input"]
        .as_array()
        .and_then(|items| items.iter().rev().find(|item| item["role"] == "user"))
        .map(|item| item["content"].to_string())
        .unwrap_or_default()
}

/// One process runs one tool bridge for all its harnesses, and its `fxtool`
/// belongs to none of them: a harness whose temporary state directory is
/// gone does not take `fxtool` from the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fxtool_outlives_another_temporary_harness() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let model = support::Model::start(move |_, body| {
            let last = &body["input"].as_array().unwrap().last().unwrap();
            if body["tools"].to_string().contains("permission_decision") {
                support::tool(
                    "permission_decision",
                    json!({"risk":"low","decision":"clear","rationale":"explicit test request"}),
                )
            } else if last["type"] == "function_call_output" {
                support::text(&format!("seen {}", last["output"]))
            } else if last_prompt(body).contains("hold") {
                support::tool(
                    "exec_command",
                    json!({"cmd":"sleep 120","login":false,"yield_time_ms":300}),
                )
            } else {
                support::tool(
                    "exec_command",
                    json!({
                        "cmd": "fxtool lookup_inventory '{\"sku\":\"demo\"}'; echo rc=$?",
                        "login": false,
                    }),
                )
            }
        })
        .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let start = |workspace: &std::path::Path| {
            cached_builder(workspace)
                .tool(Lookup(calls.clone()))
                .model("openai/gpt-5")
                .base_url(&model.url)
                .api_key("test-key")
                .build()
        };
        let (first_workspace, second_workspace) =
            (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let first = start(first_workspace.path()).await.unwrap();
        let second = start(second_workspace.path()).await.unwrap();
        // The first harness's command starts the bridge; the second's keeps
        // it running once the first harness is gone.
        first
            .session()
            .await
            .unwrap()
            .ask("hold the bridge")
            .await
            .unwrap();
        let session = second.session().await.unwrap();
        session.ask("hold the bridge too").await.unwrap();
        first.shutdown().await.unwrap();
        let answer = session.ask("look up the demo SKU").await.unwrap();
        assert!(answer.text.contains("inventory=7"), "{}", answer.text);
        assert!(answer.text.contains("rc=0"), "{}", answer.text);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        second.shutdown().await.unwrap();
    })
    .await
    .expect("code mode turns timed out");
}

/// Sets its flag when dropped.
#[cfg(unix)]
struct SetOnDrop(Arc<std::sync::atomic::AtomicBool>);
#[cfg(unix)]
impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// An application tool that never answers: it creates its marker file
/// when it starts, and notes when its work is dropped.
#[cfg(unix)]
struct HangingLookup(Arc<std::sync::atomic::AtomicBool>, std::path::PathBuf);
#[cfg(unix)]
impl Tool for HangingLookup {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "hanging_lookup".into(),
            description: "Read inventory, never finishing".into(),
            parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            read_only: true,
        }
    }
    fn execute(&self, _: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        let dropped = SetOnDrop(self.0.clone());
        Box::pin(async move {
            let _dropped = dropped;
            std::fs::write(&self.1, "started").unwrap();
            std::future::pending().await
        })
    }
}

/// When the command that made an `fxtool` call is killed, fx takes the call
/// back, and the application tool's work is dropped rather than left to run
/// until the callback times out.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_killed_commands_tool_call_is_taken_back() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let workspace = tempfile::tempdir().unwrap();
        let marker = workspace.path().join("lookup-started");
        // Kill the call once the tool runs, however long that takes.
        let command = format!(
            "fxtool hanging_lookup '{{}}' & pid=$!; until [ -e '{}' ]; do sleep 0.1; done; kill $pid; wait $pid; echo killed",
            marker.display()
        );
        let model = support::running(Box::leak(command.into_boxed_str())).await;
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let harness = cached_builder(workspace.path())
            .tool(HangingLookup(dropped.clone(), marker))
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let answer = harness
            .session()
            .await
            .unwrap()
            .ask("Start the lookup, then stop it")
            .await
            .unwrap();
        assert!(answer.text.contains("killed"), "{}", answer.text);
        for _ in 0..100 {
            if dropped.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(
            dropped.load(Ordering::SeqCst),
            "the tool call was never taken back"
        );
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("killed command turn timed out");
}

/// The first model request of the turn and the outputs of three direct
/// calls to a read-only application tool, one call in each step.
async fn three_direct_calls(code_mode: bool) -> (String, Vec<String>) {
    let model = support::Model::start(|_, body| {
        let calls = support::tool_outputs(body).len();
        if calls < 3 {
            support::tool_call(
                &format!("call_{calls}"),
                "lookup_inventory",
                json!({"sku":"demo"}),
            )
        } else {
            support::text("done")
        }
    })
    .await;
    let workspace = tempfile::tempdir().unwrap();
    let harness = cached_builder(workspace.path())
        .tool(Lookup(Arc::new(AtomicUsize::new(0))))
        .code_mode(code_mode)
        .model("openai/gpt-5")
        .base_url(&model.url)
        .api_key("test-key")
        .build()
        .await
        .unwrap();
    let answer = harness.session().await.unwrap().ask("Look it up").await;
    assert_eq!(answer.unwrap().text, "done");
    harness.shutdown().await.unwrap();
    let requests = support::turn_requests(&model);
    assert_eq!(requests.len(), 4);
    (requests[0].to_string(), support::tool_outputs(&requests[3]))
}

/// fx tells the model which application tools a command can call, and the
/// result that makes a third step of direct calls to one of them carries the
/// command that makes the remaining calls in one step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_direct_calls_get_the_command_that_loops() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let (first, outputs) = three_direct_calls(true).await;
        assert!(first.contains("fxtool lookup_inventory"), "{first}");
        assert_eq!(outputs.len(), 3);
        for output in &outputs[..2] {
            assert!(!output.contains("Code mode:"), "{output}");
        }
        assert!(outputs[2].contains("inventory=7"), "{}", outputs[2]);
        assert!(outputs[2].contains("Code mode:"), "{}", outputs[2]);
        assert!(
            outputs[2].contains("fxtool lookup_inventory"),
            "{}",
            outputs[2]
        );

        // With code mode off the model hears nothing of fxtool.
        let (first, outputs) = three_direct_calls(false).await;
        assert!(!first.contains("fxtool"), "{first}");
        assert!(outputs.iter().all(|output| !output.contains("fxtool")));
    })
    .await
    .expect("direct call turns timed out");
}
