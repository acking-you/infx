use infx::{Harness, json};
use std::time::Duration;
mod support;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_lifecycle_and_shared_control() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let workspace = tempfile::tempdir().unwrap();
        let first = Harness::builder(workspace.path())
            .native_tools(false)
            .build()
            .await
            .unwrap();
        let second = Harness::builder(workspace.path())
            .native_tools(false)
            .build()
            .await
            .unwrap();
        assert_ne!(first.state_dir(), second.state_dir());
        assert_eq!(first.capabilities()["protocolVersion"], 1);
        assert_eq!(first.capabilities()["agentInfo"]["name"], "infx");
        assert_eq!(
            first.capabilities()["_meta"]["infx"]["nativeRevision"],
            first.native_revision()
        );
        assert_eq!(first.bash_first(true).await.unwrap()["bashFirst"], true);
        assert_eq!(
            first
                .clone()
                .request("fx/toolMode/set", json!({"mode":"standard"}))
                .await
                .unwrap()["bashFirst"],
            false
        );
        assert!(first.request("does/not/exist", json!({})).await.is_err());
        let temporary = second.state_dir().to_path_buf();
        assert!(temporary.is_dir());
        second.shutdown().await.unwrap();
        // A host may exit as soon as shutdown returns, so the temporary
        // state directory is already gone while the handle still lives.
        assert!(!temporary.exists());
        first.shutdown().await.unwrap();
        assert!(first.list_sessions().await.is_err());
    })
    .await
    .expect("native lifecycle timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_turn_streams_and_isolates_provider_credentials() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model_a = support::Model::start(|_, _| support::text("answer A")).await;
        let model_b = support::Model::start(|_, _| support::text("answer B")).await;
        let workspace = tempfile::tempdir().unwrap();
        let a = Harness::builder(workspace.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .api_key("key-a")
            .base_url(&model_a.url)
            .build()
            .await
            .unwrap();
        let b = Harness::builder(workspace.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .api_key("key-b")
            .base_url(&model_b.url)
            .build()
            .await
            .unwrap();
        let mut events = a.subscribe();
        let session_a = a.session().await.unwrap();
        let session_b = b.session().await.unwrap();
        let (first, second) = tokio::join!(session_a.ask("hello A"), session_b.prompt("hello B"));
        let answer = first.unwrap();
        assert_eq!(answer.text, "answer A");
        assert_eq!(answer.turn.stop_reason, "end_turn");
        assert_eq!(second.unwrap().stop_reason, "end_turn");
        loop {
            let event = events.recv().await.unwrap();
            if event.params.to_string().contains("answer A") {
                break;
            }
        }
        {
            let first = model_a.requests.lock().unwrap();
            assert_eq!(first.len(), 1);
            assert!(first[0].0.contains("Bearer key-a"));
            assert!(!first[0].0.contains("key-b"));
        }
        assert!(
            model_b.requests.lock().unwrap()[0]
                .0
                .contains("Bearer key-b")
        );
        let listed = a.list_sessions().await.unwrap();
        assert!(
            listed["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|listed| listed["sessionId"] == session_a.id()),
            "{listed}"
        );
        a.shutdown().await.unwrap();
        b.shutdown().await.unwrap();
    })
    .await
    .expect("native model turn timed out");
}

/// fx sends a key only to an endpoint it accepts: https, or http on this
/// machine. Any other base URL is refused when the harness is built, with
/// the rule, instead of the key going to another endpoint.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_base_url_fx_will_not_use_is_refused_with_the_rule() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let workspace = tempfile::tempdir().unwrap();
        let build = |url: &'static str| {
            Harness::builder(workspace.path())
                .native_tools(false)
                .model("openai/gpt-5")
                .api_key("test-key")
                .base_url(url)
                .build()
        };
        let insecure = build("http://192.168.77.77:9/v1").await.err();
        let insecure = insecure
            .expect("a plain http endpoint on another machine")
            .to_string();
        assert!(insecure.contains("InsecureBaseUrl"), "{insecure}");
        assert!(insecure.contains("https"), "{insecure}");
        let invalid = build("not a url").await.err();
        let invalid = invalid.expect("text that is no URL").to_string();
        assert!(invalid.contains("InvalidBaseUrl"), "{invalid}");

        // The same rule answers a pair configured on a running harness.
        let model = support::Model::start(|_, _| support::text("answer")).await;
        let harness = Harness::builder(workspace.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .api_key("test-key")
            .base_url(&model.url)
            .build()
            .await
            .unwrap();
        let refused = harness
            .configure_provider("http://192.168.77.77:9/v1", "other-key")
            .await;
        let refused = refused.expect_err("a refused pair").to_string();
        assert!(refused.contains("https"), "{refused}");
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("base URL checks timed out");
}
