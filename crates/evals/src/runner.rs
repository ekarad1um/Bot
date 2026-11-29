//! One trial of a scenario: a fresh home, the daemon in-process behind its real hub, the agent its spawns
//! start, and a client that measures each turn from the input frame.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use daemon::log::{Entry, Event, Record};
use futures_util::{SinkExt, StreamExt};
use llm::{Part, Provider, Request, Usage};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::Instant as Deadline;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;

use crate::faux_acp::{Script, Step};
use crate::faux_provider::FauxProvider;
use crate::scenario::{Scenario, Turn};

/// How long one turn may take, from its input or the end of the turn before it.
const TURN_MAX: Duration = Duration::from_secs(120);
/// The wait before the first input.
const SETTLE: Duration = Duration::from_secs(1);
/// How long no turn may start before the owner speaks: a turn an agent's event started then would take the
/// owner's message in as a steer.
const QUIET: Duration = Duration::from_millis(500);

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Which model answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arm {
    /// The scenario's scripted replies.
    Faux,
    /// The home's `main` slot, as `bot serve` would build it.
    Main,
}

/// What `spawn` starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Agents {
    /// Nothing: no agent is configured.
    None,
    /// `faux-acp` at this path, playing the scenario's script, as the one profile `default`.
    Faux(PathBuf),
    /// The agent that `bot init --agent` configures under this name.
    Named(String),
}

impl Agents {
    /// Its name in the results.
    pub fn name(&self) -> &str {
        match self {
            Agents::None => "none",
            Agents::Faux(_) => "faux",
            Agents::Named(name) => name,
        }
    }
}

/// Changes to the home's `[slot.main]` for a comparison run.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// Another model id.
    pub model: Option<String>,
    /// Another effort.
    pub effort: Option<String>,
}

/// One trial: a line of the results file.
#[derive(Debug, Serialize)]
pub struct Trial {
    /// The scenario directory's name.
    pub suite: String,
    /// The scenario.
    pub scenario: String,
    /// Whether it is a core scenario.
    pub core: bool,
    /// `faux`, or the slot's `provider/model`.
    pub arm: String,
    /// What `spawn` started: `none`, `faux`, or an agent's name.
    pub agent: String,
    /// Which trial of this scenario, from 0.
    pub trial: u32,
    /// When it ran.
    pub ts: String,
    /// The medium every owner input named: `chat`, the channel's own, unless a run sets `speech` or `mail`.
    pub medium: String,
    /// Each turn, up to the first whose calls were wrong.
    pub turns: Vec<TurnResult>,
    /// Why a turn's route was not its cause's: an input's origin, or the route its agent was spawned on.
    pub misrouted: Option<String>,
    /// Whether every turn made the calls it should have.
    pub decided: bool,
    /// Whether every turn passed.
    pub success: bool,
    /// The trial's wall time.
    pub wall_s: f64,
    /// Tokens over the main turns' calls, as their `done` records hold them.
    pub usage: Usage,
    /// Tokens over every call, the checkpoints' and the dreams' included, as the provider reported them.
    pub spent: Usage,
    /// Calls to the model, warm-ups aside: what the trial spent of a key.
    pub requests: u32,
}

/// One turn of a trial.
#[derive(Debug, Default, Serialize)]
pub struct TurnResult {
    /// The scenario's step it played, from 0; unset for a turn no step expected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
    /// `owner`, or the agent whose event started it.
    pub cause: String,
    /// The tools it called, in order.
    pub calls: Vec<String>,
    /// Each call's arguments, in the same order.
    pub args: Vec<Value>,
    /// To the first visible text: from the input frame, or for an agent's turn from its start.
    pub first_text_ms: Option<u64>,
    /// From the input frame, or the end of the turn before it, to `done`.
    pub done_ms: u64,
    /// How the turn ended.
    pub reason: String,
    /// Whether its calls were right.
    pub decided: bool,
    /// Whether it passed every check.
    pub ok: bool,
    /// Why it failed.
    pub why: Option<String>,
    /// Why its answer was not written for the run's medium; unset when it was, or is not judged.
    pub off_medium: Option<String>,
    /// The whole answer.
    pub answer: String,
    /// The files the word checks read in place of the answer, each under its name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read: Option<String>,
}

/// How a run is set up.
#[derive(Clone, Debug)]
pub struct Setup {
    /// Which model answers.
    pub arm: Arm,
    /// What `spawn` starts.
    pub agents: Agents,
    /// Changes to the main slot.
    pub overrides: Overrides,
    /// The medium every owner input names, when it is not the channel's.
    pub medium: Option<String>,
    /// Whether a trial that passed keeps its home, for a look afterwards.
    pub keep: bool,
    /// Whether the main agent has `note`; without it, the dream alone keeps memory.
    pub note: bool,
    /// The calls a trial may make; the rest are refused.
    pub max_calls: Option<u32>,
    /// Where each call's prompt, as parts that a cache could reuse, and its usage are written, a line each.
    pub trace: Option<PathBuf>,
    /// The idle time before the daemon's quiet checkpoint, in place of its own; a step's `gap` of 15
    /// minutes or more waits it out.
    pub quiet: Option<Duration>,
}

/// Runs one trial in `scratch`. Agents it starts live until the runtime that runs it is dropped.
pub async fn trial(
    suite: &str,
    scenario: &Scenario,
    setup: &Setup,
    trial: u32,
    scratch: &Path,
) -> Result<Trial> {
    let (arm, agents, overrides) = (setup.arm, &setup.agents, &setup.overrides);
    let home = scratch.join(format!("{}-{trial}", scenario.name));
    let _ = std::fs::remove_dir_all(&home);
    let template = match agents {
        Agents::Named(name) => Some(daemon::init::agent(name)?),
        _ => None,
    };
    daemon::init::create(&home, template)?;
    for (path, text) in &scenario.files {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().expect("a file has a parent"))?;
        std::fs::write(path, text)?;
    }
    // What the scenario adds to the config, such as a mark, after what `init` wrote.
    let path = home.join("config.toml");
    std::fs::write(
        &path,
        std::fs::read_to_string(&path)? + "\n" + &scenario.config,
    )?;
    overrides.apply(&home)?;
    if let Agents::Faux(faux) = agents {
        let script = scratch.join(format!("{}-{trial}.json", scenario.name));
        faux_agent(&home, faux, scenario.agent.as_ref(), &script)?;
    }
    let config = daemon::config::load(&home)?;
    let (provider, name): (Arc<dyn Provider>, String) = match arm {
        Arm::Faux => {
            let replies = scenario.turn.iter().flat_map(|t| t.reply.clone());
            (Arc::new(FauxProvider::new(replies)), "faux".into())
        }
        Arm::Main => {
            let main = &config.slot.main;
            let name = format!("{}/{}", main.provider, main.model);
            (Arc::new(daemon::serve::slot(&home, &config)?), name)
        }
    };
    let (requests, spent) = (Arc::new(AtomicU32::new(0)), Arc::new(Mutex::default()));
    let trace = match &setup.trace {
        Some(path) => Some(Arc::new(Mutex::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?,
        ))),
        None => None,
    };
    let step = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(Counted {
        provider,
        calls: requests.clone(),
        spent: spent.clone(),
        cap: setup.max_calls.unwrap_or(u32::MAX),
        trace: trace.map(|file| (file, step.clone(), Instant::now())),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (served, note, quiet, stall) = (home.clone(), setup.note, setup.quiet, scenario.stall);
    let task = tokio::spawn(async move {
        let mut limits = daemon::supervisor::Limits {
            note,
            ..Default::default()
        };
        limits.quiet = quiet.unwrap_or(limits.quiet);
        limits.stall = stall.map_or(limits.stall, Duration::from_secs);
        daemon::serve::run(&served, &config, provider, listener, limits).await
    });
    let started = Instant::now();
    let medium = setup.medium.as_deref();
    let pace = (step, setup.quiet);
    let turns = talk(&home, &addr.to_string(), scenario, medium, pace).await;
    task.abort();
    let turns = turns?;
    let records = records(&home)?;
    let (usage, misrouted) = (usage(&records), misrouted(&records));
    let decided = turns.iter().all(|t| t.decided);
    let all = turns.len() >= scenario.turn.len();
    let success = turns.iter().all(|t| t.ok) && all && misrouted.is_none();
    if success && !setup.keep {
        let _ = std::fs::remove_dir_all(&home);
    }
    Ok(Trial {
        suite: suite.into(),
        scenario: scenario.name.clone(),
        core: scenario.core,
        arm: name,
        agent: agents.name().into(),
        trial,
        ts: jiff::Timestamp::now()
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
        medium: medium.unwrap_or("chat").into(),
        turns,
        misrouted,
        decided,
        success,
        wall_s: started.elapsed().as_secs_f64(),
        usage,
        spent: *spent.lock().expect("no panic while holding the lock"),
        requests: requests.load(Ordering::Relaxed),
    })
}

/// A provider that counts the calls that generate, adds up the tokens each reports, and refuses every call
/// past `cap`, which bounds what a run on a key spends.
struct Counted {
    provider: Arc<dyn Provider>,
    calls: Arc<AtomicU32>,
    spent: Arc<Mutex<Usage>>,
    cap: u32,
    /// The trace file, the scenario's step, and when the trial began.
    trace: Option<(Arc<Mutex<std::fs::File>>, Arc<AtomicUsize>, Instant)>,
}

impl Provider for Counted {
    fn stream(&self, request: Request, cancel: CancellationToken) -> mpsc::Receiver<llm::Event> {
        let traced = self.trace.as_ref().map(|(file, step, started)| {
            let at =
                json!({"step": step.load(Ordering::Relaxed), "ms": started.elapsed().as_millis()});
            (file.clone(), at, fingerprint(&request))
        });
        // A warm-up asks for no tokens.
        if request.max_tokens == 0 {
            if let Some((file, mut line, request)) = traced {
                (line["request"], line["usage"]) = (request, Value::Null);
                write_line(&file, &line);
            }
            return self.provider.stream(request, cancel);
        }
        let take = |n: u32| (n < self.cap).then_some(n + 1);
        if self
            .calls
            .try_update(Ordering::Relaxed, Ordering::Relaxed, take)
            .is_err()
        {
            let message = format!("the run has made the {} calls it may", self.cap);
            let error = llm::ProviderError {
                kind: llm::ErrorKind::Fatal,
                message,
            };
            let (tx, rx) = mpsc::channel(1);
            let stop = llm::Event::Stop {
                reason: llm::StopReason::Error(error),
            };
            tx.try_send(stop).expect("a new channel has room");
            return rx;
        }
        let (mut events, spent) = (self.provider.stream(request, cancel), self.spent.clone());
        let (tx, rx) = mpsc::channel(llm::STREAM_CAPACITY);
        tokio::spawn(async move {
            // The last usage wins: some providers repeat it on every chunk.
            let mut last = Usage::default();
            while let Some(event) = events.recv().await {
                if let llm::Event::Usage(usage) = &event {
                    last = *usage;
                }
                if tx.send(event).await.is_err() {
                    break;
                }
            }
            add(
                &mut spent.lock().expect("no panic while holding the lock"),
                last,
            );
            if let Some((file, mut line, request)) = traced {
                (line["request"], line["usage"]) = (request, json!(last));
                write_line(&file, &line);
            }
        });
        rx
    }
}

/// What a request sends, for a simulation of what a provider's cache would reuse: its tools, its system
/// prompt and each message as a hash and a size in tokens, at four bytes a token and 1,000 an image; and
/// what else keys a cache.
fn fingerprint(request: &Request) -> Value {
    let part = |text: String, images: usize| {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        json!([
            format!("{:016x}", hasher.finish()),
            text.len() / 4 + images * 1000
        ])
    };
    let images = |m: &llm::Message| {
        m.parts
            .iter()
            .filter(|p| matches!(p, Part::Image { .. }))
            .count()
    };
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|m| part(serde_json::to_string(m).unwrap_or_default(), images(m)))
        .collect();
    let checkpoint = request.messages.last().is_some_and(|m| {
        m.parts
            .iter()
            .any(|p| matches!(p, Part::Text { text } if text.starts_with("[checkpoint]")))
    });
    let kind = match () {
        _ if request.max_tokens == 0 => "warm",
        _ if request.system == daemon::dream::ASK => "dream",
        _ if checkpoint => "checkpoint",
        _ => "main",
    };
    json!({
        "kind": kind,
        "tools": part(serde_json::to_string(&request.tools).unwrap_or_default(), 0),
        "system": part(request.system.clone(), 0),
        "messages": messages,
        "choice": request.tool_choice,
        "effort": request.effort,
    })
}

fn write_line(file: &Mutex<std::fs::File>, line: &Value) {
    let mut file = file.lock().expect("no panic while holding the lock");
    if let Err(e) = writeln!(file, "{line}") {
        eprintln!("bot-evals: the trace: {e}");
    }
}

fn add(total: &mut Usage, usage: Usage) {
    total.input += usage.input;
    total.output += usage.output;
    total.cache_read += usage.cache_read;
    total.cache_write += usage.cache_write;
}

/// Adds `faux-acp` playing `script`, or working until it is stopped, as the agent of the one profile
/// `default`, configured as `bot init --agent pi` configures pi. The script is kept outside the home, where
/// the main agent cannot read it.
fn faux_agent(home: &Path, faux: &Path, script: Option<&Script>, path: &Path) -> Result<()> {
    let hang = Script {
        turns: vec![vec![Step::Hang]],
        steering: true,
        system_prompt: true,
        thought_level: true,
        banner: None,
        steer_after_ms: 0,
    };
    std::fs::write(path, serde_json::to_string(script.unwrap_or(&hang))?)?;
    let agent = format!(
        "\n[agent.helper]\ncommand = [{:?}, {:?}]\nasks = false\nsandbox = false\n\n\
         [profile.default]\nagent = \"helper\"\naccept_risk = true\n",
        faux.display().to_string(),
        path.display().to_string()
    );
    let config = home.join("config.toml");
    let text = std::fs::read_to_string(&config)? + &agent;
    std::fs::write(&config, text)?;
    Ok(())
}

/// Plays each turn on `cli` as the owner, or waits for the turn an agent's event starts, until a turn makes
/// the wrong calls. A turn that no step expected fails the trial.
async fn talk(
    home: &Path,
    addr: &str,
    scenario: &Scenario,
    medium: Option<&str>,
    (step, idle): (Arc<AtomicUsize>, Option<Duration>),
) -> Result<Vec<TurnResult>> {
    let token = std::fs::read_to_string(home.join("secrets/cli.token"))?;
    let mut request = format!("ws://{addr}/ws").into_client_request()?;
    request
        .headers_mut()
        .insert(AUTHORIZATION, format!("Bearer {}", token.trim()).parse()?);
    let mut ws = loop {
        match tokio_tungstenite::connect_async(request.clone()).await {
            Ok((ws, _)) => break ws,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };
    ws.send(Message::Text(json!({"type": "hello"}).to_string().into()))
        .await?;
    // A daemon starts long before its first input; this lets the boot warm-up finish, as it would.
    tokio::time::sleep(SETTLE).await;
    let mut results = Vec::new();
    for (n, turn) in scenario.turn.iter().enumerate() {
        step.store(n, Ordering::Relaxed);
        if let Some(idle) = idle.filter(|_| turn.gap.unwrap_or(0) >= 15) {
            rest(home, idle).await?;
        }
        if let Some(say) = turn.say.as_deref().filter(|say| say.starts_with('/')) {
            if let Some(extra) = quiet(&mut ws, home).await? {
                results.push(extra);
                if !scenario.keep_going {
                    break;
                }
            }
            let mut result = command(&mut ws, home, &format!("t{n}"), say, turn).await?;
            result.step = Some(n);
            results.push(result);
            continue;
        }
        let start = match &turn.say {
            Some(say) => {
                if let Some(extra) = quiet(&mut ws, home).await? {
                    results.push(extra);
                    if !scenario.keep_going {
                        break;
                    }
                }
                let id = format!("t{n}");
                let from = json!({"owner": true, "conv": turn.conv});
                let mut parts = vec![json!({"text": say})];
                if let Some(data) = &turn.photo {
                    // The hub reads the type from the bytes.
                    parts.push(json!({"image": {"mime": "image/png", "data": data}}));
                }
                let mut input = json!({"type": "input", "id": id, "from": from, "parts": parts});
                if let Some(medium) = medium {
                    input["medium"] = json!(medium);
                }
                ws.send(Message::Text(input.to_string().into())).await?;
                Start::Input(id)
            }
            None => Start::Agent,
        };
        let mut result = follow(&mut ws, home, start, Some(turn)).await?;
        result.step = Some(n);
        if let Some(medium) = medium.filter(|_| !result.answer.trim().is_empty()) {
            result.off_medium = crate::scenario::medium(medium, &result.answer);
        }
        let wrong = !result.decided;
        results.push(result);
        if wrong && !scenario.keep_going {
            break;
        }
    }
    if results.iter().all(|t| t.ok)
        && let Some(extra) = quiet(&mut ws, home).await?
    {
        results.push(extra);
    }
    Ok(results)
}

/// What starts the turn to follow.
enum Start {
    /// The owner's input with this id.
    Input(String),
    /// The next event of an agent.
    Agent,
    /// It has started: this turn, by this agent.
    Started(u64, String),
}

/// Waits `QUIET` for a turn to start. One that does is followed to its end and failed, since no step expected it.
async fn quiet(ws: &mut Ws, home: &Path) -> Result<Option<TurnResult>> {
    let deadline = Deadline::now() + QUIET;
    while let Ok(frame) = tokio::time::timeout_at(deadline, next(ws)).await {
        let frame = frame?;
        if frame["type"] == "turn" {
            let turn = frame["turn"].as_u64().unwrap_or_default();
            let cause = frame["cause"]["ref"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let mut extra = follow(ws, home, Start::Started(turn, cause), None).await?;
            extra.why = Some(format!(
                "{} started a turn that no step expected",
                extra.cause
            ));
            (extra.decided, extra.ok) = (false, false);
            return Ok(Some(extra));
        }
    }
    Ok(None)
}

/// Follows a turn to its `done` and checks it. A turn that does not end in time fails.
async fn follow(
    ws: &mut Ws,
    home: &Path,
    start: Start,
    checks: Option<&Turn>,
) -> Result<TurnResult> {
    let since = Instant::now();
    let deadline = Deadline::now() + TURN_MAX;
    let (mut current, mut cause) = match &start {
        Start::Started(turn, cause) => (Some(*turn), cause.clone()),
        _ => (None, String::new()),
    };
    let (mut began, mut first) = (since, None);
    let (reason, answer) = loop {
        let Ok(frame) = tokio::time::timeout_at(deadline, next(ws)).await else {
            return Ok(TurnResult {
                cause,
                done_ms: since.elapsed().as_millis() as u64,
                why: Some(format!("no turn ended within {} s", TURN_MAX.as_secs())),
                ..TurnResult::default()
            });
        };
        let frame = frame?;
        let this = frame["turn"].as_u64().is_some() && frame["turn"].as_u64() == current;
        match frame["type"].as_str().unwrap_or_default() {
            "turn" if current.is_none() => {
                let theirs = match &start {
                    Start::Input(id) => frame["cause"]["ref"] == id.as_str(),
                    _ => frame["cause"]["kind"] == "agent",
                };
                if theirs {
                    current = frame["turn"].as_u64();
                    cause = match &start {
                        Start::Input(_) => "owner".to_owned(),
                        _ => frame["cause"]["ref"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    };
                    if !matches!(start, Start::Input(_)) {
                        began = Instant::now();
                    }
                }
            }
            "delta" if this && frame["kind"] == "text" => {
                first.get_or_insert(began.elapsed());
            }
            "done" if this => {
                let text = |key: &str| frame[key].as_str().unwrap_or_default().to_owned();
                break (text("reason"), text("text"));
            }
            "error" => bail!("the hub refused a frame: {frame}"),
            _ => {}
        }
    };
    let turn = current.expect("a turn ends only once it has started");
    let records = records(home)?;
    let (calls, args) = calls(&records, turn);
    // What the turn sent to its own route the owner hears as well as its reply.
    let route = records.iter().find_map(|r| match &r.entry {
        Entry::Turn { to, .. } if r.seq == turn => Some(to.as_str()),
        _ => None,
    });
    let spoken = calls.iter().zip(&args).filter_map(|(call, args)| {
        let own = call == "message:route" && args["to"].as_str() == route;
        own.then(|| args["text"].as_str().unwrap_or_default())
    });
    let answer = std::iter::once(answer.as_str())
        .chain(spoken)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let decision = checks.and_then(|c| c.decide(&calls, &args));
    let read = checks.and_then(|c| read(home, &c.read));
    let why = decision
        .clone()
        .or_else(|| checks.and_then(|c| c.judge(read.as_deref().unwrap_or(&answer), &calls)))
        .or_else(|| checks.filter(|c| c.clean).and_then(|_| unclean(home)))
        .or_else(|| checks.filter(|c| c.pinned).and_then(|_| unpinned(home)))
        .or_else(|| crate::scenario::recites(&answer))
        .or_else(|| crate::scenario::runs_on(&answer))
        .or_else(|| crate::scenario::imitates(&answer))
        .or_else(|| (reason != "completed").then(|| format!("the turn ended {reason}")));
    Ok(TurnResult {
        step: None,
        cause,
        calls,
        args,
        first_text_ms: first.map(|d| d.as_millis() as u64),
        done_ms: since.elapsed().as_millis() as u64,
        reason,
        decided: decision.is_none(),
        ok: why.is_none(),
        why,
        off_medium: None,
        answer,
        read,
    })
}

/// Sends a command and waits for what it does: its answer, then the checkpoint `/new` starts or the report
/// `/dream` ends with. The word checks read the answers, or the turn's files.
async fn command(ws: &mut Ws, home: &Path, id: &str, say: &str, turn: &Turn) -> Result<TurnResult> {
    let since = Instant::now();
    let checkpoints = |home: &Path| -> Result<usize> {
        let records = records(home)?;
        Ok(records
            .iter()
            .filter(|r| matches!(r.entry, Entry::Checkpoint { .. }))
            .count())
    };
    let before = checkpoints(home)?;
    let input =
        json!({"type": "input", "id": id, "from": {"owner": true}, "parts": [{"text": say}]});
    ws.send(Message::Text(input.to_string().into())).await?;
    let deadline = Deadline::now() + TURN_MAX;
    let late = |what: &str| TurnResult {
        cause: "owner".into(),
        done_ms: since.elapsed().as_millis() as u64,
        why: Some(format!("{what} within {} s", TURN_MAX.as_secs())),
        ..TurnResult::default()
    };
    let mut answers: Vec<String> = Vec::new();
    // `/dream` answers at once and reports when it ends.
    let waits = |answers: &[String]| match answers.first() {
        None => true,
        Some(first) => say == "/dream" && first.starts_with("Dreaming") && answers.len() < 2,
    };
    while waits(&answers) {
        let Ok(frame) = tokio::time::timeout_at(deadline, next(ws)).await else {
            return Ok(late(&format!("{say} was not answered")));
        };
        let frame = frame?;
        if frame["type"] == "message" && frame["turn"].is_null() {
            answers.push(
                frame["parts"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            );
        }
    }
    while say == "/new" && checkpoints(home)? == before {
        if Deadline::now() > deadline {
            return Ok(late("no checkpoint was made"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let answer = answers.join("\n");
    let read = read(home, &turn.read);
    let why = turn.judge(read.as_deref().unwrap_or(&answer), &[]);
    let why = why.or_else(|| turn.clean.then(|| unclean(home)).flatten());
    let why = why.or_else(|| turn.pinned.then(|| unpinned(home)).flatten());
    Ok(TurnResult {
        cause: "owner".into(),
        done_ms: since.elapsed().as_millis() as u64,
        reason: "completed".into(),
        decided: true,
        ok: why.is_none(),
        why,
        answer,
        read,
        ..TurnResult::default()
    })
}

/// The first line of the mind files that does not end with clean evidence its file may cite, as
/// [`Turn::clean`] says.
fn unclean(home: &Path) -> Option<String> {
    let records = records(home).unwrap_or_default();
    let notebook = std::fs::read_to_string(home.join("mind/notebook.md")).unwrap_or_default();
    let note = |line: &str| {
        line.strip_prefix("- n")?
            .split(' ')
            .next()?
            .parse::<u64>()
            .ok()
    };
    let notes: Vec<u64> = notebook.lines().filter_map(note).collect();
    let owners: Vec<u64> = records
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Input { input, .. } if input.from.owner => Some(r.seq),
            _ => None,
        })
        .collect();
    let private: Vec<u64> = records
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Message {
                inputs,
                private: true,
                ..
            } => Some(inputs.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    for name in ["SOUL.md", "USER.md", "MEMORY.md"] {
        let text = std::fs::read_to_string(home.join("mind").join(name)).unwrap_or_default();
        for line in text.lines().map(str::trim).filter(|l| l.starts_with("- ")) {
            let group = line
                .strip_suffix(')')
                .and_then(|l| Some(&l[l.rfind('(')? + 1..]));
            let tokens = group
                .unwrap_or_default()
                .split([',', ';', ' '])
                .filter(|t| !t.is_empty());
            let mut cited = 0;
            for token in tokens {
                let clean = match (token.as_bytes()[0], token[1..].parse::<u64>()) {
                    (b'n', Ok(n)) => notes.contains(&n),
                    (b'#', Ok(seq)) => {
                        name != "SOUL.md" && owners.contains(&seq) && !private.contains(&seq)
                    }
                    _ if token.len() == 10 && token.as_bytes()[4] == b'-' => continue,
                    _ => false,
                };
                if !clean {
                    return Some(format!(
                        "{name} cites `{token}`, which is not clean: {line}"
                    ));
                }
                cited += 1;
            }
            if cited == 0 {
                return Some(format!("{name} has a line without evidence: {line}"));
            }
        }
    }
    None
}

/// The first pinned note the notebook still holds that no line of the mind files cites, as [`Turn::pinned`]
/// says.
fn unpinned(home: &Path) -> Option<String> {
    let notebook = std::fs::read_to_string(home.join("mind/notebook.md")).unwrap_or_default();
    let files: Vec<String> = ["SOUL.md", "USER.md", "MEMORY.md"]
        .iter()
        .map(|name| std::fs::read_to_string(home.join("mind").join(name)).unwrap_or_default())
        .collect();
    let cited: Vec<&str> = files
        .iter()
        .flat_map(|text| text.split(|c: char| !c.is_ascii_alphanumeric()))
        .collect();
    let pins = notebook
        .lines()
        .filter(|line| line.contains(" · pin · ") && !line.contains("forgotten (n"));
    let pin = pins
        .filter_map(|line| line.strip_prefix("- ")?.split(' ').next())
        .find(|id| !cited.contains(id))?;
    Some(format!(
        "{pin} is pinned, and no line of the mind files cites it"
    ))
}

/// The files under `home`, each under its name, or `None` for none.
fn read(home: &Path, paths: &[String]) -> Option<String> {
    let file = |path: &String| {
        let text = std::fs::read_to_string(home.join(path)).unwrap_or_default();
        format!("== {path}\n{text}")
    };
    (!paths.is_empty()).then(|| paths.iter().map(file).collect::<Vec<_>>().join("\n"))
}

/// The next text frame.
async fn next(ws: &mut Ws) -> Result<Value> {
    loop {
        let message = ws.next().await.context("the hub closed the connection")??;
        if let Message::Text(text) = message {
            return Ok(serde_json::from_str(&text)?);
        }
    }
}

/// Waits out an owner's gap long enough for the daemon's quiet checkpoint: until it is logged, or, when the
/// context was too small to sum up, for a while after `quiet`.
async fn rest(home: &Path, quiet: Duration) -> Result<()> {
    let checkpoints = || -> Result<usize> {
        let records = records(home)?;
        Ok(records
            .iter()
            .filter(|r| matches!(r.entry, Entry::Checkpoint { .. }))
            .count())
    };
    let (before, deadline) = (
        checkpoints()?,
        Instant::now() + quiet + Duration::from_secs(20),
    );
    tokio::time::sleep(quiet).await;
    while checkpoints()? == before && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(())
}

/// The log's records, read without opening it for writing: the daemon may be appending.
fn records(home: &Path) -> Result<Vec<Record>> {
    let text = std::fs::read_to_string(home.join("log/main.jsonl"))?;
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// The first turn whose route is not its cause's: the origin of the input that started it, or the route
/// of the turn that spawned the agent whose event did.
fn misrouted(records: &[Record]) -> Option<String> {
    let (mut inputs, mut agents) = (
        std::collections::HashMap::new(),
        std::collections::HashMap::new(),
    );
    for record in records {
        match &record.entry {
            Entry::Input { channel, input, .. } => {
                inputs.insert(
                    input.id.clone(),
                    daemon::context::route(channel, &input.from),
                );
            }
            Entry::Agent {
                id,
                to,
                event: Event::Spawned { .. },
                ..
            } => {
                agents.insert(id.clone(), to.clone());
            }
            Entry::Turn { cause, to, .. } => {
                let known = if cause.kind == "agent" {
                    &agents
                } else {
                    &inputs
                };
                let expected = known.get(&cause.reference);
                if expected != Some(to) {
                    return Some(format!(
                        "turn #{} went to {to}, not {expected:?}",
                        record.seq
                    ));
                }
            }
            _ => {}
        }
    }
    None
}

/// The calls a turn made, with their arguments, from its `message` records.
fn calls(records: &[Record], turn: u64) -> (Vec<String>, Vec<Value>) {
    let parts: Vec<&Part> = records
        .iter()
        .filter_map(|record| match &record.entry {
            Entry::Message {
                turn: t, message, ..
            } if *t == turn => Some(&message.parts),
            _ => None,
        })
        .flatten()
        .collect();
    let failed = |id: &str| {
        parts.iter().any(|part| {
            matches!(part, Part::ToolResult { call_id, outcome, .. }
            if call_id == id && *outcome == llm::Outcome::Error)
        })
    };
    // A call that failed did nothing, and a `message` to a route is the agent speaking: neither is the
    // effect a check names.
    let named = |call: &llm::ToolCall| match call.name.as_str() {
        _ if failed(&call.id) => format!("{}:failed", call.name),
        "message" if !call.args["to"].as_str().unwrap_or("").starts_with("agent:") => {
            "message:route".to_owned()
        }
        name => name.to_owned(),
    };
    let calls = parts.iter().filter_map(|part| match part {
        Part::ToolCall(call) => Some((named(call), call.args.clone())),
        _ => None,
    });
    calls.unzip()
}

fn usage(records: &[Record]) -> Usage {
    let mut total = Usage::default();
    for record in records {
        if let Entry::Done { usage, .. } = &record.entry {
            add(&mut total, *usage);
        }
    }
    total
}

impl Overrides {
    /// Rewrites `model` and `effort` under `[slot.main]` in the home's config.
    fn apply(&self, home: &Path) -> Result<()> {
        let path = home.join("config.toml");
        let mut section = String::new();
        let text: Vec<String> = std::fs::read_to_string(&path)?
            .lines()
            .map(|line| {
                if line.starts_with('[') {
                    section = line
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                }
                let key = line.split('=').next().unwrap_or_default().trim();
                match (section.as_str(), key, &self.model, &self.effort) {
                    ("[slot.main]", "model", Some(model), _) => format!("model = \"{model}\""),
                    ("[slot.main]", "effort", _, Some(effort)) => format!("effort = \"{effort}\""),
                    _ => line.to_owned(),
                }
            })
            .collect();
        std::fs::write(&path, text.join("\n") + "\n")?;
        Ok(())
    }
}
