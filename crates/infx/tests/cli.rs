//! `infx run` as a process: its output, its options, and its exit status.
mod support;
use infx::{Value, json};
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};

/// The variable the runs read their API key from.
const KEY: &str = "INFX_CLI_TEST_KEY";

/// Runs the CLI to its end, with `input` on its standard input.
async fn infx(args: Vec<String>, input: &'static str) -> Output {
    let run = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_infx"))
            .args(args)
            .env(KEY, "fixture-key")
            .env_remove("INFX_CLI_TEST_UNSET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    });
    tokio::time::timeout(Duration::from_secs(60), run)
        .await
        .expect("the CLI did not end")
        .unwrap()
}

/// `infx run <prompt>` against `model` in `workspace`, with more options.
/// The run ends by itself if the test's model stops answering.
fn run(prompt: &str, model: &support::Model, workspace: &Path, more: &[&str]) -> Vec<String> {
    let workspace = workspace.to_str().unwrap();
    let mut args = vec!["run", prompt, "--workspace", workspace, "--timeout", "30"];
    args.extend(["--model", "openai/gpt-5", "--base-url", &model.url]);
    args.extend(["--api-key-env", KEY]);
    args.extend(more);
    args.into_iter().map(str::to_owned).collect()
}

fn reviews(body: &Value) -> bool {
    body["tools"].to_string().contains("permission_decision")
}

/// A model whose turn is two messages around one call of `tool`: it picks
/// the second reply by the tool output in the request. It also answers the
/// review fx may ask for before it runs a command.
async fn two_messages(tool: &'static str, arguments: Value) -> support::Model {
    support::Model::start(move |_, body| {
        if reviews(body) {
            support::tool(
                "permission_decision",
                json!({"risk":"low","decision":"clear","rationale":"explicit test request"}),
            )
        } else if !body["input"].to_string().contains("function_call_output") {
            support::text_then_tool("Looking.", tool, arguments.clone())
        } else {
            support::text("Found it.")
        }
    })
    .await
}

fn workspace() -> tempfile::TempDir {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("notes.txt"), "Atlas ships in May.\n").unwrap();
    workspace
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

fn lines(stdout: &[u8]) -> Vec<Value> {
    text(stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|_| panic!("not JSON: {line}")))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_output_keeps_a_turns_messages_apart() {
    let model = two_messages("read_file", json!({"path":"notes.txt"})).await;
    let workspace = workspace();
    let output = infx(run("Read the notes", &model, workspace.path(), &[]), "").await;
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Looking.\n\nFound it.\n");
    assert_eq!(text(&output.stderr), "");
    let requests = model.requests.lock().unwrap();
    let last = requests.last().unwrap().1["input"].to_string();
    assert!(last.contains("Atlas ships in May."), "{last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn json_output_ends_with_one_result_line() {
    let model = two_messages("read_file", json!({"path":"notes.txt"})).await;
    let workspace = workspace();
    let args = run(
        "Read the notes",
        &model,
        workspace.path(),
        &["--output", "json"],
    );
    let output = infx(args, "").await;
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stderr), "");
    let lines = lines(&output.stdout);
    let (result, events) = lines.split_last().unwrap();
    assert!(
        events.iter().all(|line| line["type"] == "event"),
        "{events:?}"
    );
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0]["sequence"].as_u64() < pair[1]["sequence"].as_u64())
    );
    assert_eq!(result["type"], "result");
    assert_eq!(result["turn"]["stopReason"], "end_turn");
    assert_eq!(result["text"], "Looking.\n\nFound it.");
    assert_eq!(result["missedEvents"], 0);
    let updates = || events.iter().map(|line| &line["params"]["update"]);
    let mut messages: Vec<_> = updates()
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .map(|update| update["messageId"].as_str().unwrap())
        .collect();
    messages.dedup();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(updates().any(|update| update["sessionUpdate"] == "tool_call"));
    // The CLI subscribes before it creates the session, so the stream holds
    // the update fx sends ahead of the `session/new` reply.
    assert!(updates().any(|update| update["sessionUpdate"] == "available_commands_update"));
    assert!(
        events
            .iter()
            .all(|line| line["params"]["sessionId"] == result["sessionId"])
    );
    assert!(
        result["sessionId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_access_makes_no_reviewer_request() {
    let command = json!({"cmd":"echo infx-cli-full-access","login":false});
    let model = two_messages("exec_command", command).await;
    let workspace = workspace();
    let args = run(
        "Print a line with echo",
        &model,
        workspace.path(),
        &["--permission-mode", "full-access"],
    );
    let output = infx(args, "").await;
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Looking.\n\nFound it.\n");
    let requests = model.requests.lock().unwrap();
    assert!(requests.iter().all(|(_, body)| !reviews(body)));
    assert_eq!(requests.len(), 2);
    let last = requests.last().unwrap().1["input"].to_string();
    assert!(last.contains("infx-cli-full-access"), "{last}");
}

/// The key's variable is in the CLI's own environment, which the agent's
/// commands inherit. The CLI blanks it for them, and `--env` reaches them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_gets_env_values_and_not_the_api_key() {
    let command = "echo \"key=[${INFX_CLI_TEST_KEY-unset}] app=[${INFX_CLI_TEST_APP-unset}]\"";
    let model = two_messages("exec_command", json!({"cmd":command,"login":false})).await;
    let workspace = workspace();
    let args = run(
        "Print the variables",
        &model,
        workspace.path(),
        &[
            "--permission-mode",
            "full-access",
            "--env",
            "INFX_CLI_TEST_APP=on",
        ],
    );
    let output = infx(args, "").await;
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    let requests = model.requests.lock().unwrap();
    let last = requests.last().unwrap().1["input"].to_string();
    assert!(last.contains("key=[] app=[on]"), "{last}");
    assert!(!last.contains("fixture-key"), "{last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_command_line_exits_2_and_prints_nothing_on_stdout() {
    for args in [
        vec!["run"],
        vec!["run", "hi", "--output", "xml"],
        vec!["run", "hi", "--timeout", "0"],
        vec!["acp", "--output", "json"],
        vec!["frobnicate"],
    ] {
        let line = args.join(" ");
        let output = infx(args.into_iter().map(str::to_owned).collect(), "").await;
        assert_eq!(output.status.code(), Some(2), "{line}");
        assert_eq!(text(&output.stdout), "", "{line}");
        assert!(text(&output.stderr).starts_with("infx: "), "{line}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_of_a_dash_is_read_from_standard_input() {
    let model = support::Model::start(|_, _| support::text("Piped.")).await;
    let workspace = workspace();
    let args = run("-", &model, workspace.path(), &["--no-native-tools"]);
    let output = infx(args, "\n  Summarize the piped notes.\n\n").await;
    assert_eq!(output.status.code(), Some(0), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "Piped.\n");
    {
        let requests = model.requests.lock().unwrap();
        let sent = requests[0].1["input"].to_string();
        assert!(sent.contains("Summarize the piped notes."), "{sent}");
    }
    // Nothing to send is a failure of the run, not of the command line.
    let args = run("-", &model, workspace.path(), &["--output", "json"]);
    let output = infx(args, " \n").await;
    assert_eq!(output.status.code(), Some(1));
    let lines = lines(&output.stdout);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["type"], "error");
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_start_ends_json_output_with_one_error_line() {
    let workspace = workspace();
    let workspace = workspace.path().to_str().unwrap();
    let args = ["run", "hi", "--workspace", workspace, "--output", "json"];
    let args = args
        .into_iter()
        .chain(["--api-key-env", "INFX_CLI_TEST_UNSET"]);
    let output = infx(args.map(str::to_owned).collect(), "").await;
    assert_eq!(output.status.code(), Some(1));
    let message = "environment variable INFX_CLI_TEST_UNSET is unset or not UTF-8";
    assert_eq!(
        lines(&output.stdout),
        [json!({"type":"error","message":message})]
    );
    assert_eq!(text(&output.stderr), format!("infx: {message}\n"));
}
