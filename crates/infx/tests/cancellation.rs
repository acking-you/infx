mod support;
use infx::{
    Harness, Result, json,
    tool::{BoxFuture, Tool, ToolCall, ToolOutput, ToolSpec},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct BlockingTool {
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
}
struct DropMarker(Arc<AtomicBool>);
impl Drop for DropMarker {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
impl Tool for BlockingTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "wait_for_host".into(),
            description: "Wait for an application event".into(),
            parameters: json!({"type":"object"}),
            read_only: true,
        }
    }
    fn execute(&self, _: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        Box::pin(async move {
            let _marker = DropMarker(self.dropped.clone());
            self.started.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_turn_drops_the_host_future_and_keeps_session_usable() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 {
                support::tool("wait_for_host", json!({}))
            } else {
                support::text("resumed")
            }
        })
        .await;
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .tool(BlockingTool {
                started: started.clone(),
                dropped: dropped.clone(),
            })
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let other = session.clone();
        let prompt = tokio::spawn(async move { other.prompt("Wait for the host").await });
        started.notified().await;
        session.cancel().unwrap();
        assert_eq!(prompt.await.unwrap().unwrap().stop_reason, "cancelled");
        while !dropped.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            session.prompt("Continue").await.unwrap().stop_reason,
            "end_turn"
        );
        let mut events = harness.subscribe();
        harness.shutdown().await.unwrap();
        while events.recv().await.is_ok() {}
    })
    .await
    .expect("cancellation timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_right_after_a_dropped_prompt_waits_for_it_to_end() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 {
                support::tool("wait_for_host", json!({}))
            } else {
                support::text("resumed")
            }
        })
        .await;
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .tool(BlockingTool {
                started: started.clone(),
                dropped: dropped.clone(),
            })
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let other = session.clone();
        let prompt = tokio::spawn(async move { other.prompt("Wait for the host").await });
        started.notified().await;
        // Dropping the prompt cancels it; fx is still ending that turn when
        // the next prompt is sent at once.
        prompt.abort();
        let _ = prompt.await;
        assert_eq!(
            session.prompt("Continue").await.unwrap().stop_reason,
            "end_turn"
        );
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("the second prompt timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_dropped_after_fx_answered_it_frees_the_turn() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let model = support::Model::start(|_, _| support::text("done")).await;
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let mut first = Box::pin(session.prompt("first"));
        // Poll long enough to send the prompt, then stop polling while fx
        // answers it, and drop the future with the answer unread. The model
        // has been asked and fx is idle again once it has answered.
        let _ = tokio::time::timeout(Duration::from_millis(1), &mut first).await;
        loop {
            let asked = !model.requests.lock().unwrap().is_empty();
            if asked && session.status().await.unwrap()["state"] == "idle" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Let the reader take fx's answer before the drop.
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(first);
        assert_eq!(
            session.prompt("second").await.unwrap().stop_reason,
            "end_turn"
        );
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("the second prompt waited for a turn that had already ended");
}

/// Stopping a listener cancels the turns its peers started and waits for
/// them to let go of the session, so a prompt right after it is not refused
/// as busy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_listener_shutdown_frees_the_turns_its_peers_started() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 {
                support::tool("wait_for_host", json!({}))
            } else {
                support::text("resumed")
            }
        })
        .await;
        let root = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .tool(BlockingTool {
                started: started.clone(),
                dropped: Arc::new(AtomicBool::new(false)),
            })
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut client = support::acp::Client::connect(&listener).await;
        client.initialize().await;
        client
            .send(
                json!({"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{
                    "sessionId":session.id(),
                    "prompt":[{"type":"text","text":"Wait for the host"}]
                }}),
            )
            .await;
        started.notified().await;
        listener.shutdown().await.unwrap();
        assert_eq!(
            session.prompt("Continue").await.unwrap().stop_reason,
            "end_turn"
        );
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("the prompt after the listener stopped timed out");
}
