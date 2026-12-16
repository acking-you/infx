mod support;
use infx::{Harness, Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use support::acp::Client;
use tokio::io::AsyncBufReadExt;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sdk_and_two_acp_peers_share_session_and_disconnect_independently() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|_, _| support::text("shared session reply")).await;
        let workspace = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path()).native_tools(false).model("openai/gpt-5").base_url(&model.url).api_key("test-key").build().await.unwrap();
        let listener = harness.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut first = Client::connect(&listener).await;
        let mut second = Client::connect(&listener).await;
        first.initialize().await;
        second.initialize().await;
        let created = first.request(json!(2), "session/new", json!({"cwd":workspace.path(),"mcpServers":[]})).await;
        let id = created["result"]["sessionId"].as_str().unwrap();
        let session = harness.session_handle(id);
        assert_eq!(session.status().await.unwrap()["sessionId"], id);
        // Both peers intentionally use the same request ID.
        let (left,right) = tokio::join!(first.request(json!(3), "fx/turn/status", json!({"sessionId":id})), second.request(json!(3), "fx/turn/status", json!({"sessionId":id})));
        assert_eq!(left["result"]["sessionId"], id);
        assert_eq!(right["result"]["sessionId"], id);
        drop(first);
        assert_eq!(session.prompt("SDK continues after ACP disconnect").await.unwrap().stop_reason, "end_turn");
        let response = second.request(json!(4), "session/prompt", json!({"sessionId":id,"prompt":[{"type":"text","text":"ACP continues the SDK session"}]})).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
        {
            let requests = model.requests.lock().unwrap();
            assert!(requests[1].1.to_string().contains("SDK continues after ACP disconnect"));
        }
        listener.shutdown().await.unwrap();
        assert_eq!(session.status().await.unwrap()["state"], "idle");
        harness.shutdown().await.unwrap();
    }).await.expect("shared ACP test timed out");
}

#[tokio::test]
async fn private_host_tool_method_disconnects_only_the_requesting_peer() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).build().await.unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        client
            .send(json!({"jsonrpc":"2.0","id":2,"method":"_infx/tool/call","params":{}}))
            .await;
        // The peer may still get a public event (such as one for the
        // session above) before it is dropped, but never a reply.
        loop {
            let mut line = String::new();
            if client.read.read_line(&mut line).await.unwrap() == 0 {
                break;
            }
            let message: Value = serde_json::from_str(&line).unwrap();
            assert!(message.get("id").is_none(), "unexpected reply: {line}");
        }
        assert_eq!(session.status().await.unwrap()["state"], "idle");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("private host tool isolation timed out");
}

/// A token line after the handshake stays with INFX: a request is refused
/// and the peer stays attached. The notification form takes the same branch
/// before anything is passed to fx; this test sees only that it does not
/// end the attachment.
#[tokio::test]
async fn a_token_line_after_the_handshake_is_refused_here() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).build().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        let token = json!({"token":listener.token()});
        client
            .send(json!({"jsonrpc":"2.0","method":"infx/authenticate","params":token}))
            .await;
        let refused = client.request(json!(2), "infx/authenticate", token).await;
        assert_eq!(
            refused["error"]["message"], "authentication is handled by the transport",
            "{refused}"
        );
        let listed = client.request(json!(3), "session/list", json!({})).await;
        assert!(listed.get("result").is_some(), "{listed}");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("token line refusal timed out");
}

struct ApprovedTool;
impl infx::tool::Tool for ApprovedTool {
    fn spec(&self) -> infx::tool::ToolSpec {
        infx::tool::ToolSpec {
            name: "approved_action".into(),
            description: "Perform an action after host approval".into(),
            parameters: json!({"type":"object"}),
            read_only: false,
        }
    }
    fn execute(
        &self,
        _: infx::tool::ToolCall,
    ) -> infx::tool::BoxFuture<'_, infx::Result<infx::tool::ToolOutput>> {
        Box::pin(async { Ok(infx::tool::ToolOutput::text("approved action completed")) })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_permission_returns_to_turn_origin_and_rust_tool_stays_in_host() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, body| {
            if n == 0 {
                support::tool("approved_action", json!({}))
            } else {
                assert!(body["input"].to_string().contains("approved action completed"));
                support::text("approved")
            }
        }).await;
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).native_tools(false).tool(ApprovedTool)
            .env("FX_PERMISSION_MODE", "ask").model("openai/gpt-5")
            .base_url(&model.url).api_key("fixture-key").build().await.unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut observer = Client::connect(&listener).await;
        let mut origin = Client::connect(&listener).await;
        observer.initialize().await;
        origin.initialize().await;
        origin.send(json!({"jsonrpc":"2.0","id":20,"method":"session/prompt","params":{
            "sessionId":session.id(),"prompt":[{"type":"text","text":"Perform approved_action"}]
        }})).await;
        let mut approvals = 0;
        loop {
            let mut line = String::new();
            assert!(origin.read.read_line(&mut line).await.unwrap() > 0);
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["method"] == "session/request_permission" {
                approvals += 1;
                assert_eq!(message["params"]["sessionId"], session.id());
                origin.send(json!({"jsonrpc":"2.0","id":message["id"],"result":{
                    "outcome":{"outcome":"selected","optionId":"allow_once"}
                }})).await;
            } else if message["id"] == 20 {
                assert_eq!(message["result"]["stopReason"], "end_turn");
                break;
            } else {
                assert!(message.get("id").is_none(), "unexpected outbound request: {message}");
            }
        }
        assert_eq!(approvals, 1);
        observer.send(json!({"jsonrpc":"2.0","id":30,"method":"fx/turn/status","params":{"sessionId":session.id()}})).await;
        loop {
            let mut line = String::new();
            assert!(observer.read.read_line(&mut line).await.unwrap() > 0);
            let message: Value = serde_json::from_str(&line).unwrap();
            assert!(message.get("id").is_none() || message["id"] == 30, "request leaked to observer: {message}");
            if message["id"] == 30 { break; }
        }
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    }).await.expect("ACP permission routing timed out");
}

struct PausedTool(std::sync::Arc<tokio::sync::Notify>);
impl infx::tool::Tool for PausedTool {
    fn spec(&self) -> infx::tool::ToolSpec {
        infx::tool::ToolSpec {
            name: "pause_for_cancel".into(),
            description: "Wait until the turn is cancelled".into(),
            parameters: json!({"type":"object"}),
            read_only: true,
        }
    }
    fn execute(
        &self,
        _: infx::tool::ToolCall,
    ) -> infx::tool::BoxFuture<'_, infx::Result<infx::tool::ToolOutput>> {
        Box::pin(async move {
            self.0.notify_one();
            std::future::pending().await
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acp_cancels_shared_turn_then_sdk_continues_after_disconnect() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 { support::tool("pause_for_cancel", json!({})) }
            else { support::text("SDK resumed after ACP cancellation") }
        }).await;
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).native_tools(false).tool(PausedTool(started.clone()))
            .model("openai/gpt-5").base_url(&model.url).api_key("fixture-key").build().await.unwrap();
        let session = harness.session().await.unwrap();
        let mut events = harness.subscribe();
        let listener = harness.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        client.send(json!({"jsonrpc":"2.0","id":20,"method":"session/prompt","params":{
            "sessionId":session.id(),"prompt":[{"type":"text","text":"Call pause_for_cancel"}]
        }})).await;
        started.notified().await;
        assert_eq!(events.recv().await.unwrap().params["sessionId"], session.id());
        client.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session.id()}})).await;
        assert_eq!(client.reply(json!(20)).await["result"]["stopReason"], "cancelled");
        drop(client);
        assert_eq!(session.ask("Continue through the SDK").await.unwrap().text, "SDK resumed after ACP cancellation");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    }).await.expect("shared cancellation timed out");
}

/// Reads the peer's frames until the server closes the connection, and
/// returns the reply with `id`.
async fn reply_then_eof(client: &mut Client, id: Value) -> Value {
    replies_then_eof(client, &[id]).await.remove(0)
}

/// Reads the peer's frames until the server closes the connection, and
/// returns the replies with `ids`, in that order.
async fn replies_then_eof(client: &mut Client, ids: &[Value]) -> Vec<Value> {
    let mut replies = vec![Value::Null; ids.len()];
    loop {
        let mut line = String::new();
        if client.read.read_line(&mut line).await.unwrap() == 0 {
            assert!(
                !replies.contains(&Value::Null),
                "missing replies: {replies:?}"
            );
            return replies;
        }
        let message: Value = serde_json::from_str(&line).unwrap();
        if let Some(index) = ids.iter().position(|id| message["id"] == *id) {
            replies[index] = message;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_ends_its_input_still_gets_its_replies() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|_, _| support::text("answered after input ended")).await;
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).native_tools(false).model("openai/gpt-5")
            .base_url(&model.url).api_key("fixture-key").build().await.unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        client.send(json!({"jsonrpc":"2.0","id":20,"method":"session/prompt","params":{
            "sessionId":session.id(),"prompt":[{"type":"text","text":"Answer after my input ends"}]
        }})).await;
        client.send(json!({"jsonrpc":"2.0","id":21,"method":"fx/turn/status","params":{"sessionId":session.id()}})).await;
        client.finish().await;
        let replies = replies_then_eof(&mut client, &[json!(20), json!(21)]).await;
        assert_eq!(replies[0]["result"]["stopReason"], "end_turn", "{replies:?}");
        assert!(replies[1].get("result").is_some(), "{replies:?}");
        assert_eq!(session.status().await.unwrap()["state"], "idle");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    }).await.expect("replies after end of input timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permission_prompt_to_a_peer_whose_input_ended_fails_instead_of_waiting() {
    prompt_then_end_input(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ending_input_fails_a_permission_prompt_already_waiting() {
    prompt_then_end_input(true).await;
}

/// Starts a turn that asks the peer for permission and ends the peer's
/// input, after the prompt arrives when `wait_for_prompt` is set. The turn
/// must end without the tool running, and the peer still gets its reply.
async fn prompt_then_end_input(wait_for_prompt: bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let ran = Arc::new(AtomicBool::new(false));
        let seen = ran.clone();
        let model = support::Model::start(move |n, body| {
            if n == 0 {
                support::tool("approved_action", json!({}))
            } else {
                // The tool must not run without the peer's approval.
                if body["input"]
                    .to_string()
                    .contains("approved action completed")
                {
                    seen.store(true, Ordering::SeqCst);
                }
                support::text("turn ended")
            }
        })
        .await;
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .tool(ApprovedTool)
            .env("FX_PERMISSION_MODE", "ask")
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        client.send(json!({"jsonrpc":"2.0","id":20,"method":"session/prompt","params":{
            "sessionId":session.id(),"prompt":[{"type":"text","text":"Perform approved_action"}]
        }})).await;
        if wait_for_prompt {
            permission_prompt(&mut client).await;
        }
        client.finish().await;
        let reply = reply_then_eof(&mut client, json!(20)).await;
        assert!(
            reply.get("result").is_some() || reply.get("error").is_some(),
            "{reply}"
        );
        assert_eq!(session.status().await.unwrap()["state"], "idle");
        assert!(!ran.load(Ordering::SeqCst), "the tool ran without approval");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("a permission prompt after end of input hung");
}

/// Reads the peer's frames until a permission prompt arrives.
async fn permission_prompt(client: &mut Client) {
    loop {
        let mut line = String::new();
        assert!(client.read.read_line(&mut line).await.unwrap() > 0);
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["method"] == "session/request_permission" {
            return;
        }
    }
}

/// A peer's `$/cancel_request` names the peer's own request ID, which the
/// harness translates to the ID fx knows the prompt by.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peers_cancel_request_ends_its_own_prompt() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 {
                support::tool("pause_for_cancel", json!({}))
            } else {
                support::text("resumed")
            }
        })
        .await;
        let started = std::sync::Arc::new(tokio::sync::Notify::new());
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path())
            .native_tools(false)
            .tool(PausedTool(started.clone()))
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("fixture-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        client.send(json!({"jsonrpc":"2.0","id":20,"method":"session/prompt","params":{
            "sessionId":session.id(),"prompt":[{"type":"text","text":"Call pause_for_cancel"}]
        }})).await;
        started.notified().await;
        // IDs the peer never used are dropped rather than passed on: one of
        // them is the ID fx knows the running prompt by, so passing them on
        // untranslated would end the turn.
        for id in (1..64).filter(|id| *id != 20) {
            client
                .send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}}))
                .await;
        }
        // fx takes the peer's frames in order, so it has seen those by the
        // time it answers this.
        client
            .send(json!({"jsonrpc":"2.0","id":21,"method":"fx/turn/status","params":{"sessionId":session.id()}}))
            .await;
        let status = client.reply(json!(21)).await;
        assert_eq!(status["result"]["state"], "running", "{status}");
        assert_eq!(status["result"]["cancelRequested"], false, "{status}");
        client
            .send(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":20}}))
            .await;
        let reply = client.reply(json!(20)).await;
        assert!(
            reply["result"]["stopReason"] == "cancelled" || reply["error"]["code"] == -32800,
            "{reply}"
        );
        assert_eq!(session.ask("Continue").await.unwrap().text, "resumed");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("a peer's cancel request did not end its prompt");
}

/// A permission prompt that the turn no longer waits for is cancelled at
/// the peer under the ID the peer saw, so its dialog can close. fx's own
/// cancel notice, under fx's ID, reaches no peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permission_prompt_given_up_on_is_cancelled_at_the_peer() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = support::Model::start(|n, _| {
            if n == 0 { support::tool("approved_action", json!({})) }
            else { support::text("turn ended") }
        }).await;
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).native_tools(false).tool(ApprovedTool)
            .env("FX_PERMISSION_MODE", "ask").model("openai/gpt-5")
            .base_url(&model.url).api_key("fixture-key").build().await.unwrap();
        let session = harness.session().await.unwrap();
        let listener = harness.listen("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let mut observer = Client::connect(&listener).await;
        observer.initialize().await;
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        client.send(json!({"jsonrpc":"2.0","id":20,"method":"session/prompt","params":{
            "sessionId":session.id(),"prompt":[{"type":"text","text":"Perform approved_action"}]
        }})).await;
        let asked = loop {
            let mut line = String::new();
            assert!(client.read.read_line(&mut line).await.unwrap() > 0);
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["method"] == "session/request_permission" {
                break message["id"].clone();
            }
        };
        client.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session.id()}})).await;
        let (mut cancelled, mut replied) = (false, false);
        while !(cancelled && replied) {
            let mut line = String::new();
            assert!(client.read.read_line(&mut line).await.unwrap() > 0);
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["method"] == "$/cancel_request" {
                assert_eq!(message["params"]["requestId"], asked, "{message}");
                cancelled = true;
            } else if message["id"] == 20 {
                replied = true;
            }
        }
        observer.send(json!({"jsonrpc":"2.0","id":30,"method":"fx/turn/status","params":{"sessionId":session.id()}})).await;
        loop {
            let mut line = String::new();
            assert!(observer.read.read_line(&mut line).await.unwrap() > 0);
            let message: Value = serde_json::from_str(&line).unwrap();
            assert_ne!(message["method"], "$/cancel_request", "{message}");
            if message["id"] == 30 { break; }
        }
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    }).await.expect("the peer's permission prompt was never cancelled");
}
