//! The loopback listener: binding, its token handshake, and its limits.
mod support;
use infx::{Harness, Value, json};
use std::time::Duration;
use support::acp::Client;
use tokio::io::AsyncBufReadExt;

#[tokio::test]
async fn listener_refuses_non_loopback_bind() {
    let root = tempfile::tempdir().unwrap();
    let harness = Harness::builder(root.path()).build().await.unwrap();
    assert!(harness.listen("0.0.0.0:0".parse().unwrap()).await.is_err());
    harness.shutdown().await.unwrap();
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
    // More idle connections than may wait for a token at once.
    let mut idle = Vec::new();
    for _ in 0..70 {
        idle.push(Client::connect_raw(listener.local_addr()).await);
    }
    // Well before the idle connections time out, the token gets in.
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut client = Client::connect(&listener).await;
        client.initialize().await;
    })
    .await
    .expect("idle connections locked out a client with the token");
    // The oldest idle connection made room for the newer ones.
    let oldest = &mut idle[0];
    let closed = tokio::time::timeout(Duration::from_secs(2), read_to_eof(oldest)).await;
    assert_eq!(closed.expect("the oldest idle connection stayed open"), "");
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
