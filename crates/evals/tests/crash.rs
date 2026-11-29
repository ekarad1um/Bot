//! The crash test: the daemon killed with SIGKILL mid-turn while an agent works, then started again. The log replays,
//! no owner input is lost, the agent is reported failed, and what its process group left behind is reaped on Linux.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use daemon::log::{Entry, Event, Log};
use daemon::supervisor::Limits;
use evals::faux_provider::{FauxProvider, Reply};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

/// Where the child finds its home, and the replies its faux provider gives.
const HOME: &str = "BOT_CRASH_HOME";
const REPLIES: &str = "BOT_CRASH_REPLIES";

/// The daemon, when the crash test starts this binary for it; otherwise nothing.
#[tokio::test(flavor = "multi_thread")]
async fn daemon_child() {
    let (Ok(home), Ok(replies)) = (std::env::var(HOME), std::env::var(REPLIES)) else {
        return;
    };
    let home = PathBuf::from(home);
    let replies: Vec<Reply> =
        serde_json::from_str(&std::fs::read_to_string(replies).unwrap()).unwrap();
    let config = daemon::config::load(&home).unwrap();
    let listener = tokio::net::TcpListener::bind(config.hub.listen)
        .await
        .unwrap();
    let limits = Limits {
        pool: false,
        ..Limits::default()
    };
    let provider = Arc::new(FauxProvider::new(replies));
    daemon::serve::run(&home, &config, provider, listener, limits)
        .await
        .unwrap();
}

/// A daemon killed when it goes out of scope, so a test that fails leaves none running.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts the daemon on `home`, its model giving `replies`.
fn start(home: &Path, replies: &[Reply]) -> Daemon {
    let path = home.parent().unwrap().join("replies.json");
    std::fs::write(&path, serde_json::to_string(replies).unwrap()).unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "daemon_child", "--nocapture"])
        .env(HOME, home)
        .env(REPLIES, &path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    Daemon(child.unwrap())
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Connects as `cli` once the hub listens, says hello, and waits for ready.
async fn connect(hub: SocketAddr, token: &str, resume: Option<u64>) -> Ws {
    let started = Instant::now();
    loop {
        let mut request = format!("ws://{hub}/ws").into_client_request().unwrap();
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.headers_mut().insert(AUTHORIZATION, bearer);
        match tokio_tungstenite::connect_async(request).await {
            Ok((mut ws, _)) => {
                let hello = json!({"type": "hello", "resume": resume}).to_string();
                ws.send(Message::Text(hello.into())).await.unwrap();
                assert_eq!(next(&mut ws).await["type"], "ready");
                return ws;
            }
            Err(_) if started.elapsed() < Duration::from_secs(20) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("the hub never listened: {e}"),
        }
    }
}

async fn next(ws: &mut Ws) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(20), ws.next());
        let message = message.await.expect("a frame").unwrap().unwrap();
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

async fn until(ws: &mut Ws, wanted: impl Fn(&Value) -> bool) -> Value {
    loop {
        let frame = next(ws).await;
        if wanted(&frame) {
            return frame;
        }
    }
}

async fn say(ws: &mut Ws, id: &str, conv: Option<&str>, text: &str) {
    let from = json!({"owner": true, "conv": conv});
    let input = json!({"type": "input", "id": id, "from": from, "parts": [{"text": text}]});
    ws.send(Message::Text(input.to_string().into()))
        .await
        .unwrap();
}

/// Processes that work under `dir`, as /proc shows them; none where there is no /proc.
fn working_in(dir: &Path) -> usize {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let cwd = |entry: std::fs::DirEntry| std::fs::read_link(entry.path().join("cwd")).ok();
    let cwds = procs.flatten().filter_map(cwd);
    cwds.filter(|cwd| cwd.starts_with(dir)).count()
}

#[tokio::test]
async fn sigkill_with_an_agent_at_work_loses_no_input_and_leaves_no_process() {
    let root = std::env::temp_dir().join(format!("crash-agents-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let home = root.join("home");
    daemon::init::create(&home, None).unwrap();
    let hub = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    // The agent starts a long command, as a tool would, and works until it is stopped.
    let script = json!({"turns": [[{"run": "sleep 600"}, "hang"]]});
    std::fs::write(root.join("script.json"), script.to_string()).unwrap();
    let faux = env!("CARGO_BIN_EXE_faux-acp");
    let agent = format!(
        "\n[agent.faux]\ncommand = [{faux:?}, {:?}]\nasks = true\nsandbox = true\n\n[profile.default]\nagent = \"faux\"\n",
        root.join("script.json").display().to_string()
    );
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    let config = config.replace("127.0.0.1:7878", &hub.to_string()) + &agent;
    std::fs::write(home.join("config.toml"), config).unwrap();
    let token = std::fs::read_to_string(home.join("secrets/cli.token")).unwrap();
    let token = token.trim();

    // No stop: the call waits until it is cancelled, so the turn is cut off mid-call.
    let hang = Reply {
        hang: true,
        ..Reply::default()
    };
    let first = [
        Reply::tool(
            "c1",
            "spawn",
            json!({"task": "Watch the oven.", "title": "Oven"}),
        ),
        Reply::text("Watching it."),
        hang,
    ];
    let daemon = start(&home, &first);
    let mut ws = connect(hub, token, None).await;
    say(&mut ws, "i1", None, "Watch the oven.").await;
    until(&mut ws, |f| f["type"] == "done").await;
    until(&mut ws, |f| f["type"] == "agent" && f["state"] == "working").await;
    let workspace = home.join("workspace").canonicalize().unwrap();
    let group = std::fs::read_to_string(home.join("run/agents/a1.pid")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while cfg!(target_os = "linux") && working_in(&workspace) < 2 {
        assert!(
            Instant::now() < deadline,
            "the agent and its command never ran"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    say(&mut ws, "i2", None, "Are you there?").await;
    let turn = until(&mut ws, |f| f["type"] == "turn").await["turn"]
        .as_u64()
        .unwrap();
    say(&mut ws, "i3", Some("other"), "And the post?").await;
    until(&mut ws, |f| f["type"] == "input" && f["id"] == "i3").await;
    drop(daemon);

    let second = [
        Reply::text("Yes, here."),
        Reply::text("No post today."),
        Reply::text("The oven watcher stopped when I restarted."),
    ];
    let daemon = start(&home, &second);
    let mut ws = connect(hub, token, Some(turn)).await;
    let mut dones = Vec::new();
    while dones.len() < 3 {
        let done = until(&mut ws, |f| f["type"] == "done").await;
        dones.push(done["text"].as_str().unwrap().to_owned());
    }
    let left = working_in(&workspace);
    drop(daemon);
    // Without /proc nothing was reaped; the test ends what it started.
    let _ = Command::new("kill")
        .args(["-9", &format!("-{}", group.trim())])
        .status();
    let (_, records) = Log::open(&home).unwrap();
    let _ = std::fs::remove_dir_all(&root);

    let answered = [
        "Yes, here.",
        "No post today.",
        "The oven watcher stopped when I restarted.",
    ];
    assert_eq!(
        dones, answered,
        "the cut turn, then the waiting input, then the agent's failure"
    );
    let ends = records
        .iter()
        .filter(|r| matches!(r.entry, Entry::Done { turn: t, .. } if t == turn));
    assert_eq!(ends.count(), 1, "the cut turn ended once");
    let failed = records.iter().any(|r| {
        matches!(&r.entry, Entry::Agent { id, event: Event::Failed { reason }, .. }
            if id == "a1" && reason == "the daemon restarted")
    });
    assert!(failed, "the agent was reported failed");
    assert_eq!(left, 0, "the agent's command was reaped");
}
