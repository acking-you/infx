#![allow(dead_code)]
pub mod acp;
use infx::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

/// What the scripted model answers a request with.
pub enum Reply {
    /// HTTP 200 with these Responses events as a stream.
    Events(Vec<Value>),
    /// This HTTP status with an error body, as a gateway sends one.
    Status(u16),
}
impl From<Vec<Value>> for Reply {
    fn from(events: Vec<Value>) -> Self {
        Self::Events(events)
    }
}

pub struct Model {
    pub url: String,
    pub requests: Arc<Mutex<Vec<(String, Value)>>>,
    task: JoinHandle<()>,
}
impl Model {
    pub async fn start<R: Into<Reply>>(
        reply: impl Fn(usize, &Value) -> R + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let reply = Arc::new(reply);
        let count = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = connections.join_next(), if !connections.is_empty() => {},
                    socket = listener.accept() => {
                        let (mut socket, _) = socket.unwrap();
                        let requests = recorded.clone();
                        let reply = reply.clone();
                        let count = count.clone();
                        connections.spawn(async move {
                            let mut bytes = Vec::new();
                            let mut buffer = [0; 4096];
                            let header_end = loop {
                                let n = socket.read(&mut buffer).await.unwrap();
                                if n == 0 { return; }
                                bytes.extend_from_slice(&buffer[..n]);
                                assert!(bytes.len() < 8 * 1024 * 1024);
                                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") { break end + 4; }
                            };
                            let headers = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
                            let length = headers.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse::<usize>().unwrap())).unwrap_or(0);
                            while bytes.len() < header_end + length {
                                let n = socket.read(&mut buffer).await.unwrap();
                                if n == 0 { return; }
                                bytes.extend_from_slice(&buffer[..n]);
                            }
                            let (status, kind, body) = if headers.starts_with("GET ") {
                                (200, "application/json", json!({"data":[{"id":"gpt-5","object":"model","owned_by":"openai"}]}).to_string())
                            } else {
                                let body: Value = serde_json::from_slice(&bytes[header_end..header_end+length]).unwrap();
                                let answer = reply(count.fetch_add(1, Ordering::SeqCst), &body).into();
                                requests.lock().unwrap().push((headers, body));
                                match answer {
                                    Reply::Events(events) => (200, "text/event-stream", events.into_iter().map(|event| format!("data: {event}\n\n")).collect::<String>() + "data: [DONE]\n\n"),
                                    Reply::Status(status) => (status, "application/json", json!({"error":{"message":"scripted gateway failure","type":"server_error"}}).to_string()),
                                }
                            };
                            let response = format!("HTTP/1.1 {status} Scripted\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                            let _ = socket.write_all(response.as_bytes()).await;
                        });
                    }
                }
            }
        });
        Self {
            url,
            requests,
            task,
        }
    }
}
impl Drop for Model {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn completed() -> Value {
    json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":3,"output_tokens":5,"total_tokens":8}}})
}
pub fn text(value: &str) -> Vec<Value> {
    vec![
        json!({"type":"response.output_text.delta","item_id":"answer_1","output_index":0,"content_index":0,"delta":value}),
        completed(),
    ]
}
pub fn tool(name: &str, arguments: Value) -> Vec<Value> {
    tool_call("call_1", name, arguments)
}
/// A reply that calls a tool under `call_id`, for a turn that calls tools in
/// more than one step.
pub fn tool_call(call_id: &str, name: &str, arguments: Value) -> Vec<Value> {
    vec![
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"item_1","call_id":call_id,"name":name}}),
        json!({"type":"response.function_call_arguments.done","item_id":"item_1","call_id":call_id,"output_index":0,"arguments":arguments.to_string()}),
        completed(),
    ]
}
/// A reply that says `text` and then calls a tool, so the turn's next reply
/// is a second agent message.
pub fn text_then_tool(text: &str, name: &str, arguments: Value) -> Vec<Value> {
    vec![
        json!({"type":"response.output_text.delta","item_id":"answer_1","output_index":0,"content_index":0,"delta":text}),
        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","id":"item_1","call_id":"call_1","name":name}}),
        json!({"type":"response.function_call_arguments.done","item_id":"item_1","call_id":"call_1","output_index":1,"arguments":arguments.to_string()}),
        completed(),
    ]
}

/// The outputs of the tool calls in a model request, oldest first, each as
/// its JSON text.
pub fn tool_outputs(body: &Value) -> Vec<String> {
    let items = body["input"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    items
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .map(|item| item["output"].to_string())
        .collect()
}

/// Whether a model request is the safety review of an action, not a step of
/// the turn.
pub fn is_review(body: &Value) -> bool {
    body["tools"].to_string().contains("permission_decision")
}

/// The reply that clears an action in the safety review.
pub fn cleared() -> Vec<Value> {
    tool(
        "permission_decision",
        json!({"risk":"low","decision":"clear","rationale":"explicit test request"}),
    )
}

/// A fake model that runs `command` once and then answers with the output it saw.
pub async fn running(command: &'static str) -> Model {
    Model::start(move |_, body| {
        if is_review(body) {
            cleared()
        } else if let Some(output) = tool_outputs(body).first() {
            text(&format!("seen {output}"))
        } else {
            tool("exec_command", json!({"cmd":command,"login":false}))
        }
    })
    .await
}

/// The requests of the turn itself, without the safety review's.
pub fn turn_requests(model: &Model) -> Vec<Value> {
    let requests = model.requests.lock().unwrap();
    requests
        .iter()
        .filter(|(_, body)| !is_review(body))
        .map(|(_, body)| body.clone())
        .collect()
}
