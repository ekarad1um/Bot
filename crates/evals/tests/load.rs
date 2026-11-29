//! The load test: with four agents streaming while the owner chats, the runtime's loop lag stays at a p99 of at most
//! 5 ms. Run it by hand, in release: `cargo test --release -p evals --test load -- --ignored --nocapture`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use daemon::supervisor::Limits;
use evals::faux_provider::{FauxProvider, Reply};
use futures_util::{SinkExt, StreamExt};
use llm::{Event, StopReason, ToolCall};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;

/// Updates each agent streams, one every `GAP` milliseconds: about 8 s each.
const UPDATES: usize = 4000;
const GAP: u64 = 2;
/// The owner's messages, each answered with `WORDS` deltas `DELTA` milliseconds apart.
const CHATS: usize = 20;
const WORDS: usize = 40;
const DELTA: u64 = 5;

fn home() -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let home = root.join("home");
    daemon::init::create(&home, None).unwrap();
    let words = json!({"say": "word "});
    let steps: Vec<Value> = (0..UPDATES)
        .flat_map(|_| [words.clone(), json!({"sleep": GAP})])
        .collect();
    std::fs::write(
        root.join("script.json"),
        json!({"turns": [steps]}).to_string(),
    )
    .unwrap();
    let faux = env!("CARGO_BIN_EXE_faux-acp");
    let agent = format!(
        "\n[agent.faux]\ncommand = [{faux:?}, {:?}]\nasks = true\nsandbox = true\n\n[profile.default]\nagent = \"faux\"\n",
        root.join("script.json").display().to_string()
    );
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap() + &agent;
    std::fs::write(home.join("config.toml"), config).unwrap();
    (root, home)
}

fn replies() -> Vec<Reply> {
    let spawn = |n: usize| {
        Event::ToolCall(ToolCall {
            id: format!("c{n}"),
            name: "spawn".into(),
            args: json!({"task": format!("Stream {n}."), "title": format!("Stream {n}")}),
            signature: None,
        })
    };
    let mut spawns: Vec<Event> = (1..=4).map(spawn).collect();
    spawns.push(Event::Stop {
        reason: StopReason::ToolUse,
    });
    let mut replies = vec![
        Reply {
            events: spawns,
            ..Reply::default()
        },
        Reply::text("Four are streaming."),
    ];
    let word = Event::TextDelta {
        text: "word ".into(),
    };
    let mut chat: Vec<Event> = vec![word; WORDS];
    chat.push(Event::Stop {
        reason: StopReason::End,
    });
    let chat = Reply {
        events: chat,
        delay_ms: DELTA,
        hang: false,
    };
    replies.extend(std::iter::repeat_n(chat, CHATS));
    replies
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, run by hand in release"]
async fn four_streaming_agents_and_a_chatting_owner_keep_the_loop_lag_p99_within_5_ms() {
    let (root, home) = home();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = daemon::config::load(&home).unwrap();
    let provider = Arc::new(FauxProvider::new(replies()));
    let limits = Limits {
        pool: false,
        ..Limits::default()
    };
    let served = home.clone();
    tokio::spawn(
        async move { daemon::serve::run(&served, &config, provider, listener, limits).await },
    );

    // The probe: how late a 10 ms sleep wakes, while it runs.
    let (lags, running) = (
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(AtomicBool::new(true)),
    );
    let probe = {
        let (lags, running) = (lags.clone(), running.clone());
        tokio::spawn(async move {
            while running.load(Ordering::Relaxed) {
                let start = Instant::now();
                tokio::time::sleep(Duration::from_millis(10)).await;
                let late = start.elapsed().saturating_sub(Duration::from_millis(10));
                lags.lock().unwrap().push(late);
            }
        })
    };

    let token = std::fs::read_to_string(home.join("secrets/cli.token")).unwrap();
    let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
    let bearer = format!("Bearer {}", token.trim()).parse().unwrap();
    request.headers_mut().insert(AUTHORIZATION, bearer);
    let (mut ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let send = |text: Value| Message::Text(text.to_string().into());
    ws.send(send(json!({"type": "hello"}))).await.unwrap();
    let mut done = 0;
    let started = Instant::now();
    let mut frames = 0usize;
    let mut said = 0;
    ws.send(send(
        json!({"type": "input", "id": "start", "from": {"owner": true},
                         "parts": [{"text": "Start four streams."}]}),
    ))
    .await
    .unwrap();
    while done < 1 + CHATS {
        let frame = tokio::time::timeout(Duration::from_secs(30), ws.next()).await;
        let Message::Text(text) = frame.expect("a frame").unwrap().unwrap() else {
            continue;
        };
        frames += 1;
        let frame: Value = serde_json::from_str(&text).unwrap();
        if frame["type"] == "done" {
            done += 1;
            if said < CHATS {
                said += 1;
                let input = json!({"type": "input", "id": format!("i{said}"), "from": {"owner": true},
                                   "parts": [{"text": "How is it going?"}]});
                ws.send(send(input)).await.unwrap();
            }
        }
    }
    let busy = started.elapsed();
    running.store(false, Ordering::Relaxed);
    probe.await.unwrap();
    // Each update the agents sent is a line of their transcripts.
    let transcripts = std::fs::read_dir(home.join("log/agents"))
        .unwrap()
        .flatten();
    let transcripts = transcripts.filter(|f| f.path().extension().is_some_and(|e| e == "jsonl"));
    let lines = |f: std::fs::DirEntry| std::fs::read_to_string(f.path()).unwrap().lines().count();
    let streamed: usize = transcripts.map(lines).sum();
    let _ = std::fs::remove_dir_all(&root);

    let mut lags = lags.lock().unwrap().clone();
    lags.sort();
    let at = |p: f64| lags[((lags.len() as f64 * p) as usize).min(lags.len() - 1)];
    let (p50, p99, max) = (at(0.50), at(0.99), *lags.last().unwrap());
    println!(
        "{} samples over {busy:?}, {frames} frames to the owner, {streamed} transcript lines from the agents: \
         loop lag p50 {p50:?}, p99 {p99:?}, max {max:?}",
        lags.len()
    );
    assert!(
        busy < Duration::from_millis(UPDATES as u64 * GAP),
        "the chat ended while the agents streamed"
    );
    assert!(
        streamed > 4 * 1000,
        "the agents streamed while the owner chatted: {streamed}"
    );
    assert!(p99 <= Duration::from_millis(5), "p99 {p99:?}");
}
