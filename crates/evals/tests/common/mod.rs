//! The harness the daemon's end-to-end tests share: a home whose agents are `faux-acp`, the daemon on the
//! faux provider, and a channel client.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use daemon::log::{Entry, Log};
use daemon::supervisor::Limits;
use evals::faux_provider::{FauxProvider, Reply};
use futures_util::{SinkExt, StreamExt};
use llm::Part;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub struct Home(pub PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

/// A home whose default profile runs `faux-acp` with this script.
pub fn home(tag: &str, script: &Value) -> Home {
    let root = std::env::temp_dir().join(format!("delegation-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let home = root.canonicalize().unwrap().join("home");
    daemon::init::create(&home, None).unwrap();
    let path = root.join("script.json");
    std::fs::write(&path, script.to_string()).unwrap();
    let faux = env!("CARGO_BIN_EXE_faux-acp");
    let agent = format!(
        "\n[agent.faux]\ncommand = [{faux:?}, {:?}, \"record.jsonl\"]\nasks = true\nsandbox = true\n\n\
         [profile.default]\nagent = \"faux\"\n",
        path.display().to_string()
    );
    let config = home.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap() + &agent;
    std::fs::write(config, text).unwrap();
    Home(home)
}

pub async fn serve(home: &Path, replies: Vec<Reply>) -> (SocketAddr, Arc<FauxProvider>) {
    let limits = Limits {
        pool: false,
        ..Limits::default()
    };
    serve_with(home, replies, limits).await
}

/// The daemon on the faux provider, under these limits.
pub async fn serve_with(
    home: &Path,
    replies: Vec<Reply>,
    limits: Limits,
) -> (SocketAddr, Arc<FauxProvider>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = Arc::new(FauxProvider::new(replies));
    let config = daemon::config::load(home).unwrap();
    let (home, model) = (home.to_path_buf(), provider.clone());
    tokio::spawn(async move { daemon::serve::run(&home, &config, model, listener, limits).await });
    (addr, provider)
}

pub struct Client(pub WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Client {
    pub async fn connect(addr: SocketAddr, home: &Path) -> Client {
        Client::hello(addr, home, "cli", None).await
    }

    /// Connects as another channel, by its token in `secrets/`, resuming after `seq` if given.
    pub async fn connect_as(
        addr: SocketAddr,
        home: &Path,
        channel: &str,
        resume: Option<u64>,
    ) -> Client {
        Client::hello(addr, home, channel, resume).await
    }

    /// Connects, and has the hub replay what it sent after `seq`: a turn the daemon ran at boot is seen
    /// even when it ended before the connection.
    pub async fn resume(addr: SocketAddr, home: &Path, seq: u64) -> Client {
        Client::hello(addr, home, "cli", Some(seq)).await
    }

    async fn hello(addr: SocketAddr, home: &Path, channel: &str, resume: Option<u64>) -> Client {
        let token = home.join(format!("secrets/{channel}.token"));
        let token = std::fs::read_to_string(token).unwrap();
        let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
        let bearer = format!("Bearer {}", token.trim()).parse().unwrap();
        request.headers_mut().insert(AUTHORIZATION, bearer);
        let (ws, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        let mut client = Client(ws);
        client
            .send(json!({"type": "hello", "resume": resume}))
            .await;
        assert_eq!(client.next().await["type"], "ready");
        client
    }

    pub async fn send(&mut self, frame: Value) {
        let text = frame.to_string().into();
        self.0.send(Message::Text(text)).await.unwrap();
    }

    pub async fn say(&mut self, id: &str, text: &str) {
        let input =
            json!({"type": "input", "id": id, "from": {"owner": true}, "parts": [{"text": text}]});
        self.send(input).await;
    }

    pub async fn next(&mut self) -> Value {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.0.next());
            let message = message.await.expect("a frame in time").unwrap().unwrap();
            if let Message::Text(text) = message {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    /// A command's answer. Each is sent under an id of its own, as a channel sends it: the hub takes a
    /// repeated id for a retry.
    pub async fn command(&mut self, text: &str) -> String {
        static SENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.say(&format!("command-{n}"), text).await;
        let frames = self.until(1, |f| f["type"] == "message").await;
        let text = frames.last().unwrap()["parts"][0]["text"].as_str();
        text.unwrap().to_owned()
    }

    /// Frames up to and including the `count`th that matches.
    pub async fn until(&mut self, count: usize, wanted: impl Fn(&Value) -> bool) -> Vec<Value> {
        let (mut frames, mut seen) = (Vec::new(), 0);
        while seen < count {
            let frame = self.next().await;
            seen += usize::from(wanted(&frame));
            frames.push(frame);
        }
        frames
    }
}

pub fn text_of(message: &llm::Message) -> String {
    let texts = message.parts.iter().filter_map(|part| match part {
        Part::Text { text } | Part::ToolResult { text, .. } => Some(text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

pub fn call(id: &str, name: &str, args: Value) -> llm::ToolCall {
    llm::ToolCall {
        id: id.into(),
        name: name.into(),
        args,
        signature: None,
    }
}

/// The results the main agent read in its `n`th model call.
pub fn results(provider: &FauxProvider, n: usize) -> Vec<String> {
    let request = &provider.requests()[n];
    let parts = request.messages.last().unwrap().parts.iter();
    let results = parts.filter_map(|part| match part {
        Part::ToolResult { text, .. } => Some(text.clone()),
        _ => None,
    });
    results.collect()
}

/// The seq the log gave the input with this channel id.
pub fn seq_of(home: &Path, id: &str) -> u64 {
    let (_, records) = Log::open(home).unwrap();
    let input = records
        .iter()
        .find(|r| matches!(&r.entry, Entry::Input { input, .. } if input.id == id));
    input.expect("the input was logged").seq
}

/// Each logged message's turn and whether it is private, in log order.
pub fn privacy(home: &Path) -> Vec<(u64, bool)> {
    let (_, records) = Log::open(home).unwrap();
    let messages = records.iter().filter_map(|r| match &r.entry {
        Entry::Message { turn, private, .. } => Some((*turn, *private)),
        _ => None,
    });
    messages.collect()
}

/// The first line of the newest message in the `n`th model call.
pub fn header(provider: &FauxProvider, n: usize) -> String {
    let text = text_of(provider.requests()[n].messages.last().unwrap());
    text.lines().next().unwrap().to_owned()
}
