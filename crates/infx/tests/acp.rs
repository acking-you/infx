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
async fn listener_refuses_non_loopback_bind() {
    let root = tempfile::tempdir().unwrap();
    let harness = Harness::builder(root.path()).build().await.unwrap();
    assert!(harness.listen("0.0.0.0:0".parse().unwrap()).await.is_err());
    harness.shutdown().await.unwrap();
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
    let mut reply = None;
    loop {
        let mut line = String::new();
        if client.read.read_line(&mut line).await.unwrap() == 0 {
            return reply.expect("connection closed without the reply");
        }
        let message: Value = serde_json::from_str(&line).unwrap();
        if message["id"] == id {
            reply = Some(message);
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
        let reply = reply_then_eof(&mut client, json!(20)).await;
        assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
        assert_eq!(session.status().await.unwrap()["state"], "idle");
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    }).await.expect("replies after end of input timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_permission_prompt_to_a_peer_whose_input_ended_fails_instead_of_waiting() {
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

/// Reads until the server closes the connection and returns what it sent.
async fn read_to_eof(client: &mut Client) -> String {
    let mut sent = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut client.read, &mut sent)
        .await
        .unwrap();
    sent
}

#[tokio::test]
async fn listener_closes_connections_without_its_token() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).build().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let initialize =
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}});

        // Plain ACP with no token first. The client learns why it is closed.
        let mut plain = Client::connect_raw(listener.local_addr()).await;
        plain.send(initialize.clone()).await;
        assert_refused(&read_to_eof(&mut plain).await);

        // A wrong token, even of the right length.
        let wrong = "0".repeat(listener.token().len());
        assert_ne!(wrong, listener.token());
        let mut guess = Client::connect_raw(listener.local_addr()).await;
        guess
            .send(json!({"jsonrpc":"2.0","method":"infx/authenticate","params":{"token":wrong}}))
            .await;
        guess.send(initialize).await;
        assert_refused(&read_to_eof(&mut guess).await);

        // A first line longer than the handshake reads.
        let mut long = Client::connect_raw(listener.local_addr()).await;
        long.send(json!({"padding":"x".repeat(2048)})).await;
        assert_refused(&read_to_eof(&mut long).await);

        // The right token still works afterwards.
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("listener authentication timed out");
}

/// Checks that the server sent exactly one JSON-RPC error with a null ID.
fn assert_refused(sent: &str) {
    let refusal: Value = serde_json::from_str(sent.trim_end()).expect(sent);
    assert_eq!(refusal["id"], Value::Null, "{sent}");
    assert!(refusal["error"]["message"].is_string(), "{sent}");
    assert!(
        sent.ends_with('\n') && sent.matches('\n').count() == 1,
        "{sent}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_connections_do_not_lock_out_a_client_with_the_token() {
    let root = tempfile::tempdir().unwrap();
    let harness = Harness::builder(root.path()).build().await.unwrap();
    let listener = harness
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    // More idle connections than the listener serves at once.
    let mut idle = Vec::new();
    for _ in 0..40 {
        idle.push(Client::connect_raw(listener.local_addr()).await);
    }
    // Well before the idle connections time out, the token gets in.
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
    })
    .await
    .expect("idle connections locked out a client with the token");
    drop(idle);
    listener.shutdown().await.unwrap();
    harness.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_past_the_connection_cap_is_told_so() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let root = tempfile::tempdir().unwrap();
        let harness = Harness::builder(root.path()).build().await.unwrap();
        let listener = harness
            .listen("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let mut served = Vec::new();
        for _ in 0..32 {
            let mut client = Client::connect(&listener).await;
            client.initialize().await;
            served.push(client);
        }
        let mut late = Client::connect(&listener).await;
        let sent = read_to_eof(&mut late).await;
        assert_refused(&sent);
        assert!(sent.contains("too many connections"), "{sent}");
        // A served client leaving makes room again.
        drop(served.pop());
        let mut client = loop {
            let mut client = Client::connect(&listener).await;
            client.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}})).await;
            let mut line = String::new();
            client.read.read_line(&mut line).await.unwrap();
            if !line.contains("too many connections") {
                assert!(line.contains("protocolVersion"), "{line}");
                break client;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        client.finish().await;
        drop(served);
        listener.shutdown().await.unwrap();
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("the connection cap test timed out");
}

#[tokio::test]
async fn a_listener_removes_only_its_own_token_file() {
    let root = tempfile::tempdir().unwrap();
    let harness = Harness::builder(root.path()).build().await.unwrap();
    let first = harness
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let second = harness
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let path = root.path().join("acp.token");
    first.write_token_file(&path).unwrap();
    second.write_token_file(&path).unwrap();
    first.remove_token_file(&path).unwrap();
    assert_eq!(infx::acp::read_token_file(&path).unwrap(), second.token());
    second.remove_token_file(&path).unwrap();
    assert!(!path.exists());
    second.remove_token_file(&path).unwrap();
    first.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
    harness.shutdown().await.unwrap();
}

#[tokio::test]
async fn each_listener_has_its_own_token_and_writes_it_privately() {
    let root = tempfile::tempdir().unwrap();
    let harness = Harness::builder(root.path()).build().await.unwrap();
    let first = harness
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let second = harness
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    assert_ne!(first.token(), second.token());
    let path = root.path().join("acp.token");
    first.write_token_file(&path).unwrap();
    assert_eq!(infx::acp::read_token_file(&path).unwrap(), first.token());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    first.shutdown().await.unwrap();
    second.shutdown().await.unwrap();
    harness.shutdown().await.unwrap();
}
