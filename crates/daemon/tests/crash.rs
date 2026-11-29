//! `bot serve` as a process, against a loopback stand-in for an OpenAI-compatible provider: killed with
//! SIGKILL mid-turn, it restarts, replays its log and finishes the turn. No destructor runs on SIGKILL, so
//! this is what proves every record reached the file as it happened.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Scratch;
use daemon::log::{Entry, Log};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

/// What the stand-in answers, call by call. `None` holds the connection open, as a stuck provider would.
fn answers() -> Vec<Option<String>> {
    let chunk = |delta: Value, finish: Value| json!({"choices": [{"delta": delta, "finish_reason": finish}]});
    let call = json!({"tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"notes.txt\"}"}}]});
    let sse = |chunks: Vec<Value>| -> String {
        chunks
            .iter()
            .map(|c| format!("data: {c}\n\n"))
            .collect::<String>()
            + "data: [DONE]\n\n"
    };
    vec![
        Some(sse(vec![chunk(call, json!("tool_calls"))])),
        None,
        Some(sse(vec![chunk(
            json!({"content": "They say: buy milk."}),
            json!("stop"),
        )])),
    ]
}

/// Serves `answers` in order, one per completion request, and records each request's body. The daemon's
/// warm-up, a `GET …/models`, gets an empty list.
fn provider() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    std::thread::spawn(move || {
        let mut answers = answers().into_iter();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (line, body) = request(&mut stream);
            let answer = if line.starts_with("GET ") {
                Some(r#"{"data":[]}"#.to_owned())
            } else {
                seen.lock().unwrap().push(body);
                answers.next().flatten()
            };
            match answer {
                Some(text) => {
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
                    let _ = stream.write_all(format!("{head}{text}").as_bytes());
                }
                None => std::mem::forget(stream),
            }
        }
    });
    (addr, bodies)
}

/// A request's first line and its body.
fn request(stream: &mut TcpStream) -> (String, String) {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (first, String::from_utf8(body).unwrap())
}

/// A daemon killed when it goes out of scope, so a test that fails leaves none running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(home: &Path) -> Daemon {
    serve_as(home, Path::new(env!("CARGO_BIN_EXE_bot")))
}

/// `bot serve` run from the binary at `bot`.
fn serve_as(home: &Path, bot: &Path) -> Daemon {
    let child = Command::new(bot)
        .arg("serve")
        .env("BOT_HOME", home)
        .env("GEMINI_API_KEY", "stand-in")
        .stderr(Stdio::null())
        .spawn();
    Daemon(child.expect("bot serve starts"))
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Connects as `cli` once the hub listens, says hello, and waits for ready.
async fn connect(hub: SocketAddr, token: &str, resume: Option<u64>) -> Ws {
    let started = Instant::now();
    loop {
        let mut request = format!("ws://{hub}/ws").into_client_request().unwrap();
        request
            .headers_mut()
            .insert(AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        match tokio_tungstenite::connect_async(request).await {
            Ok((mut ws, _)) => {
                ws.send(Message::Text(
                    json!({"type": "hello", "resume": resume})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
                assert_eq!(next(&mut ws).await["type"], "ready");
                return ws;
            }
            Err(_) if started.elapsed() < Duration::from_secs(10) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(e) => panic!("the hub never listened: {e}"),
        }
    }
}

async fn next(ws: &mut Ws) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("a frame")
            .unwrap()
            .unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

#[tokio::test]
async fn sigkill_mid_turn_loses_nothing() {
    let scratch = Scratch::new("crash");
    let home = scratch.0.join("home");
    daemon::init::create(&home, None).unwrap();
    std::fs::write(home.join("notes.txt"), "Buy milk.\n").unwrap();
    let (model, bodies) = provider();
    let hub = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let config = std::fs::read_to_string(home.join("config.toml"))
        .unwrap()
        .replace("127.0.0.1:7878", &hub.to_string())
        .replace(
            "https://generativelanguage.googleapis.com/v1beta/openai",
            &format!("http://{model}/v1"),
        );
    std::fs::write(home.join("config.toml"), config).unwrap();
    let token = std::fs::read_to_string(home.join("secrets/cli.token")).unwrap();

    let first = serve(&home);
    let mut ws = connect(hub, token.trim(), None).await;
    let input = json!({"type": "input", "id": "a1", "from": {"owner": true}, "parts": [{"text": "what do my notes say?"}]});
    ws.send(Message::Text(input.to_string().into()))
        .await
        .unwrap();
    let turn = loop {
        let frame = next(&mut ws).await;
        if frame["type"] == "turn" {
            break frame["turn"].as_u64().unwrap();
        }
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while bodies.lock().unwrap().len() < 2 {
        assert!(Instant::now() < deadline, "the second call never came");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(first);

    let second = serve(&home);
    let mut ws = connect(hub, token.trim(), Some(turn)).await;
    let done = loop {
        let frame = next(&mut ws).await;
        if frame["type"] == "done" {
            break frame;
        }
    };
    drop(second);
    assert_eq!(
        (done["turn"].as_u64(), done["text"].as_str()),
        (Some(turn), Some("They say: buy milk."))
    );
    let resumed: Value = serde_json::from_str(&bodies.lock().unwrap()[2]).unwrap();
    let messages = resumed["messages"].as_array().unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "c1"),
        "{resumed}"
    );
    let records = Log::open(&home).unwrap().1;
    let dones: Vec<u64> = records
        .iter()
        .filter_map(|r| match r.entry {
            Entry::Done { turn, .. } => Some(turn),
            _ => None,
        })
        .collect();
    assert_eq!(dones, [turn], "the turn ended once");
}

/// One HTTP/1.1 request to the hub: its status, its head and its body.
fn http(
    hub: SocketAddr,
    request: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(hub).unwrap();
    let mut head = format!(
        "{request} HTTP/1.1\r\nHost: {hub}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    stream
        .write_all(format!("{head}\r\n{body}").as_bytes())
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    (
        head[9..12].parse().unwrap(),
        head.to_owned(),
        body.to_owned(),
    )
}

#[tokio::test]
async fn an_apply_starts_bot_serve_again_in_place_and_leaves_no_agent_a_zombie() {
    let scratch = Scratch::new("crash");
    let home = scratch.0.join("home");
    daemon::init::create(&home, None).unwrap();
    let hub = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    // An agent that never answers holds the pooled seat for half a minute: a child of the daemon's when it applies.
    let mute = "\n[agent.mute]\ncommand = [\"/bin/sleep\", \"30\"]\n\n[profile.default]\nagent = \"mute\"\naccept_risk = true\n";
    let path = home.join("config.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("127.0.0.1:7878", &hub.to_string());
    let text = format!("{text}{mute}");
    std::fs::write(&path, &text).unwrap();
    // Run from a binary that an upgrade will put another in place of.
    let bot = scratch.0.join("bin/bot");
    std::fs::create_dir_all(bot.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_bot"), &bot).unwrap();
    let mut daemon = serve_as(&home, &bot);
    let seat = home.join("run/agents/a1.pid");
    let started = Instant::now();
    while !seat.exists() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the pooled agent never started"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let agent = std::fs::read_to_string(&seat).unwrap().trim().to_owned();
    // A record left by a session that never ended, whose id another process group holds by now.
    let mut stray = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    std::fs::write(home.join("run/agents/a9.pid"), stray.id().to_string()).unwrap();
    let upgrade = bot.with_extension("new");
    std::fs::copy(env!("CARGO_BIN_EXE_bot"), &upgrade).unwrap();
    std::fs::rename(&upgrade, &bot).unwrap();
    let bearer = format!("Bearer {}", token(&home, "cli"));
    let (status, head, read) = http(hub, "GET /config", &[("Authorization", &bearer)], "");
    assert_eq!((status, read.as_str()), (200, text.as_str()));
    let version = head.lines().find_map(|l| l.strip_prefix("etag: ")).unwrap();
    // A channel the new config adds connects once the daemon has started again on it.
    let fresh = home.join("secrets/fresh.token");
    std::fs::write(&fresh, "fresh-0123456789abcdef\n").unwrap();
    std::fs::set_permissions(&fresh, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let applied =
        format!("{text}\n[[channel]]\nname = \"fresh\"\ntoken = \"file:secrets/fresh.token\"\n");
    let asked = [("Authorization", bearer.as_str()), ("If-Match", version)];
    assert_eq!(http(hub, "PUT /config", &asked, &applied).0, 202);
    connect(hub, "fresh-0123456789abcdef", None).await;
    // In place: the process it was, the agent that held the seat reaped rather than left a zombie, and the file
    // before kept.
    assert!(
        daemon.0.try_wait().unwrap().is_none(),
        "bot serve is the process it was"
    );
    let ps = Command::new("ps")
        .args(["-o", "stat=", "-p", &agent])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ps.stdout).trim(),
        "",
        "agent {agent} is gone"
    );
    assert!(
        stray.try_wait().unwrap().is_none(),
        "a group that is not the daemon's is left alone"
    );
    let _ = stray.kill();
    let _ = stray.wait();
    assert_eq!(
        std::fs::read_to_string(home.join("run/config.toml")).unwrap(),
        text
    );
}

fn token(home: &Path, channel: &str) -> String {
    let path = home.join(format!("secrets/{channel}.token"));
    std::fs::read_to_string(path).unwrap().trim().to_owned()
}
