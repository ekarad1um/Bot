//! The soak test: the daemon serves synthetic traffic for hours with flat RSS and bounded disk growth. It runs as
//! `bot serve` does, in a child process, on a loopback model that speaks OpenAI's wire format. It reads /proc, so
//! it runs on Linux, by hand, in release:
//! `BOT_SOAK_HOURS=72 cargo test --release -p evals --test soak -- --ignored --nocapture`.
//! `BOT_SOAK_SCALE=n` runs the daemon's idle limits and the traffic's gaps n times faster. The home, the
//! child's stderr and `samples.jsonl` stay in `BOT_SOAK_DIR` (default: a new temp dir). `BOT_SOAK_FAUX_ACP`
//! names the scripted agent's binary, for a user that cannot read the build's.
//!
//! The same binary measures the daemon's start, memory and CPU on the machine it is put on, such as a board, where
//! scripts/edge.sh packs it as `measure` beside `faux-acp`; in that directory, with `BOT_SOAK_FAUX_ACP=$PWD/faux-acp`:
//! `BOT_EDGE=1 ./measure --exact the_daemon_starts_within_a_second_and_stays_small_and_cheap --nocapture`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use daemon::supervisor::Limits;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

/// Where the child finds its home, and how much faster than real its idle limits run.
const HOME: &str = "BOT_SOAK_CHILD_HOME";
const SCALE: &str = "BOT_SOAK_SCALE";
/// Owner events in a burst; after it, an idle gap.
const BURST: usize = 60;
/// How often the daemon is measured.
const SAMPLE: Duration = Duration::from_secs(60);
/// How long one owner event may take.
const PATIENCE: Duration = Duration::from_secs(120);
/// The paths whose size is measured; "" is the whole home.
const PATHS: [&str; 10] = [
    "",
    "log/main.jsonl",
    "log/agents",
    "workspace",
    "inbox",
    "run",
    "mind/notebook.md",
    "mind/journal.jsonl",
    "mind/changes.jsonl",
    "mind/MEMORY.md",
];
/// A 1×1 PNG; a trailing byte after its end makes four distinct ones.
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

/// The daemon, when the soak starts this binary for it; otherwise nothing. Its runtime is the one `bot
/// serve` builds.
#[test]
fn soak_child() {
    let Ok(home) = std::env::var(HOME) else {
        return;
    };
    let home = PathBuf::from(home);
    // `block_on` keeps the main loop on this thread, as `bot serve` keeps it on its first: the measure of
    // the loop's CPU reads this thread's.
    if let Ok(task) = std::fs::read_link("/proc/thread-self") {
        let _ = std::fs::write(
            home.with_extension("loop"),
            task.to_string_lossy().as_bytes(),
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        // Ends with the soak, even one killed before it could stop this.
        let parent = std::os::unix::process::parent_id();
        tokio::spawn(async move {
            while std::os::unix::process::parent_id() == parent {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            std::process::exit(0);
        });
        let config = daemon::config::load(&home).unwrap();
        let provider = Arc::new(daemon::serve::slot(&home, &config).unwrap());
        let listener = TcpListener::bind(config.hub.listen).await.unwrap();
        let limits = limits(&config, scale());
        daemon::serve::run(&home, &config, provider, listener, limits)
            .await
            .unwrap();
    });
}

fn scale() -> u32 {
    let scale = std::env::var(SCALE).ok().and_then(|s| s.parse().ok());
    scale.unwrap_or(1).max(1)
}

/// The daemon's limits as its config sets them, with the idle ones `scale` times shorter.
fn limits(config: &daemon::config::Config, scale: u32) -> Limits {
    let real = Limits::of(config);
    Limits {
        stall: real.stall / scale,
        idle: real.idle / scale,
        quiet: real.quiet / scale,
        dream: real.dream / scale,
        cached: real.cached / scale,
        ..real
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement over hours, run by hand in release on Linux"]
async fn synthetic_traffic_keeps_rss_flat_and_disk_growth_bounded() {
    assert!(
        Path::new("/proc/self/status").exists(),
        "the soak reads /proc: run it on Linux"
    );
    let hours: f64 = std::env::var("BOT_SOAK_HOURS")
        .ok()
        .and_then(|h| h.parse().ok())
        .unwrap_or(72.0);
    let scale = scale();
    let root = std::env::var("BOT_SOAK_DIR").map_or_else(
        |_| std::env::temp_dir().join(format!("soak-{}", std::process::id())),
        PathBuf::from,
    );
    std::fs::create_dir_all(&root).unwrap();
    let home = root.join("home");
    daemon::init::create(&home, None).unwrap();
    let model = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", model.local_addr().unwrap());
    tokio::spawn(serve_model(model));
    let hub = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    configure(&home, &root, hub, &base);

    let stderr = std::fs::File::create(root.join("child.log")).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "soak_child", "--nocapture"])
        .env(HOME, &home)
        .env(SCALE, scale.to_string())
        .env("BOT_SOAK_KEY", "soak")
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .unwrap();
    let token = |name: &str| {
        let token = std::fs::read_to_string(home.join(format!("secrets/{name}.token"))).unwrap();
        token.trim().to_owned()
    };
    let mut owner = Owner {
        ws: connect(hub, &token("cli"), None).await,
        hub,
        token: token("cli"),
        seq: 0,
        said: 0,
    };
    let (inputs, samples) = (
        Arc::new(AtomicU64::new(0)),
        Arc::new(Mutex::new(Vec::new())),
    );
    let sampler = tokio::spawn(sample(
        child.id(),
        home.clone(),
        root.join("samples.jsonl"),
        inputs.clone(),
        samples.clone(),
    ));
    println!(
        "soak: {hours} h at scale {scale}, home {}, samples in {}",
        home.display(),
        root.join("samples.jsonl").display()
    );

    let started = Instant::now();
    let end = started + Duration::from_secs_f64(hours * 3600.0);
    let mut stats = Stats::default();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let real = Limits::default();
    let mut cycle = 0u32;
    'soak: loop {
        for _ in 0..BURST {
            if Instant::now() >= end {
                break 'soak;
            }
            event(&mut owner, &mut rng, &mut stats, &token("webui")).await;
            inputs.store(owner.said, Ordering::Relaxed);
            assert!(
                child.try_wait().unwrap().is_none(),
                "the daemon exited; see {}",
                root.join("child.log").display()
            );
            tokio::time::sleep(Duration::from_millis(rng.below(28_000) + 2_000) / scale).await;
        }
        // Long enough for a checkpoint, and every third time for the dream too.
        let idle = match cycle % 3 {
            2 => real.dream + Duration::from_secs(120),
            _ => real.quiet + Duration::from_secs(60),
        };
        tokio::time::sleep((idle / scale).min(end.saturating_duration_since(Instant::now()))).await;
        cycle += 1;
        println!(
            "soak: {:.1} h, {} events, {} turns, {} late",
            started.elapsed().as_secs_f64() / 3600.0,
            stats.events,
            stats.turns.len(),
            stats.late
        );
    }
    tokio::time::sleep(SAMPLE).await;
    sampler.abort();
    let alive = child.try_wait().unwrap().is_none();
    stop(&mut child);
    let samples = samples.lock().unwrap().clone();
    judge(&samples, &stats, alive, &root);
}

/// The daemon's limits on a small board: a start within a second, 30 MB resident when idle, and 5 ms of the main
/// loop's CPU a turn.
const EDGE: (Duration, u64, f64) = (Duration::from_secs(1), 30 * 1024, 5.0);

/// The daemon's measures on the machine this runs on, only when `BOT_EDGE` is set: the time from its start to its
/// first answer, what it holds resident when idle, and its main loop thread's CPU a turn, on the loopback model;
/// the whole daemon's CPU is printed beside it. `BOT_EDGE_TURNS` (100) and `BOT_EDGE_IDLE` (60 s) say how much.
#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_starts_within_a_second_and_stays_small_and_cheap() {
    if std::env::var_os("BOT_EDGE").is_none() {
        return;
    }
    let number = |name: &str, default: u64| {
        let set = std::env::var(name).ok().and_then(|v| v.parse().ok());
        set.unwrap_or(default)
    };
    let turns = number("BOT_EDGE_TURNS", 100);
    let idle = Duration::from_secs(number("BOT_EDGE_IDLE", 60));
    let root = std::env::var("BOT_SOAK_DIR").map_or_else(
        |_| std::env::temp_dir().join(format!("edge-{}", std::process::id())),
        PathBuf::from,
    );
    std::fs::create_dir_all(&root).unwrap();
    let home = root.join("home");
    daemon::init::create(&home, None).unwrap();
    let model = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", model.local_addr().unwrap());
    tokio::spawn(serve_model(model));
    let hub = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    configure(&home, &root, hub, &base);
    let daemon = || {
        let mut stderr = std::fs::OpenOptions::new();
        stderr.create(true).append(true);
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "soak_child", "--nocapture"])
            .env(HOME, &home)
            .env("BOT_SOAK_KEY", "soak")
            .stdout(Stdio::null())
            .stderr(stderr.open(root.join("child.log")).unwrap())
            .spawn()
            .unwrap()
    };
    // The start, five times: the first on an empty home, the rest on the log the earlier ones left.
    let mut starts = Vec::new();
    for _ in 0..4 {
        let began = Instant::now();
        let mut child = daemon();
        healthy(hub).await;
        starts.push(began.elapsed());
        stop(&mut child);
    }
    let began = Instant::now();
    let mut child = daemon();
    healthy(hub).await;
    starts.push(began.elapsed());
    let shown: Vec<String> = starts.iter().map(|s| s.as_millis().to_string()).collect();
    starts.sort();
    let start = starts[2];

    tokio::time::sleep(idle).await;
    let rested = resident(child.id());
    let token = std::fs::read_to_string(home.join("secrets/cli.token")).unwrap();
    let token = token.trim().to_owned();
    let mut owner = Owner {
        ws: connect(hub, &token, None).await,
        hub,
        token,
        seq: 0,
        said: 0,
    };
    let main_loop = std::fs::read_to_string(home.with_extension("loop"));
    let main_loop = main_loop.expect("the daemon names its main loop's thread");
    let whole = child.id().to_string();
    let before = (ticks(&main_loop), ticks(&whole));
    for k in 0..turns {
        let said = json!([{"text": format!("Tell me something about round {k}.")}]);
        owner.say(said).await.expect("a turn within its time");
    }
    // A clock tick is a hundredth of a second on Linux.
    let after = (ticks(&main_loop), ticks(&whole));
    let ms = |before: (u64, u64), after: (u64, u64)| {
        let ms = |ticks: u64| ticks as f64 * 10.0 / turns as f64;
        (ms(after.0 - before.0), ms(after.1 - before.1))
    };
    let (user, system) = ms(before.0, after.0);
    let (all_user, all_system) = ms(before.1, after.1);
    let per_turn = user + system;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let worked = resident(child.id());
    let alive = child.try_wait().unwrap().is_none();
    stop(&mut child);

    let machine = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let part = |name: &str| {
        let line = machine.lines().find(|l| l.starts_with(name));
        line.and_then(|l| l.split(':').nth(1)).unwrap_or("?").trim()
    };
    let cores = machine.lines().filter(|l| l.starts_with("processor"));
    println!(
        "edge: {} cores, model name {}, CPU part {}",
        cores.count(),
        part("model name"),
        part("CPU part")
    );
    println!(
        "edge: start {} ms, the median of {} (limit {})",
        start.as_millis(),
        shown.join(" "),
        EDGE.0.as_millis()
    );
    println!(
        "edge: resident {:.1} MB after {} s idle, {:.1} MB after {turns} turns (limit {})",
        rested as f64 / 1024.0,
        idle.as_secs(),
        worked as f64 / 1024.0,
        EDGE.1 / 1024
    );
    println!(
        "edge: the main loop's CPU {per_turn:.2} ms a turn, {user:.2} of it its own and {system:.2} the \
         kernel's (limit {})",
        EDGE.2
    );
    println!(
        "edge: the whole daemon's CPU {:.2} ms a turn, {all_user:.2} of it its own and {all_system:.2} the \
         kernel's",
        all_user + all_system
    );
    assert!(
        alive,
        "the daemon exited; see {}",
        root.join("child.log").display()
    );
    assert!(start <= EDGE.0, "the start took {start:?}");
    assert!(
        rested.max(worked) <= EDGE.1,
        "resident: {rested} and {worked} kB"
    );
    assert!(
        per_turn > 0.0,
        "the main loop's thread took no CPU in {turns} turns: more turns, or it is not the loop's thread"
    );
    assert!(
        per_turn <= EDGE.2,
        "the main loop's CPU a turn: {per_turn} ms"
    );
}

/// Waits until the hub answers `/health`.
async fn healthy(hub: SocketAddr) {
    let request = format!("GET /health HTTP/1.1\r\nhost: {hub}\r\nconnection: close\r\n\r\n");
    for _ in 0..20_000 {
        if let Ok(mut socket) = TcpStream::connect(hub).await {
            let mut response = Vec::new();
            let asked = socket.write_all(request.as_bytes()).await.is_ok();
            if asked
                && socket.read_to_end(&mut response).await.is_ok()
                && response.starts_with(b"HTTP/1.1 200")
            {
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("the hub never answered /health");
}

/// A process's resident memory, in kB.
fn resident(pid: u32) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let line = status.lines().find(|l| l.starts_with("VmRSS:"));
    let value = line.and_then(|l| l.split_whitespace().nth(1)?.parse().ok());
    value.unwrap_or(0)
}

/// The CPU time a process, or one thread of it as `<pid>/task/<tid>`, has taken, in clock ticks: its own,
/// `utime`, and the kernel's for it, `stime`.
fn ticks(task: &str) -> (u64, u64) {
    // Read or fail: a thread that is gone would otherwise count as one that took no time.
    let stat = std::fs::read_to_string(format!("/proc/{task}/stat"));
    let stat = stat.unwrap_or_else(|e| panic!("/proc/{task}/stat: {e}; did the daemon exit?"));
    // The fields after the name, which may hold spaces: the state is the first, `utime` the twelfth.
    let rest = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let mut fields = rest.split_whitespace().skip(11);
    let mut next = || fields.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    (next(), next())
}

/// The daemon's config: the loopback model, the hub's port, and `faux-acp` as the default profile's agent.
fn configure(home: &Path, root: &Path, hub: SocketAddr, base: &str) {
    let script = root.join("script.json");
    let turn = json!([{"say": "Looked into it; nothing new."}]);
    std::fs::write(&script, json!({"turns": [turn]}).to_string()).unwrap();
    let faux = std::env::var("BOT_SOAK_FAUX_ACP")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_faux-acp").to_owned());
    let agent = format!(
        "\n[agent.helper]\ncommand = [{faux:?}, {:?}]\nasks = false\nsandbox = false\n\n\
         [profile.default]\nagent = \"helper\"\naccept_risk = true\n",
        script.display().to_string()
    );
    let path = home.join("config.toml");
    let template = std::fs::read_to_string(&path).unwrap();
    let config = template
        .replace("127.0.0.1:7878", &hub.to_string())
        .replace(
            "https://generativelanguage.googleapis.com/v1beta/openai",
            base,
        )
        .replace("env:GEMINI_API_KEY", "env:BOT_SOAK_KEY");
    assert!(
        config.contains(base)
            && config.contains("BOT_SOAK_KEY")
            && config.contains(&hub.to_string()),
        "the template changed: the soak's config edits no longer apply"
    );
    std::fs::write(path, config + &agent).unwrap();
}

/// Ends the daemon and the agents in its process group.
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// What the traffic measured.
#[derive(Default)]
struct Stats {
    events: u64,
    /// How long each owner turn took, in order.
    turns: Vec<Duration>,
    /// How long each history page took, in order.
    history: Vec<Duration>,
    /// Events that were not answered within [`PATIENCE`].
    late: u64,
    spawned: u64,
}

/// One owner event, picked by weight.
async fn event(owner: &mut Owner, rng: &mut Rng, stats: &mut Stats, observer: &str) {
    stats.events += 1;
    let k = stats.events;
    let text = |t: String| json!([{"text": t}]);
    let roll = rng.below(100);
    let took = match roll {
        0..50 => {
            owner
                .say(text(format!("Tell me something about round {k}.")))
                .await
        }
        50..58 => owner.say(text(format!("Note this: Soak fact {k}."))).await,
        58..62 => {
            stats.spawned += 1;
            owner
                .say(text(format!("Start a task: look into round {k}.")))
                .await
        }
        62..65 => owner.say(text("Look in my memory.".into())).await,
        65..67 => owner.say(text("Search my notes.".into())).await,
        67..74 => {
            let name = ["/status", "/ps", "/memory", "/dream-log"][(k % 4) as usize];
            owner.command(name).await
        }
        74..77 => {
            let mut png = base64::engine::general_purpose::STANDARD
                .decode(PNG)
                .unwrap();
            png.push((k % 4) as u8);
            let data = base64::engine::general_purpose::STANDARD.encode(png);
            let parts = json!([{"text": "What is in this photo?"},
                               {"image": {"mime": "image/png", "data": data}}]);
            owner.say(parts).await
        }
        77..79 => incognito(owner, k).await,
        79..89 => {
            owner
                .send(json!({"type": "presence", "state": "active"}))
                .await;
            Some(Duration::ZERO)
        }
        89..91 => {
            owner.reconnect().await;
            Some(Duration::ZERO)
        }
        91..95 => {
            let took = history(owner.hub, observer).await;
            if let Some(took) = took {
                stats.history.push(took);
            }
            took
        }
        95 => {
            owner
                .command(&format!("/kill a{}", stats.spawned.max(1)))
                .await
        }
        96..98 => owner.command("/new").await,
        _ => owner.command("/dream").await,
    };
    match took {
        Some(took) if roll < 67 || (74..79).contains(&roll) => stats.turns.push(took),
        Some(_) => {}
        None => {
            stats.late += 1;
            println!("soak: event {k} (roll {roll}) was not answered in time");
            owner.reconnect().await;
        }
    }
}

/// Incognito on, two things said, and off again.
async fn incognito(owner: &mut Owner, k: u64) -> Option<Duration> {
    let started = Instant::now();
    owner.command("/incognito").await?;
    for n in 0..2 {
        let said = json!([{"text": format!("Between us, round {k}.{n}.")}]);
        owner.say(said).await?;
    }
    owner.command("/incognito off").await?;
    Some(started.elapsed())
}

/// A WebUI's history page and its own connection, as a browser opening the page would make.
async fn history(hub: SocketAddr, token: &str) -> Option<Duration> {
    let started = Instant::now();
    let mut socket = TcpStream::connect(hub).await.ok()?;
    let request = format!(
        "GET /history?limit=50 HTTP/1.1\r\nhost: {hub}\r\nauthorization: Bearer {token}\r\n\
         connection: close\r\n\r\n"
    );
    socket.write_all(request.as_bytes()).await.ok()?;
    let mut response = Vec::new();
    let read = tokio::time::timeout(PATIENCE, socket.read_to_end(&mut response));
    read.await.ok()?.ok()?;
    if !response.starts_with(b"HTTP/1.1 200") {
        return None;
    }
    let took = started.elapsed();
    let mut ws = tokio::time::timeout(PATIENCE, connect(hub, token, None))
        .await
        .ok()?;
    let _ = ws.close(None).await;
    Some(took)
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Connects once the hub listens, says hello, and waits for ready.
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
                loop {
                    let message = ws.next().await.expect("a frame").unwrap();
                    if let Message::Text(text) = message {
                        let frame: Value = serde_json::from_str(&text).unwrap();
                        if frame["type"] == "ready" {
                            return ws;
                        }
                    }
                }
            }
            Err(_) if started.elapsed() < Duration::from_secs(20) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => panic!("the hub never listened: {e}"),
        }
    }
}

/// The owner's connection as `cli`, resuming from the last `seq` it saw.
struct Owner {
    ws: Ws,
    hub: SocketAddr,
    token: String,
    seq: u64,
    said: u64,
}

impl Owner {
    /// Sends a frame, again on a new connection if the old one dropped.
    async fn send(&mut self, frame: Value) {
        let text = frame.to_string();
        if self
            .ws
            .send(Message::Text(text.clone().into()))
            .await
            .is_err()
        {
            self.reconnect().await;
            let _ = self.ws.send(Message::Text(text.into())).await;
        }
    }

    async fn reconnect(&mut self) {
        let _ = self.ws.close(None).await;
        self.ws = connect(self.hub, &self.token, Some(self.seq)).await;
    }

    /// The next frame before `until`; `None` once it passes. A dropped connection resumes, and what it
    /// missed is replayed.
    async fn frame(&mut self, until: Instant) -> Option<Value> {
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            match tokio::time::timeout(left, self.ws.next()).await.ok()? {
                Some(Ok(Message::Text(text))) => {
                    let frame: Value = serde_json::from_str(&text).ok()?;
                    self.seq = self.seq.max(frame["seq"].as_u64().unwrap_or(0));
                    return Some(frame);
                }
                Some(Ok(_)) => {}
                _ => self.reconnect().await,
            }
        }
    }

    /// Says `parts` and waits for the turn that carries them to end; how long that took.
    async fn say(&mut self, parts: Value) -> Option<Duration> {
        self.said += 1;
        let id = format!("s{}", self.said);
        let started = Instant::now();
        let until = started + PATIENCE;
        self.send(json!({"type": "input", "id": id, "from": {"owner": true}, "parts": parts}))
            .await;
        let (mut seq, mut turn) = (None, None);
        loop {
            let frame = self.frame(until).await?;
            match frame["type"].as_str() {
                // The input's fields are the frame's own.
                Some("input") if frame["id"] == id.as_str() => seq = frame["seq"].as_u64(),
                Some("joined") if seq.is_some() => {
                    let inputs = frame["inputs"].as_array().cloned().unwrap_or_default();
                    if inputs.iter().any(|i| i.as_u64() == seq) {
                        turn = frame["turn"].as_u64();
                    }
                }
                Some("done") if turn.is_some() && frame["turn"].as_u64() == turn => {
                    return Some(started.elapsed());
                }
                _ => {}
            }
        }
    }

    /// Sends a command and waits for its answer; for `/dream`, for the report it ends with.
    async fn command(&mut self, name: &str) -> Option<Duration> {
        self.said += 1;
        let started = Instant::now();
        let until = started + PATIENCE;
        let input = json!({"type": "input", "id": format!("s{}", self.said), "from": {"owner": true},
                           "parts": [{"text": name}]});
        self.send(input).await;
        let mut answers = 0;
        loop {
            let frame = self.frame(until).await?;
            if frame["type"] == "message" && frame["turn"].is_null() {
                answers += 1;
                let text = frame["parts"][0]["text"].as_str().unwrap_or_default();
                if !(name == "/dream" && text.starts_with("Dreaming") && answers < 2) {
                    return Some(started.elapsed());
                }
            }
        }
    }
}

/// A small xorshift: the traffic is the same on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

/// One measurement of the daemon.
#[derive(Clone, Debug)]
struct Sample {
    at: Duration,
    rss_kb: u64,
    hwm_kb: u64,
    threads: u64,
    fds: u64,
    children: u64,
    inputs: u64,
    disk: Vec<u64>,
}

/// Measures the daemon every [`SAMPLE`], appending each sample to `out` as a JSON line.
async fn sample(
    pid: u32,
    home: PathBuf,
    out: PathBuf,
    inputs: Arc<AtomicU64>,
    samples: Arc<Mutex<Vec<Sample>>>,
) {
    let started = Instant::now();
    loop {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        let field = |name: &str| {
            let line = status.lines().find(|l| l.starts_with(name));
            let value = line.and_then(|l| l.split_whitespace().nth(1)?.parse().ok());
            value.unwrap_or(0)
        };
        let fds = std::fs::read_dir(format!("/proc/{pid}/fd")).map_or(0, |d| d.count() as u64);
        let sample = Sample {
            at: started.elapsed(),
            rss_kb: field("VmRSS:"),
            hwm_kb: field("VmHWM:"),
            threads: field("Threads:"),
            fds,
            children: children(pid),
            inputs: inputs.load(Ordering::Relaxed),
            disk: PATHS.iter().map(|p| size(&home.join(p))).collect(),
        };
        let disk: serde_json::Map<String, Value> = PATHS
            .iter()
            .zip(&sample.disk)
            .map(|(p, n)| ((*p).to_owned(), json!(n)))
            .collect();
        let line = json!({"s": sample.at.as_secs(), "rss_kb": sample.rss_kb, "hwm_kb": sample.hwm_kb,
                          "threads": sample.threads, "fds": sample.fds, "children": sample.children,
                          "inputs": sample.inputs, "disk": disk});
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&out)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
        samples.lock().unwrap().push(sample);
        tokio::time::sleep(SAMPLE).await;
    }
}

/// The processes whose parent is `pid`: the agents' sessions.
fn children(pid: u32) -> u64 {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let parent = |entry: std::fs::DirEntry| {
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        // The name, in parentheses, may hold spaces: the parent's pid is the second field after it.
        let fields = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse::<u32>();
        fields.ok()
    };
    procs
        .flatten()
        .filter_map(parent)
        .filter(|&p| p == pid)
        .count() as u64
}

/// Bytes under `path`.
fn size(path: &Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::read_dir(path).map_or(0, |entries| {
            entries.flatten().map(|e| size(&e.path())).sum()
        }),
        Ok(meta) => meta.len(),
        Err(_) => 0,
    }
}

/// Summary of one window of samples.
#[derive(Debug)]
struct Window {
    rss_p50: u64,
    rss_max: u64,
    threads: u64,
    fds: u64,
    children: u64,
}

fn window(samples: &[Sample]) -> Window {
    let mut rss: Vec<u64> = samples.iter().map(|s| s.rss_kb).collect();
    rss.sort_unstable();
    let max = |f: fn(&Sample) -> u64| samples.iter().map(f).max().unwrap_or(0);
    Window {
        rss_p50: rss[rss.len() / 2],
        rss_max: max(|s| s.rss_kb),
        threads: max(|s| s.threads),
        fds: max(|s| s.fds),
        children: max(|s| s.children),
    }
}

/// Bytes added to each of [`PATHS`] per owner input over `samples`.
fn per_input(samples: &[Sample]) -> Vec<f64> {
    let (first, last) = (&samples[0], &samples[samples.len() - 1]);
    let inputs = (last.inputs - first.inputs).max(1) as f64;
    let added = |i: usize| last.disk[i].saturating_sub(first.disk[i]) as f64 / inputs;
    (0..PATHS.len()).map(added).collect()
}

/// The verdict: the second sixth of the run (after a sixth to warm up) against the last; for disk, whose
/// growth comes in steps at checkpoints and dreams, the rest of the first half against the second.
fn judge(samples: &[Sample], stats: &Stats, alive: bool, root: &Path) {
    let sixth = samples.len() / 6;
    assert!(sixth >= 2, "too few samples to judge: {}", samples.len());
    let (early, late) = (
        window(&samples[sixth..2 * sixth]),
        window(&samples[samples.len() - sixth..]),
    );
    let last = &samples[samples.len() - 1];
    // The median and the 99th percentile of a part of the run, from `from` to `to`.
    let latency = |took: &[Duration], from: f64, to: f64| {
        let n = took.len() as f64;
        let mut part = took[(n * from) as usize..(n * to) as usize].to_vec();
        part.sort_unstable();
        let at =
            |p: f64| part.get(((part.len() as f64 * p) as usize).min(part.len().saturating_sub(1)));
        (at(0.5).copied(), at(0.99).copied())
    };
    println!(
        "soak: {} samples, {} events, {} turns, {} late, {} agents spawned; daemon {}",
        samples.len(),
        stats.events,
        stats.turns.len(),
        stats.late,
        stats.spawned,
        if alive { "alive" } else { "DEAD" }
    );
    println!("  early {early:?}\n  late  {late:?}");
    println!(
        "  turns p50/p99 early {:?}, late {:?}",
        latency(&stats.turns, 1.0 / 6.0, 2.0 / 6.0),
        latency(&stats.turns, 5.0 / 6.0, 1.0)
    );
    println!(
        "  history p50/p99 early {:?}, late {:?}",
        latency(&stats.history, 1.0 / 6.0, 2.0 / 6.0),
        latency(&stats.history, 5.0 / 6.0, 1.0)
    );
    let half = samples.len() / 2;
    let grew = (
        per_input(&samples[sixth..half]),
        per_input(&samples[half..]),
    );
    for (i, path) in PATHS.iter().enumerate() {
        println!(
            "  {:<20} {} bytes at the end; per input {:.0}, then {:.0}",
            if path.is_empty() { "home" } else { path },
            last.disk[i],
            grew.0[i],
            grew.1[i]
        );
    }
    println!("  kept in {}", root.display());

    assert!(alive, "the daemon died");
    assert_eq!(stats.late, 0, "events went unanswered");
    assert!(
        late.rss_p50 <= early.rss_p50 + early.rss_p50 / 10 + 1024,
        "RSS rose: p50 {} KB, then {} KB",
        early.rss_p50,
        late.rss_p50
    );
    assert!(
        late.rss_max <= early.rss_max + early.rss_max / 4 + 2048,
        "RSS peaks rose: {} KB, then {} KB",
        early.rss_max,
        late.rss_max
    );
    assert!(
        late.threads <= early.threads + 4,
        "threads rose: {early:?} {late:?}"
    );
    assert!(
        late.fds <= early.fds + 8,
        "file descriptors rose: {early:?} {late:?}"
    );
    assert!(
        late.children <= early.children.max(5),
        "agent processes rose: {early:?} {late:?}"
    );
    // Growth per input stays what it was: nothing grows faster as the home grows.
    assert!(
        grew.1[0] <= grew.0[0] * 1.5 + 1024.0,
        "disk growth per input rose: {:.0} bytes, then {:.0}",
        grew.0[0],
        grew.1[0]
    );
    let memory = PATHS.iter().position(|p| *p == "mind/MEMORY.md").unwrap();
    assert!(last.disk[memory] <= 16 * 1024, "MEMORY.md outgrew its cap");
    let run = PATHS.iter().position(|p| *p == "run").unwrap();
    assert!(
        last.disk[run] <= 64 * 1024,
        "run/ grew: {} bytes",
        last.disk[run]
    );
}

/// Serves OpenAI's chat completions on loopback, as a model would.
async fn serve_model(listener: TcpListener) {
    let calls = Arc::new(AtomicU64::new(0));
    while let Ok((socket, _)) = listener.accept().await {
        tokio::spawn(model_connection(socket, calls.clone()));
    }
}

/// One keep-alive connection: each request is read whole, and its answer written in pieces.
async fn model_connection(mut socket: TcpStream, calls: Arc<AtomicU64>) {
    let mut buffer = Vec::new();
    while let Some((head, body)) = request(&mut socket, &mut buffer).await {
        // The warm-up asks for the models.
        let (kind, body) = if head.starts_with("GET") {
            (
                "application/json",
                r#"{"object":"list","data":[]}"#.to_owned(),
            )
        } else {
            let n = calls.fetch_add(1, Ordering::Relaxed);
            let request: Value = serde_json::from_slice(&body).unwrap_or_default();
            ("text/event-stream", events(&request, body.len(), n))
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        for piece in body.as_bytes().chunks(512) {
            if socket.write_all(piece).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

/// The next request on a connection, head and body; `None` once the client hangs up.
async fn request(socket: &mut TcpStream, buffer: &mut Vec<u8>) -> Option<(String, Vec<u8>)> {
    loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
            let length = head.lines().find_map(|line| {
                let line = line.to_ascii_lowercase();
                line.strip_prefix("content-length:")?
                    .trim()
                    .parse::<usize>()
                    .ok()
            });
            let total = end + 4 + length.unwrap_or(0);
            if buffer.len() >= total {
                let body = buffer[end + 4..total].to_vec();
                buffer.drain(..total);
                return Some((head, body));
            }
        }
        let mut chunk = [0u8; 16 * 1024];
        let n = socket.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..n]);
    }
}

/// The answer to one request as server-sent events, its usage counting four bytes a token and three
/// quarters of the prompt as cached.
fn events(request: &Value, bytes: usize, n: u64) -> String {
    let (text, call) = reply(request, n);
    let words: Vec<&str> = text.split_inclusive(' ').collect();
    let mut events: Vec<Value> = words
        .chunks(8)
        .map(|piece| json!({"choices": [{"index": 0, "delta": {"content": piece.concat()}}]}))
        .collect();
    if let Some((name, args)) = &call {
        let function = json!({"name": name, "arguments": args.to_string()});
        let call = json!({"index": 0, "id": format!("call_{n}"), "type": "function", "function": function});
        events.push(json!({"choices": [{"index": 0, "delta": {"tool_calls": [call]}}]}));
    }
    let (prompt, output) = (bytes / 4, text.len() / 4 + 1);
    let usage = json!({"prompt_tokens": prompt, "completion_tokens": output, "total_tokens": prompt + output,
                       "prompt_tokens_details": {"cached_tokens": prompt * 3 / 4}});
    let finish = if call.is_some() { "tool_calls" } else { "stop" };
    events.push(
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": finish}], "usage": usage}),
    );
    let mut body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    body
}

/// What the model says to a request, and the tool it calls, if any: after a tool's result, a word; the
/// dream files a line; a checkpoint sums up; the owner's cues pick a tool; anything else gets a reply of
/// 20 to 300 words.
fn reply(request: &Value, n: u64) -> (String, Option<(&'static str, Value)>) {
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let text = |message: &Value| match &message["content"] {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|p| p["text"].as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    };
    let system = messages.first().map(text).unwrap_or_default();
    let last = messages.last().cloned().unwrap_or_default();
    if last["role"] == "tool" {
        return ("Done; that is what it holds.".into(), None);
    }
    let said = text(&last);
    if system.starts_with("You are the dream.") {
        return dream(&said);
    }
    if said.starts_with("[checkpoint]") {
        let summary = format!(
            "- [durable] (owner #{n}, 2026-11-15) The owner talked through soak round {n}."
        );
        return (summary, None);
    }
    // The owner's words follow the header line.
    let owner = said
        .split_once('\n')
        .map_or(said.as_str(), |(_, rest)| rest);
    if let Some(fact) = owner.strip_prefix("Note this: ") {
        return (
            "Noted.".into(),
            Some(("note", json!({"text": fact, "pin": n.is_multiple_of(3)}))),
        );
    }
    if let Some(task) = owner.strip_prefix("Start a task: ") {
        let args = json!({"task": task, "title": "Soak task"});
        return ("Started it.".into(), Some(("spawn", args)));
    }
    if owner.starts_with("Look in my memory.") {
        return (
            String::new(),
            Some(("read", json!({"path": "mind/MEMORY.md"}))),
        );
    }
    if owner.starts_with("Search my notes.") {
        return (
            String::new(),
            Some(("grep", json!({"pattern": "Soak", "path": "mind"}))),
        );
    }
    (chat(n), None)
}

/// The dream: a line in MEMORY.md citing the newest note it is shown, in place of the oldest such line once
/// there are 12, so the file stays bounded; nothing when no note is new.
fn dream(prompt: &str) -> (String, Option<(&'static str, Value)>) {
    let between = |start: &str, end: &str| {
        let rest = prompt.split_once(start).map_or("", |(_, rest)| rest);
        rest.split_once(end)
            .map_or("", |(inside, _)| inside)
            .to_owned()
    };
    let new = between("<new>", "</new>");
    let notes = new.lines().filter_map(|line| {
        let id = line.strip_prefix("- n")?.split(' ').next()?;
        id.parse::<u64>().ok()
    });
    let Some(note) = notes.max() else {
        return ("Nothing to file.".into(), None);
    };
    let memory = between("<file name=\"MEMORY.md\"", "</file>");
    let filed: Vec<&str> = memory
        .lines()
        .filter(|l| l.starts_with("- Soak line"))
        .collect();
    let line = format!("- Soak line from n{note}. (n{note})");
    let args = match filed.first() {
        Some(oldest) if filed.len() >= 12 => {
            json!({"file": "MEMORY.md", "old": oldest, "new": line, "cites": [format!("n{note}")]})
        }
        _ => json!({"file": "MEMORY.md", "new": line}),
    };
    (String::new(), Some(("edit", args)))
}

/// A reply of 20 to 300 words, the same for the same `n`.
fn chat(n: u64) -> String {
    const WORDS: [&str; 16] = [
        "the", "soak", "keeps", "talking", "about", "walks", "trains", "coffee", "plans", "and",
        "small", "things", "that", "matter", "today", "again",
    ];
    let mut rng = Rng(n.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let count = 20 + rng.below(281) as usize;
    let words: Vec<&str> = (0..count).map(|_| WORDS[rng.below(16) as usize]).collect();
    format!("{}.", words.join(" "))
}
