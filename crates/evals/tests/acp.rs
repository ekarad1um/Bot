//! The ACP client against `faux-acp` as a real process: the handshake and a turn's updates, permission
//! answers from a profile, a question answered through its form, steering, cancelling, a crash, and a stop
//! that leaves no process behind.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use acp::wire::{
    Content, Notification, PermissionRequest, Question, Steered, StopReason, ToolKind, Update,
};
use acp::{Agent, Incoming, Launch, Process, RpcError};
use serde_json::{Value, json};
use tokio::sync::mpsc;

struct Faux {
    agent: Agent,
    process: Process,
    incoming: mpsc::Receiver<Incoming>,
    dir: PathBuf,
    session: String,
}

async fn start(name: &str, script: Value) -> Faux {
    let dir = std::env::temp_dir().join(format!("acp-faux-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    std::fs::write(dir.join("script.json"), script.to_string()).unwrap();
    let path = |name: &str| dir.join(name).display().to_string();
    let command = [
        env!("CARGO_BIN_EXE_faux-acp").to_owned(),
        path("script.json"),
        path("record.jsonl"),
    ];
    let stderr = dir.join("stderr");
    let launch = Launch {
        command: &command,
        cwd: &dir,
        env: &[],
        stderr: &stderr,
    };
    let (process, rpc, incoming) = acp::spawn(&launch).unwrap();
    let agent = Agent::initialize(rpc).await.unwrap();
    let session = agent
        .new_session(&dir, &[], Some("Report back."))
        .await
        .unwrap();
    Faux {
        agent,
        process,
        incoming,
        dir,
        session: session.session_id,
    }
}

impl Faux {
    /// Everything the client has sent, as the agent recorded it.
    fn sent(&self) -> Vec<Value> {
        let record = std::fs::read_to_string(self.dir.join("record.jsonl")).unwrap();
        // Whole lines only: the agent may be writing the last one.
        record[..record.rfind('\n').map_or(0, |n| n + 1)]
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The next message the agent sent on its own.
    async fn next(&mut self) -> Incoming {
        tokio::time::timeout(Duration::from_secs(5), self.incoming.recv())
            .await
            .expect("a message within 5 s")
            .expect("the agent is still connected")
    }

    /// Stops the agent and checks that nothing of it is left.
    async fn stop(mut self) {
        let group = self.process.id();
        self.process.stop(Duration::from_secs(5)).await.unwrap();
        let started = Instant::now();
        while members(group) > 0 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "group {group} outlived its stop"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn members(group: i32) -> usize {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pgid="])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter(|l| l.trim().parse() == Ok(group))
        .count()
}

fn update(incoming: Incoming) -> Update {
    match incoming {
        Incoming::Notification { method, params } if method == "session/update" => {
            serde_json::from_value::<Notification>(params)
                .unwrap()
                .update
        }
        other => panic!("an update, got {other:?}"),
    }
}

fn say(text: &str) -> Value {
    json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}})
}

#[tokio::test]
async fn a_turn_streams_its_updates_then_ends() {
    let plan = json!({"update": {"sessionUpdate": "plan",
                                 "entries": [{"content": "Look", "priority": "high", "status": "in_progress"}]}});
    let mut faux = start(
        "turn",
        json!({"turns": [[say("Hello"), plan, {"stop": "end_turn"}]]}),
    )
    .await;
    let can = &faux.agent.can;
    assert!(
        can.steering && can.system_prompt && can.close && can.resume,
        "{can:?}"
    );
    faux.agent
        .set_option(&faux.session, "mode", "plan")
        .await
        .unwrap();
    let stop = faux
        .agent
        .prompt(&faux.session, "Say hello.")
        .await
        .unwrap();
    assert_eq!(stop, StopReason::EndTurn);
    let hello = Update::AgentMessageChunk {
        content: Content::Text {
            text: "Hello".into(),
        },
    };
    assert_eq!(update(faux.next().await), hello);
    assert!(matches!(update(faux.next().await), Update::Plan { entries } if entries.len() == 1));
    let sent = faux.sent();
    let new = sent.iter().find(|m| m["method"] == "session/new").unwrap();
    assert_eq!(
        new["params"]["systemPrompt"]["content"][0]["text"],
        "Report back."
    );
    faux.stop().await;
}

#[tokio::test]
async fn permissions_follow_the_profile_and_questions_take_their_answer() {
    let dir = std::env::temp_dir().canonicalize().unwrap();
    let inside = dir.join("plan.md");
    let edit = json!({"permission": {"toolCallId": "t1", "title": "Edit the plan", "kind": "edit",
                                     "locations": [{"path": inside}]}});
    let fetch =
        json!({"permission": {"toolCallId": "t2", "title": "Fetch a page", "kind": "fetch"}});
    let ask = json!({"ask": {"message": "Which airport?", "requestedSchema": {"type": "object", "properties": {
        "airport": {"type": "string", "oneOf": [{"const": "HND", "title": "Haneda"},
                                                {"const": "NRT", "title": "Narita"}]}}}}});
    let mut faux = start("asks", json!({"turns": [[edit, fetch, ask]]})).await;
    let roots = [dir];
    let turn = faux.agent.clone();
    let session = faux.session.clone();
    let prompt = tokio::spawn(async move { turn.prompt(&session, "Plan the trip.").await });
    for _ in 0..3 {
        let Incoming::Request { id, method, params } = faux.next().await else {
            panic!("a request");
        };
        let answer = match method.as_str() {
            "session/request_permission" => {
                let request: PermissionRequest = serde_json::from_value(params).unwrap();
                acp::answer(&request, &[ToolKind::Read, ToolKind::Edit], &roots)
            }
            "elicitation/create" => {
                let question: Question = serde_json::from_value(params).unwrap();
                question.requested_schema.fill("narita").unwrap()
            }
            other => panic!("{other}"),
        };
        faux.agent.reply(id, Ok(answer)).await.unwrap();
    }
    assert_eq!(prompt.await.unwrap(), Ok(StopReason::EndTurn));
    let results: Vec<Value> = faux
        .sent()
        .into_iter()
        .filter_map(|m| m.get("result").cloned())
        .collect();
    assert_eq!(
        results[0]["outcome"]["optionId"], "allow_once",
        "an edit inside the root"
    );
    assert_eq!(
        results[1]["outcome"]["optionId"], "reject_once",
        "fetch is not allowed"
    );
    assert_eq!(
        results[2],
        json!({"action": "accept", "content": {"airport": "NRT"}})
    );
    faux.stop().await;
}

#[tokio::test]
async fn a_steer_joins_a_running_turn_and_waits_when_none_runs() {
    let mut faux = start("steer", json!({"turns": [[say("working"), "hang"]]})).await;
    let turn = faux.agent.clone();
    let session = faux.session.clone();
    let prompt = tokio::spawn(async move { turn.prompt(&session, "Count the clues.").await });
    let working = Update::AgentMessageChunk {
        content: Content::Text {
            text: "working".into(),
        },
    };
    assert_eq!(update(faux.next().await), working);
    let steered = faux
        .agent
        .steer(&faux.session, "Stop at three.")
        .await
        .unwrap();
    assert_eq!(steered, Steered::Injected);
    faux.agent.cancel(&faux.session).await.unwrap();
    assert_eq!(prompt.await.unwrap(), Ok(StopReason::Cancelled));
    let idle = faux.agent.steer(&faux.session, "And then?").await.unwrap();
    assert_eq!(idle, Steered::PromptRequired);
    let sent = faux.sent();
    let steer = sent
        .iter()
        .find(|m| m["method"] == "_session/steering")
        .unwrap();
    assert_eq!(steer["params"]["prompt"][0]["text"], "Stop at three.");
    faux.stop().await;
}

#[tokio::test]
async fn a_crash_fails_the_turn_and_closes_the_connection() {
    let mut faux = start(
        "crash",
        json!({"turns": [[say("last words"), {"crash": 3}]]}),
    )
    .await;
    let error = faux.agent.prompt(&faux.session, "Go.").await.unwrap_err();
    assert_eq!(error.code, RpcError::GONE, "{error}");
    let words = Update::AgentMessageChunk {
        content: Content::Text {
            text: "last words".into(),
        },
    };
    assert_eq!(update(faux.next().await), words);
    assert_eq!(faux.incoming.recv().await, None);
    assert_eq!(faux.process.wait().await.unwrap().code(), Some(3));
    faux.stop().await;
}

#[tokio::test]
async fn a_kill_mid_turn_cancels_then_ends_the_group() {
    let mut faux = start("kill", json!({"turns": [[say("busy"), "hang"]]})).await;
    let turn = faux.agent.clone();
    let session = faux.session.clone();
    let prompt = tokio::spawn(async move { turn.prompt(&session, "Work.").await });
    update(faux.next().await);
    faux.agent.cancel(&faux.session).await.unwrap();
    assert_eq!(prompt.await.unwrap(), Ok(StopReason::Cancelled));
    let started = Instant::now();
    faux.stop().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the faux agent obeys SIGTERM"
    );
}
