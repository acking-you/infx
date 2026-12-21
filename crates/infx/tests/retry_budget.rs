//! `Builder::retry_budget` bounds how long fx resends a model request that
//! fails for a reason that is not the request's fault, here a gateway that
//! answers every request with HTTP 503.
use infx::{Harness, Result, json};
use std::time::Duration;
mod support;
use support::{Model, Reply};

/// A model behind a gateway that is down.
async fn unavailable() -> Model {
    Model::start(|_, _| Reply::Status(503)).await
}

/// Builds a harness on `model` with `budget`, asks once, and shuts it down.
async fn ask_with_budget(model: &Model, budget: Duration) -> Result<infx::Answer> {
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::builder(workspace.path())
        .native_tools(false)
        .model("openai/gpt-5")
        .api_key("test-key")
        .base_url(&model.url)
        .retry_budget(budget)
        .build()
        .await?;
    let answer = async { harness.session().await?.ask("hello").await }.await;
    harness.shutdown().await?;
    answer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_retry_budget_ends_a_failing_turn_after_one_request() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = unavailable().await;
        let answer = ask_with_budget(&model, Duration::ZERO).await.unwrap();
        assert!(answer.text.contains("HTTP 503"), "{}", answer.text);
        assert_eq!(answer.turn.stop_reason, "refusal");
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    })
    .await
    .expect("a turn with no retry budget did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_retry_budget_resends_within_it_and_then_ends_the_turn() {
    // Without the budget the default, five minutes, would outlast the test.
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = unavailable().await;
        let answer = ask_with_budget(&model, Duration::from_millis(1_500))
            .await
            .unwrap();
        assert!(answer.text.contains("HTTP 503"), "{}", answer.text);
        assert_eq!(answer.turn.stop_reason, "refusal");
        // fx waits at most 1 s before the first resend, which fits 1.5 s, and
        // at least 1.6 s before the second, which does not.
        assert_eq!(model.requests.lock().unwrap().len(), 2);
    })
    .await
    .expect("a turn with a short retry budget did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_retry_budget_ends_a_turn_whose_stream_reports_a_server_error_with_an_error() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let model = Model::start(|_, _| {
            vec![
                json!({"type":"response.failed","response":{"status":"failed","error":{"code":"server_error","message":"upstream failed"}}}),
            ]
        })
        .await;
        let error = ask_with_budget(&model, Duration::ZERO)
            .await
            .expect_err("the turn succeeded");
        assert!(matches!(error, infx::Error::Rpc(_)), "{error}");
        assert_eq!(model.requests.lock().unwrap().len(), 1);
    })
    .await
    .expect("a turn whose stream fails did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_zero_retry_budget_ends_a_turn_whose_gateway_refuses_connections_with_an_error() {
    // fx takes a refused connection for a network that is down and would
    // retry it for the default five minutes.
    tokio::time::timeout(Duration::from_secs(30), async {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", closed.local_addr().unwrap());
        drop(closed);
        let workspace = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path())
            .native_tools(false)
            .model("openai/gpt-5")
            .api_key("test-key")
            .base_url(&url)
            .retry_budget(Duration::ZERO)
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let error = session
            .prompt("hello")
            .await
            .expect_err("the turn succeeded");
        assert!(matches!(error, infx::Error::Rpc(_)), "{error}");
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("a turn whose gateway refuses connections did not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_budget_longer_than_a_day_is_refused_at_build() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let workspace = tempfile::tempdir().unwrap();
        for budget in [Duration::from_millis(86_400_001), Duration::MAX] {
            let error = Harness::builder(workspace.path())
                .native_tools(false)
                .retry_budget(budget)
                .build()
                .await
                .err()
                .expect("a budget over a day was accepted");
            let message = error.to_string();
            assert!(message.contains("InvalidRetryBudget"), "{message}");
            assert!(message.contains("86400000"), "{message}");
        }
    })
    .await
    .expect("refusing a retry budget timed out");
}
