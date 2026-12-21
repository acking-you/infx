//! The engine never starts its host program a second time.
//!
//! fx's own binary supervises some commands through a second copy of
//! itself. Inside a host application that copy would be the application.
//! This test is its own host (`harness = false`): a second start arrives in
//! `main` with fx's internal token as an argument and leaves a marker file.
mod support;
use infx::{Harness, PermissionMode, json};
use std::{path::PathBuf, time::Duration};

fn marker() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("host-process-started-again")
}

/// Runs one turn in auto mode whose command, a routine one in the shell fx
/// picks, takes fx's path without a safety review.
async fn routine_command_turn() {
    let model = support::Model::start(|_, body| {
        if support::is_review(body) {
            support::cleared()
        } else if support::tool_outputs(body).is_empty() {
            support::tool("exec_command", json!({"cmd":"git status --short"}))
        } else {
            support::text("done")
        }
    })
    .await;
    let workspace = tempfile::tempdir().unwrap();
    let harness = Harness::builder(workspace.path())
        .permission_mode(PermissionMode::Auto)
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
        .ask("Show the status")
        .await;
    assert_eq!(answer.unwrap().text, "done");
    harness.shutdown().await.unwrap();
}

fn main() {
    let started_again: Vec<String> = std::env::args()
        .skip(1)
        .filter(|argument| argument.starts_with("__fx_"))
        .collect();
    if !started_again.is_empty() {
        let _ = std::fs::write(marker(), started_again.join("\n"));
        std::process::exit(9);
    }
    let _ = std::fs::remove_file(marker());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), routine_command_turn())
            .await
            .expect("routine command turn timed out");
    });
    let token = std::fs::read_to_string(marker()).ok();
    assert_eq!(token, None, "the engine started its host program again");
    println!("test the_engine_never_starts_its_host_again ... ok");
}
