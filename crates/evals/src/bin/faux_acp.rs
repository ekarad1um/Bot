//! `faux-acp SCRIPT.json [RECORD.jsonl]`: an ACP v1 agent on stdio that plays an `evals::faux_acp::Script`,
//! queues a prompt sent during a turn as pi and Claude Code do, and copies each message it gets to RECORD.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evals::faux_acp::{Script, Step};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// What the writer task does next. Exits go through it so that everything sent before a crash is written.
enum Out {
    Line(Value),
    Exit(i32),
}

/// What turns share with the main loop: the writer, our open requests, and the next request id.
#[derive(Clone)]
struct Peer {
    out: mpsc::Sender<Out>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    next_id: Arc<Mutex<u64>>,
}

impl Peer {
    async fn send(&self, message: Value) {
        self.out
            .send(Out::Line(message))
            .await
            .expect("the writer outlives every turn");
    }

    async fn notify(&self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    /// Sends a request and waits for the client's response.
    async fn request(&self, method: &str, params: Value) -> Value {
        let id = {
            let mut next = self.next_id.lock().expect("never poisoned");
            *next += 1;
            *next
        };
        let (tx, rx) = oneshot::channel();
        self.pending.lock().expect("never poisoned").insert(id, tx);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        rx.await.unwrap_or(Value::Null)
    }
}

struct Prompt {
    id: Value,
    session: String,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(script_path) = args.first() else {
        eprintln!("usage: faux-acp SCRIPT.json [RECORD.jsonl]");
        std::process::exit(2);
    };
    let script: Script =
        serde_json::from_str(&std::fs::read_to_string(script_path).expect("script is readable"))
            .expect("script is valid");
    let mut record = args
        .get(1)
        .map(|path| std::fs::File::create(path).expect("record file is writable"));

    let (out_tx, mut out_rx) = mpsc::channel::<Out>(64);
    tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(out) = out_rx.recv().await {
            let message = match out {
                Out::Line(message) => message,
                Out::Exit(code) => std::process::exit(code),
            };
            let mut line = message.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                return;
            }
        }
    });
    let peer = Peer {
        out: out_tx,
        pending: Arc::default(),
        next_id: Arc::default(),
    };

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let select = |id: &str, category: &str, values: &[&str]| {
        let values: Vec<Value> = values
            .iter()
            .map(|v| json!({"value": v, "name": v}))
            .collect();
        json!({"id": id, "name": id, "category": category, "type": "select", "currentValue": values[0]["value"],
               "options": values})
    };
    let mut options = vec![select("mode", "mode", &["default", "plan"])];
    if script.thought_level {
        // Under the id Claude's adapter gives it: a client finds it by its category.
        options.push(select(
            "effort",
            "thought_level",
            &["low", "medium", "high"],
        ));
    }
    let (steering, system_prompt, banner) = (script.steering, script.system_prompt, script.banner);
    let steer_after = Duration::from_millis(script.steer_after_ms);
    let mut turns: VecDeque<Vec<Step>> = script.turns.into();
    let mut queue: VecDeque<Prompt> = VecDeque::new();
    let mut running: Option<CancellationToken> = None;
    let (done_tx, mut done_rx) = mpsc::channel::<()>(1);
    let mut sessions = 0u32;

    loop {
        let line = tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => line,
                _ => break,
            },
            Some(()) = done_rx.recv() => {
                running = queue.pop_front().map(|prompt| start(&peer, prompt, turns.pop_front(), done_tx.clone()));
                continue;
            }
        };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            eprintln!("faux-acp: not JSON: {line}");
            continue;
        };
        if let Some(file) = record.as_mut() {
            // One write per line: tests read this file while it grows.
            file.write_all(format!("{message}\n").as_bytes())
                .expect("record file is writable");
        }
        let id = message.get("id").cloned();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A response to one of our requests.
            if let Some(waiter) = id
                .as_ref()
                .and_then(Value::as_u64)
                .and_then(|id| peer.pending.lock().expect("never poisoned").remove(&id))
            {
                let _ = waiter.send(message);
            }
            continue;
        };
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let mut sessions = json!({"resume": {}, "close": {}});
                if system_prompt {
                    sessions["systemPrompt"] = json!({});
                }
                json!({
                    "protocolVersion": 1,
                    "agentCapabilities": {
                        "loadSession": false,
                        "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                        "mcpCapabilities": {"http": false, "sse": false},
                        "sessionCapabilities": sessions,
                    },
                    "agentInfo": {"name": "faux-acp", "version": env!("CARGO_PKG_VERSION")},
                    "authMethods": [],
                    "_meta": {"steering": {"supported": steering}},
                })
            }
            "session/new" => {
                sessions += 1;
                json!({"sessionId": format!("faux-{sessions}"), "configOptions": options})
            }
            "session/resume" | "session/close" => json!({}),
            "session/set_config_option" => {
                // A value its option does not offer is refused, as Claude's adapter refuses it.
                let option = options.iter().find(|o| o["id"] == params["configId"]);
                let values = option.and_then(|o| o["options"].as_array());
                if !values.is_some_and(|v| v.iter().any(|v| v["value"] == params["value"])) {
                    if let Some(id) = id {
                        let error = json!({"code": -32602, "message": "faux-acp: no such value"});
                        peer.send(json!({"jsonrpc": "2.0", "id": id, "error": error}))
                            .await;
                    }
                    continue;
                }
                json!({"configOptions": options})
            }
            "_session/steering" if !steering => {
                if let Some(id) = id {
                    let error = json!({"code": -32601, "message": "faux-acp: no steering"});
                    peer.send(json!({"jsonrpc": "2.0", "id": id, "error": error}))
                        .await;
                }
                continue;
            }
            "_session/steering" if running.as_ref().is_some_and(|c| !c.is_cancelled()) => {
                if !steer_after.is_zero() {
                    // Answered late: taken if its turn still runs, refused if it ended meanwhile. The rest
                    // of the agent goes on.
                    let (out, turn) = (peer.out.clone(), running.clone().expect("a turn runs"));
                    tokio::spawn(async move {
                        tokio::time::sleep(steer_after).await;
                        let outcome = match turn.is_cancelled() {
                            true => json!({"outcome": "promptRequired", "reason": "noRunningTurn"}),
                            false => json!({"outcome": "injected"}),
                        };
                        let answer = json!({"jsonrpc": "2.0", "id": id, "result": outcome});
                        let _ = out.send(Out::Line(answer)).await;
                    });
                    continue;
                }
                json!({"outcome": "injected"})
            }
            "_session/steering" => json!({"outcome": "promptRequired", "reason": "noRunningTurn"}),
            "session/cancel" => {
                if let Some(cancel) = &running {
                    cancel.cancel();
                }
                continue;
            }
            "session/prompt" => {
                let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
                let prompt = Prompt {
                    id: id.unwrap_or(Value::Null),
                    session,
                };
                if running.is_some() {
                    queue.push_back(prompt);
                } else {
                    running = Some(start(&peer, prompt, turns.pop_front(), done_tx.clone()));
                }
                continue;
            }
            _ => {
                if let Some(id) = id {
                    let error =
                        json!({"code": -32601, "message": format!("faux-acp: no method {method}")});
                    peer.send(json!({"jsonrpc": "2.0", "id": id, "error": error}))
                        .await;
                }
                continue;
            }
        };
        peer.send(json!({"jsonrpc": "2.0", "id": id, "result": result}))
            .await;
        if let (Some(text), "session/new") = (&banner, method) {
            let update = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}});
            let session = format!("faux-{sessions}");
            peer.notify(
                "session/update",
                json!({"sessionId": session, "update": update}),
            )
            .await;
        }
    }
}

/// Runs one turn in the background and answers its prompt when it ends.
fn start(
    peer: &Peer,
    prompt: Prompt,
    steps: Option<Vec<Step>>,
    done: mpsc::Sender<()>,
) -> CancellationToken {
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let peer = peer.clone();
    tokio::spawn(async move {
        let reply = match steps {
            None => {
                json!({"error": {"code": -32000, "message": "faux-acp: no scripted turn left"}})
            }
            Some(steps) => match run(&peer, &prompt.session, steps, &token).await {
                Ok(reason) => json!({"result": {"stopReason": reason}}),
                Err(message) => json!({"error": {"code": -32603, "message": message}}),
            },
        };
        let mut response = json!({"jsonrpc": "2.0", "id": prompt.id});
        response
            .as_object_mut()
            .expect("an object")
            .extend(reply.as_object().expect("an object").clone());
        // Over before it answers, so a steer that follows the answer finds no turn.
        token.cancel();
        peer.send(response).await;
        let _ = done.send(()).await;
    });
    cancel
}

/// Plays a turn's steps: its stop reason, or the message of the error it ends with.
async fn run(
    peer: &Peer,
    session: &str,
    steps: Vec<Step>,
    cancel: &CancellationToken,
) -> Result<String, String> {
    for step in steps {
        let stop = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok("cancelled".to_owned()),
            stop = play(peer, session, step) => stop,
        };
        if let Some(end) = stop {
            return end;
        }
    }
    Ok("end_turn".to_owned())
}

/// Asks permission for a tool call, offering all four option kinds, and returns the client's response.
async fn permission(peer: &Peer, session: &str, tool_call: Value) -> Value {
    let options = json!([
        {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
        {"optionId": "allow_always", "name": "Always allow", "kind": "allow_always"},
        {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
        {"optionId": "reject_always", "name": "Always reject", "kind": "reject_always"},
    ]);
    let params = json!({"sessionId": session, "toolCall": tool_call, "options": options});
    peer.request("session/request_permission", params).await
}

/// Sends text as an agent message chunk.
async fn say(peer: &Peer, session: &str, text: &str) {
    let update =
        json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}});
    peer.notify(
        "session/update",
        json!({"sessionId": session, "update": update}),
    )
    .await;
}

/// Plays one step; returns how the turn ends if the step ends it.
async fn play(peer: &Peer, session: &str, step: Step) -> Option<Result<String, String>> {
    match step {
        Step::Update(update) => {
            peer.notify(
                "session/update",
                json!({"sessionId": session, "update": update}),
            )
            .await
        }
        Step::Say(text) => say(peer, session, &text).await,
        Step::SayEnv(name) => say(peer, session, &std::env::var(name).unwrap_or_default()).await,
        Step::Sleep(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
        Step::Stderr(line) => eprintln!("{line}"),
        Step::Permission(tool_call) => {
            permission(peer, session, tool_call).await;
        }
        Step::Act { tool_call, run } => {
            let answer = permission(peer, session, tool_call).await;
            let chosen = answer["result"]["outcome"]["optionId"].as_str();
            if chosen.is_some_and(|option| option.starts_with("allow")) {
                let mut shell = std::process::Command::new("sh");
                let _ = shell.args(["-c", &run]).stdin(Stdio::null()).status();
            }
        }
        Step::Ask(question) => {
            let mut params = json!({"sessionId": session, "mode": "form"});
            params
                .as_object_mut()
                .expect("an object")
                .extend(question.as_object().cloned().unwrap_or_default());
            peer.request("elicitation/create", params).await;
        }
        Step::Hang => std::future::pending::<()>().await,
        Step::Run(command) => {
            let mut shell = std::process::Command::new("sh");
            let shell = shell.args(["-c", &command]).stdin(Stdio::null());
            let mut child = shell
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("sh runs");
            // Reaped if it ends first; it does not end with us.
            std::thread::spawn(move || child.wait());
        }
        Step::Crash(code) => {
            peer.out
                .send(Out::Exit(code))
                .await
                .expect("the writer outlives every turn");
            std::future::pending::<()>().await;
        }
        Step::Fail(message) => return Some(Err(message)),
        Step::Stop(reason) => return Some(Ok(reason)),
    }
    None
}
