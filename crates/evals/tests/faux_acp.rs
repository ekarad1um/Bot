//! `faux-acp` speaks ACP v1 on stdio: updates, permission and form questions, queued prompts, cancel and crash.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

struct Agent {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Agent {
    fn spawn(script: &Value, dir: &PathBuf) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let script_path = dir.join("script.json");
        std::fs::write(&script_path, script.to_string()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_faux-acp"))
            .arg(&script_path)
            .arg(dir.join("record.jsonl"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("faux-acp starts");
        let stdin = child.stdin.take().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Agent {
            child,
            stdin,
            lines,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
    }

    async fn answer(&mut self, request: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
            .await;
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("faux-acp answers within 5 s")
            .unwrap()
            .expect("faux-acp is still running");
        serde_json::from_str(&line).unwrap()
    }
}

fn scratch(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("bot-faux-acp-{tag}-{}", std::process::id()))
}

fn text(update: &Value) -> &str {
    assert_eq!(update["method"], "session/update", "{update}");
    update["params"]["update"]["content"]["text"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn a_scripted_session() {
    let chunk = |text: &str| json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}});
    let script = json!({"turns": [
        [
            chunk("hello"),
            {"update": {"sessionUpdate": "plan", "entries": [{"content": "look", "priority": "high", "status": "in_progress"}]}},
            {"permission": {"toolCallId": "t1", "title": "Run ls", "kind": "execute"}},
            {"ask": {"message": "Which city?", "requestedSchema": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}},
            {"stop": "end_turn"}
        ],
        [chunk("working"), "hang"],
        [chunk("last words"), {"crash": 3}]
    ]});
    let dir = scratch("session");
    let mut agent = Agent::spawn(&script, &dir);

    agent
        .call(
            1,
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {"elicitation": {"form": {}}}}),
        )
        .await;
    let init = agent.recv().await;
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], 1);
    assert!(init["result"]["agentCapabilities"]["sessionCapabilities"]["close"].is_object());
    agent
        .call(2, "session/new", json!({"cwd": "/tmp", "mcpServers": []}))
        .await;
    let session = agent.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let prompt =
        |text: &str| json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]});

    agent.call(3, "session/prompt", prompt("go")).await;
    assert_eq!(text(&agent.recv().await), "hello");
    assert_eq!(
        agent.recv().await["params"]["update"]["sessionUpdate"],
        "plan"
    );
    let permission = agent.recv().await;
    assert_eq!(permission["method"], "session/request_permission");
    assert_eq!(permission["params"]["sessionId"], session.as_str());
    assert_eq!(permission["params"]["toolCall"]["toolCallId"], "t1");
    assert_eq!(permission["params"]["options"].as_array().unwrap().len(), 4);
    agent
        .answer(
            &permission,
            json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}),
        )
        .await;
    let question = agent.recv().await;
    assert_eq!(question["method"], "elicitation/create");
    assert_eq!(question["params"]["mode"], "form");
    assert_eq!(question["params"]["message"], "Which city?");
    agent
        .answer(
            &question,
            json!({"action": "accept", "content": {"city": "Tokyo"}}),
        )
        .await;
    let done = agent.recv().await;
    assert_eq!(
        (done["id"].as_u64(), done["result"]["stopReason"].as_str()),
        (Some(3), Some("end_turn"))
    );

    // Turn 2 hangs; the prompt sent meanwhile waits in the agent's queue until cancel ends turn 2.
    agent.call(4, "session/prompt", prompt("work")).await;
    assert_eq!(text(&agent.recv().await), "working");
    agent.call(5, "session/prompt", prompt("and then")).await;
    let early = tokio::time::timeout(Duration::from_millis(200), agent.lines.next_line()).await;
    assert!(
        early.is_err(),
        "nothing arrives while turn 2 hangs: {early:?}"
    );
    agent
        .send(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        )
        .await;
    let cancelled = agent.recv().await;
    assert_eq!(
        (
            cancelled["id"].as_u64(),
            cancelled["result"]["stopReason"].as_str()
        ),
        (Some(4), Some("cancelled"))
    );

    // Turn 3 says its last words and crashes without answering prompt 5.
    assert_eq!(text(&agent.recv().await), "last words");
    assert_eq!(agent.lines.next_line().await.unwrap(), None);
    assert_eq!(agent.child.wait().await.unwrap().code(), Some(3));

    let record = std::fs::read_to_string(dir.join("record.jsonl")).unwrap();
    let received: Vec<Value> = record
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        received
            .iter()
            .any(|m| m["result"]["outcome"]["optionId"] == "allow_once")
    );
    assert!(
        received
            .iter()
            .any(|m| m["result"]["content"]["city"] == "Tokyo")
    );
    assert_eq!(
        received
            .iter()
            .filter(|m| m["method"] == "session/prompt")
            .count(),
        3
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn unknown_methods_and_unscripted_prompts_are_errors() {
    let dir = scratch("errors");
    let mut agent = Agent::spawn(&json!({"turns": []}), &dir);
    agent
        .call(
            1,
            "session/set_mode",
            json!({"sessionId": "faux-1", "modeId": "x"}),
        )
        .await;
    assert_eq!(agent.recv().await["error"]["code"], -32601);
    agent
        .call(
            2,
            "session/prompt",
            json!({"sessionId": "faux-1", "prompt": []}),
        )
        .await;
    let reply = agent.recv().await;
    assert_eq!(reply["id"], 2);
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no scripted turn"),
        "{reply}"
    );
    drop(agent.stdin);
    assert_eq!(
        agent.child.wait().await.unwrap().code(),
        Some(0),
        "closing stdin ends the agent"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
