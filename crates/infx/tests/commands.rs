//! What a command the agent runs gets from the engine, and what the engine
//! gives back: the host's home and environment without the harness's own
//! state directory and credentials, no input, a result that keeps the exit
//! status and both ends of a long output, and a bounded stream of updates.
mod support;
use infx::{Harness, Value};
use std::time::Duration;

/// Runs one turn whose command is `command` and returns the result the
/// engine gave the model for it, with the harness's events of the turn.
async fn run(command: &'static str) -> (Value, Vec<infx::Event>) {
    let model = support::running(command).await;
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::builder(workspace.path())
        .model("openai/gpt-5")
        .base_url(&model.url)
        .api_key("test-key")
        .build()
        .await
        .unwrap();
    // Nothing reads the events during the turn: they must fit the queue.
    let mut events = harness.subscribe();
    let session = harness.session().await.unwrap();
    session.ask("Run the command").await.unwrap();
    let mut seen = Vec::new();
    while let Some(event) = events.try_recv().expect("the turn's events fit the queue") {
        seen.push(event);
    }
    harness.shutdown().await.unwrap();
    let requests = support::turn_requests(&model);
    let outputs = support::tool_outputs(requests.last().unwrap());
    let text: String = serde_json::from_str(&outputs[0]).unwrap();
    (serde_json::from_str(&text).unwrap(), seen)
}

/// A command without a terminal has no input: a program that reads its
/// input to the end gets the end at once instead of waiting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_that_reads_its_input_ends_at_once() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let (result, _) = run("cat; echo \"after-cat rc=$?\"").await;
        assert_eq!(result["exit_code"], 0, "{result}");
        assert_eq!(result["output"], "after-cat rc=0\n", "{result}");
    })
    .await
    .expect("command turn timed out");
}

/// A long output reaches the model with its start, its end, and the exit
/// status, and the client gets the output in a few updates, not one for
/// every chunk the command wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_output_keeps_both_ends_and_the_exit_status() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let (result, events) = run("seq 1 30000; echo LAST_LINE; exit 3").await;
        assert_eq!(result["exit_code"], 3, "{result}");
        let output = result["output"].as_str().unwrap();
        assert!(output.starts_with("1\n2\n3\n"), "{output}");
        assert!(output.ends_with("30000\nLAST_LINE\n"), "{output}");
        assert!(output.contains("bytes omitted"), "{output}");
        assert!(output.len() < 20_000, "{}", output.len());

        let updates = events
            .iter()
            .filter(|event| event.params["update"]["sessionUpdate"] == "tool_call_update")
            .count();
        assert!((1..50).contains(&updates), "{updates} tool call updates");
    })
    .await
    .expect("command turn timed out");
}

/// A command keeps the home of the host application. The harness's state
/// directory, its key and its endpoint are the engine's alone, and so is a
/// builder variable with a provider prefix such as `OPENAI_`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_keeps_the_hosts_home_and_gets_no_credentials() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let model = support::running(
            "printf 'home=%s key=%s url=%s app=%s project=%s end\\n' \"$HOME\" \
             \"${OPENAI_API_KEY-unset}\" \"${FX_RESPONSES_BASE_URL-unset}\" \
             \"${APP_SETTING-unset}\" \"${OPENAI_PROJECT-unset}\"",
        )
        .await;
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let harness = Harness::builder(workspace.path())
            .state_dir(state.path())
            .env("APP_SETTING", "on")
            .env("OPENAI_PROJECT", "engine-only")
            .model("openai/gpt-5")
            .base_url(&model.url)
            .api_key("test-key")
            .build()
            .await
            .unwrap();
        let session = harness.session().await.unwrap();
        let text = session.ask("Print the environment").await.unwrap().text;
        assert!(
            text.contains("key=unset url=unset app=on project=unset end"),
            "{text}"
        );
        let state_name = state.path().file_name().unwrap().to_str().unwrap();
        assert!(!text.contains(state_name), "{text}");
        // Windows sets no HOME; Git Bash derives its own from the profile.
        #[cfg(unix)]
        if let Ok(home) = std::env::var("HOME") {
            assert!(text.contains(&format!("home={home} key=")), "{text}");
        }
        harness.shutdown().await.unwrap();
    })
    .await
    .expect("command turn timed out");
}
