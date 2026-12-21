mod support;
use infx::{
    Harness, PermissionMode, Result, json,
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

struct OversizedReply;
impl Tool for OversizedReply {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "oversized_reply".into(),
            description: "Produce an oversized fixture result".into(),
            parameters: json!({"type":"object"}),
            read_only: true,
        }
    }
    fn execute(&self, _: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        Box::pin(async { Ok(ToolOutput::text("x".repeat(8 * 1024 * 1024 + 1))) })
    }
}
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rust_tool_runs_inside_native_model_loop() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, body| {
            if n == 0 {
                assert!(
                    body["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|tool| tool["name"] == "lookup_inventory")
                );
                support::tool("lookup_inventory", json!({"sku":"demo"}))
            } else {
                assert!(
                    body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["type"] == "function_call_output"
                            && item["output"].to_string().contains("inventory=7"))
                );
                support::text("Seven items are available.")
            }
        })
        .await;
        let count = Arc::new(AtomicUsize::new(0));
        let workspace = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path())
            .native_tools(false)
            .tool(Lookup(count.clone()))
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let response = session.prompt("Check inventory for demo").await.unwrap();
        assert_eq!(response.stop_reason, "end_turn");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert_eq!(model.requests.lock().unwrap().len(), 2);
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("host tool turn timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_shell_executes_without_an_fx_process() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, body| {
            if body["tools"].to_string().contains("permission_decision") {
                support::tool(
                    "permission_decision",
                    json!({"risk":"low","decision":"clear","rationale":"explicit test request"}),
                )
            } else if n == 0 {
                support::tool(
                    "exec_command",
                    json!({"cmd":"echo infx-native-shell","login":false}),
                )
            } else {
                assert!(
                    body["input"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["type"] == "function_call_output"
                            && item["output"].to_string().contains("infx-native-shell")),
                    "missing shell output: {}",
                    body["input"]
                );
                support::text("Shell completed")
            }
        })
        .await;
        let workspace = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path())
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        session
            .prompt("Print infx-native-shell with echo")
            .await
            .unwrap();
        assert_eq!(
            model
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, body)| !body["tools"].to_string().contains("permission_decision"))
                .count(),
            2
        );
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("native shell turn timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ask_keeps_a_turns_messages_apart() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 {
                support::text_then_tool(
                    "Checking the inventory.",
                    "lookup_inventory",
                    json!({"sku":"demo"}),
                )
            } else {
                support::text("Seven in stock.")
            }
        })
        .await;
        let workspace = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path())
            .native_tools(false)
            .tool(Lookup(Arc::new(AtomicUsize::new(0))))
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
            .ask("Check inventory for demo")
            .await
            .unwrap();
        // The text before the tool call and the text after it are two
        // messages, which fx sends with no line break between them.
        assert_eq!(answer.text, "Checking the inventory.\n\nSeven in stock.");
        assert_eq!(answer.turn.stop_reason, "end_turn");
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("two-message turn timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_access_runs_a_command_without_a_review() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|_, body| {
            // A review would ask for this tool; answering it lets the turn
            // end, so the test fails on the count below instead of hanging.
            if body["tools"].to_string().contains("permission_decision") {
                support::tool(
                    "permission_decision",
                    json!({"risk":"low","decision":"clear","rationale":"explicit test request"}),
                )
            } else if !body["input"].to_string().contains("function_call_output") {
                support::tool(
                    "exec_command",
                    json!({"cmd":"echo infx-full-access","login":false}),
                )
            } else {
                assert!(
                    body["input"].to_string().contains("infx-full-access"),
                    "missing shell output: {}",
                    body["input"]
                );
                support::text("Shell completed")
            }
        })
        .await;
        let workspace = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path())
            .permission_mode(PermissionMode::FullAccess)
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let created = harness
            .request(
                "session/new",
                json!({"cwd":harness.workspace(),"mcpServers":[]}),
            )
            .await
            .unwrap();
        assert_eq!(
            created["modes"]["currentModeId"], "full-access",
            "{created}"
        );
        let session = harness.session_handle(created["sessionId"].as_str().unwrap());
        let turn = session
            .prompt("Print infx-full-access with echo")
            .await
            .unwrap();
        assert_eq!(turn.stop_reason, "end_turn");
        {
            let requests = model.requests.lock().unwrap();
            assert!(
                requests
                    .iter()
                    .all(|(_, body)| !body["tools"].to_string().contains("permission_decision")),
                "a reviewer request was made in full-access mode"
            );
            assert_eq!(requests.len(), 2);
        }
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("full-access turn timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_host_result_settles_the_turn_instead_of_hanging() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, body| {
            if n == 0 {
                support::tool("oversized_reply", json!({}))
            } else {
                assert!(body["input"].as_array().unwrap().iter().any(|item| {
                    item["type"] == "function_call_output"
                        && item["output"]
                            .to_string()
                            .contains("Host tool request failed")
                }));
                support::text("The host result exceeded its limit.")
            }
        })
        .await;
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .tool(OversizedReply)
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .build()
            .await
            .unwrap();
        let answer = harness
            .session()
            .await
            .unwrap()
            .ask("Call oversized_reply")
            .await
            .unwrap();
        assert_eq!(answer.text, "The host result exceeded its limit.");
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("oversized tool result hung the turn");
}

#[test]
fn a_tool_call_is_answered_after_the_building_runtime_stops() {
    let outer = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let model = outer.block_on(support::Model::start(|n, body| {
        if n == 0 {
            support::tool("lookup_inventory", json!({"sku":"demo"}))
        } else {
            assert!(
                body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "function_call_output")
            );
            support::text("The lookup did not run.")
        }
    }));
    let workspace = tempfile::tempdir().unwrap();
    let building = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let harness = building
        .block_on(
            Harness::builder(workspace.path())
                .native_tools(false)
                .tool(Lookup(count.clone()))
                .model("openai/gpt-5")
                .base_url(&model.url)
                .api_key("test-key")
                .build(),
        )
        .unwrap();
    // The tool would run on this runtime, which is now gone, so fx must
    // still get an answer instead of waiting for one forever.
    drop(building);
    outer.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let answer = harness
                .session()
                .await
                .unwrap()
                .ask("Check inventory for demo")
                .await
                .unwrap();
            assert_eq!(answer.text, "The lookup did not run.");
            assert_eq!(count.load(Ordering::SeqCst), 0);
            harness.shutdown().await.unwrap();
        })
        .await
        .expect("the tool call was never answered");
    });
}
