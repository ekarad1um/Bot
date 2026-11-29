//! `bot chat`: a channel in the terminal, in line mode with raw deltas.

use std::io::Write as _;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config;
use crate::context::channel_of;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How `bot chat` runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Send each line typed and print the replies.
    Lines,
    /// Send one message, print its reply and exit.
    Once(String),
    /// Print what every channel does.
    Observe,
    /// Print every frame as it came, a line of JSON each, for a program to follow.
    Frames,
}

/// Connects as the `cli` channel and runs until stdin ends, the one reply is done, or Ctrl-C when idle.
pub async fn chat(home: &Path, mode: Mode) -> Result<ExitCode> {
    let config = config::load(home)?;
    let cli = config.channel.iter().find(|c| c.name == "cli");
    let cli = cli.context("config.toml has no [[channel]] named cli")?;
    let token = cli.token.resolve(home).context("the cli channel's token")?;
    let url = format!("ws://{}/ws", config.hub.listen);
    let mut request = url.as_str().into_client_request()?;
    let bearer = format!("Bearer {token}").parse()?;
    request.headers_mut().insert(AUTHORIZATION, bearer);
    let (mut ws, _) = tokio_tungstenite::connect_async(request)
        .await
        .with_context(|| format!("cannot reach the daemon at {url}; is `bot serve` running?"))?;
    send(&mut ws, json!({"type": "hello"})).await?;
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let (mut screen, mut ready) = (Screen::default(), false);
    loop {
        tokio::select! {
            frame = ws.next() => {
                let text = match frame {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(_))) | None => bail!("the daemon closed the connection"),
                    Some(Err(e)) => return Err(e).context("the connection broke"),
                    Some(Ok(_)) => continue,
                };
                if mode == Mode::Frames {
                    // A reader that has gone, as `head` goes, ends the program rather than a panic.
                    if writeln!(std::io::stdout(), "{}", escaped(&text)).is_err() {
                        return Ok(ExitCode::SUCCESS);
                    }
                    continue;
                }
                let frame: Value = serde_json::from_str(&text).context("a frame the hub sent")?;
                if frame["type"] == "ready" && !ready {
                    ready = true;
                    if let Mode::Once(text) = &mode {
                        let id = id();
                        send(&mut ws, input(&id, text)).await?;
                        (screen.wanted, screen.since) = (Some(id), frame["seq"].as_u64().unwrap_or(0));
                    }
                }
                if let Some(code) = screen.show(&frame, &mode) {
                    return Ok(code);
                }
            }
            line = stdin.next_line(), if ready && mode == Mode::Lines => match line? {
                Some(line) if line.trim().is_empty() => {}
                Some(line) => send(&mut ws, input(&id(), &line)).await?,
                None => return Ok(ExitCode::SUCCESS),
            },
            signal = tokio::signal::ctrl_c() => {
                signal?;
                // An observer only watches: Ctrl-C ends it and leaves the other channels' turns be.
                match screen.current {
                    Some(turn) if mode != Mode::Observe => {
                        send(&mut ws, json!({"type": "interrupt", "turn": turn})).await?;
                    }
                    _ => return Ok(ExitCode::SUCCESS),
                }
            }
        }
    }
}

/// What the terminal shows, and which turn is ours.
#[derive(Default)]
struct Screen {
    current: Option<u64>,
    streamed: bool,
    wanted: Option<String>,
    once: Option<u64>,
    /// The hub's newest number when it was ready: the input `-m` sends is numbered past it.
    since: u64,
}

impl Screen {
    /// Prints a frame. Returns an exit code once the reply `-m` waits for is done.
    fn show(&mut self, frame: &Value, mode: &Mode) -> Option<ExitCode> {
        let observe = *mode == Mode::Observe;
        let field = |key: &str| shown(frame[key].as_str().unwrap_or_default());
        let (turn, eta) = (frame["turn"].as_u64(), frame["eta"].as_u64());
        let text = field("text");
        match frame["type"].as_str()? {
            "turn" => {
                let to = field("to");
                if observe {
                    eprintln!("── turn {} for {to}", turn.unwrap_or_default());
                }
                if observe || channel_of(&to) == "cli" {
                    (self.current, self.streamed) = (turn, false);
                }
                if matches!(&self.wanted, Some(wanted) if frame["cause"]["ref"] == *wanted) {
                    self.once = turn;
                }
            }
            "delta" if turn == self.current => match frame["kind"].as_str() {
                Some("text") => {
                    print!("{text}");
                    let _ = std::io::stdout().flush();
                    self.streamed = true;
                }
                Some("thinking") if observe => eprint!("\x1b[2m{text}\x1b[0m"),
                _ => {}
            },
            "step" if turn == self.current => {
                let parts = frame["parts"].as_array().into_iter().flatten();
                for call in parts.filter_map(|part| part.get("call")) {
                    let field = |key: &str| shown(call[key].as_str().unwrap_or_default());
                    let (name, brief) = (field("name"), agent::clip(&field("brief"), 80));
                    eprintln!("\x1b[2m· {name} {brief}\x1b[0m");
                }
            }
            "done" if turn.is_some() && (turn == self.current || turn == self.once) => {
                let reason = field("reason");
                if !self.streamed {
                    print!("{text}");
                }
                println!();
                if reason != "completed" {
                    eprintln!("[{reason}]");
                }
                self.current = None;
                if turn == self.once {
                    return Some(match reason.as_str() {
                        "error" => ExitCode::FAILURE,
                        _ => ExitCode::SUCCESS,
                    });
                }
            }
            // Words that steered a turn under way, or joined one another input began, are answered in it.
            "joined" if self.wanted.is_some() && self.once.is_none() => {
                let inputs = frame["inputs"].as_array().into_iter().flatten();
                if inputs.filter_map(Value::as_u64).any(|seq| seq > self.since) {
                    self.once = turn;
                }
            }
            "status" => match frame["kind"].as_str() {
                Some("retry") => eprintln!("[retrying in {} ms]", eta.unwrap_or_default()),
                Some("queued") => eprintln!("[queued behind another conversation]"),
                _ => {}
            },
            "message" => {
                for part in frame["parts"].as_array().into_iter().flatten() {
                    println!("{}", shown(part["text"].as_str().unwrap_or_default()));
                }
                // A command is answered by a message, and no turn follows it.
                if matches!(mode, Mode::Once(text) if text.starts_with('/')) {
                    return Some(ExitCode::SUCCESS);
                }
            }
            "input" if observe => {
                for part in frame["parts"].as_array().into_iter().flatten() {
                    let said = shown(part["text"].as_str().unwrap_or("[image]"));
                    eprintln!("> {}: {said}", field("channel"));
                }
            }
            "error" => {
                eprintln!("bot: {}: {}", field("code"), field("message"));
                // The one message was refused, so no reply will come.
                if let Mode::Once(_) = mode {
                    return Some(ExitCode::FAILURE);
                }
            }
            _ => {}
        }
        None
    }
}

/// Words for the terminal without its control characters, but for line ends and tabs, nor those that turn
/// text around: a page or an agent the model relays could clear the screen or rewrite what it shows.
fn shown(text: &str) -> String {
    let kept = |c: &char| (!c.is_control() || matches!(c, '\n' | '\t')) && !turns(*c);
    text.chars().filter(kept).collect()
}

/// A frame as the hub sent it, with each control character and each mark that turns text around written as
/// a JSON escape: the same words for a program, and nothing that works the terminal the line is read in.
fn escaped(frame: &str) -> String {
    let mut line = String::with_capacity(frame.len());
    for c in frame.chars() {
        if c.is_control() || turns(c) {
            line += &format!("\\u{:04x}", u32::from(c));
        } else {
            line.push(c);
        }
    }
    line
}

/// A mark that turns the text after it around.
fn turns(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn input(id: &str, text: &str) -> Value {
    json!({"type": "input", "id": id, "from": {"owner": true}, "parts": [{"text": text}]})
}

/// A new input id: the time, then a counter, so a restarted client never repeats one within minutes.
fn id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let ms = jiff::Timestamp::now().as_millisecond();
    format!("{ms:x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

async fn send(ws: &mut Ws, frame: Value) -> Result<()> {
    let sent = ws.send(Message::Text(frame.to_string().into())).await;
    sent.context("the connection broke")
}
