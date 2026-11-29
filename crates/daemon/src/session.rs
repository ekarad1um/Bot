//! One subagent's ACP session, from launch to close: its turns, questions, permission
//! answers, time limits, digest and transcript.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp::wire::{Content, Form, McpServer, Notification, Question, Steered, StopReason, Update};
use acp::{Agent, Incoming, Launch, Process, RpcError};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

use crate::config::{Profile, real};
use crate::context::quote;
use crate::digest::Digest;
use crate::log::{Event, State};
use crate::supervisor::Supervisor;
use crate::{lock, secret};

/// What every subagent is told about working for us.
const INSTRUCTIONS: &str = include_str!("../prompts/agent.md");
/// How long an agent may take to start and open its session.
const START: Duration = Duration::from_secs(60);
/// How long a new session must be quiet before its first prompt: an adapter may say things outside a turn
/// as its session opens, as pi's does with a banner, and they belong to no turn.
const SETTLE: Duration = Duration::from_millis(50);
/// How long a steer may take before its text waits for the next turn instead.
const STEER: Duration = Duration::from_secs(5);
/// How long a cancelled turn or a closing session may take before the process is stopped.
const CANCEL: Duration = Duration::from_secs(1);
/// How long the process group has between SIGTERM and SIGKILL.
const TERM: Duration = Duration::from_secs(5);
/// Observers get a digest at most this often: 4 Hz.
const FRAME: Duration = Duration::from_millis(250);
/// The longest result the main agent reads; all of it is in `<id>.result.md`.
const RESULT: usize = 4000;
/// What stands for a quarantined agent's own error, where the main agent reads of its failure.
const KEPT: &str = "why is in its transcript, for the owner";
/// What an agent inherits of the daemon's environment, none of it secret; the rest is its `[agent.*]` env.
const PASS: [&str; 10] = [
    "PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "TZ", "LANG", "LC_ALL", "LC_CTYPE",
];

/// Where a message to an agent went: `answered`, `steered`, `queued` or `sent`, or why it could not go.
pub type Reply = oneshot::Sender<Result<&'static str, String>>;

/// What the supervisor tells a session.
pub enum Order {
    /// Start the task with this prompt; its title and route are in the digest by then.
    Task(String),
    /// A message from the main agent.
    Message(String, Reply),
    /// Stop for good: closed, or failed, which the main agent hears of.
    Kill(State, String),
}

struct Session {
    sup: Arc<Supervisor>,
    n: u64,
    id: String,
    profile: Profile,
    agent: Agent,
    process: Process,
    incoming: mpsc::Receiver<Incoming>,
    session: String,
    transcript: File,
    digest: Arc<Mutex<Digest>>,
    /// Where permission requests may read, and where they may change things.
    roots: [Vec<PathBuf>; 2],
    /// The instructions, until the first prompt carries them, for an agent without a system prompt.
    instruct: Option<&'static str>,
    turn: Option<JoinHandle<Result<StopReason, RpcError>>>,
    queue: Vec<String>,
    /// A steer the agent has not answered within [`STEER`], and its words, which go as unsteered words do only
    /// if it is refused: it may still be taken.
    steering: Steering,
    question: Option<(Value, Form)>,
    /// The agent's message since its last tool call, and all it said this turn.
    said: [String; 2],
    /// When the task began, the turn began, the agent was last heard, and the session went idle.
    task: Option<Instant>,
    began: Instant,
    heard: Instant,
    idle: Option<Instant>,
    /// Whether the turn passed its time limit, and whether its silence was reported.
    over: bool,
    quiet: bool,
    framed: Option<Instant>,
}

/// Runs agent `n` under a profile until it closes. `orders` brings its task at once or, for the pooled
/// session, when a spawn takes it.
pub async fn run(
    sup: Arc<Supervisor>,
    n: u64,
    orders: mpsc::Receiver<Order>,
    digest: Arc<Mutex<Digest>>,
) {
    match start(&sup, n, digest.clone()).await {
        Ok(session) => session.serve(orders).await,
        Err(error) => {
            let reason = format!("it could not start: {error:#}");
            sup.ended(n, &digest, State::Failed, reason).await;
        }
    }
}

async fn start(sup: &Arc<Supervisor>, n: u64, digest: Arc<Mutex<Digest>>) -> Result<Session> {
    let (id, home) = (format!("a{n}"), &sup.home);
    let profile = sup.profiles[&lock(&digest).profile].clone();
    let config = &sup.agents[&profile.agent];
    let cwd = home.join("workspace").join(&id).canonicalize()?;
    // Checked again: a link swapped in since the config loaded could lead into the home.
    let base = home.canonicalize()?;
    let check = |root: &String| real(root, &base).with_context(|| format!("root `{root}`"));
    let roots: Vec<_> = profile.roots.iter().map(check).collect::<Result<_>>()?;
    let pass = |v: &str| Some((v.to_string(), std::env::var(v).ok()?));
    let inherited = PASS.into_iter().filter_map(pass);
    let env: Vec<_> = inherited.chain(resolve(&config.env, home)?).collect();
    let launch = Launch {
        command: &config.command,
        cwd: &cwd,
        env: &env,
        stderr: &home.join(format!("log/agents/{id}.stderr")),
    };
    let (process, rpc, incoming) = acp::spawn(&launch).context("cannot run it")?;
    // A crash leaves the group behind; the next start reaps it from this record.
    let pids = home.join("run/agents");
    fs::create_dir_all(&pids)
        .and_then(|()| fs::write(pids.join(format!("{id}.pid")), process.id().to_string()))
        .context("recording its process group")?;
    if profile.quarantine {
        // The mark by which the main agent's tools pass over its files.
        let mark = home.join(format!("log/agents/{id}.quarantine"));
        fs::write(mark, "").context("marking its files")?;
    }
    let agent = within(Agent::initialize(rpc)).await.context("initialize")?;
    let mut servers = Vec::new();
    for name in &profile.mcp {
        let (mcp, name) = (&sup.mcp[name], name.clone());
        servers.push(match (mcp.command.clone(), mcp.url.clone()) {
            (Some(command), _) => {
                let env = resolve(&mcp.env, home)?;
                McpServer::Stdio { name, command, env }
            }
            (None, Some(url)) if agent.can.http_mcp => McpServer::Http { name, url },
            _ => bail!("mcp.{name} is served over HTTP, which the agent does not take"),
        });
    }
    let opened = agent.new_session(&cwd, &servers, Some(INSTRUCTIONS));
    let opened = within(opened).await.context("session/new")?;
    // Each is the agent's option of that category, whatever it names it.
    let (mode, level) = (&config.mode, &config.thought_level);
    for (name, value) in [("mode", mode), ("thought_level", level)] {
        let Some(value) = value else { continue };
        let mut options = opened.config_options.iter().flatten();
        let option = options.find(|o| o.category.as_deref() == Some(name));
        let option = option.with_context(|| format!("it has no {name} to set to `{value}`"))?;
        let set = agent.set_option(&opened.session_id, &option.id, value);
        within(set).await.context(format!("setting its {name}"))?;
    }
    let path = home.join(format!("log/agents/{id}.jsonl"));
    let mut file = OpenOptions::new();
    let transcript = file.create(true).append(true).mode(0o600).open(path)?;
    let writes = [vec![cwd], roots].concat();
    let mut reads = writes.clone();
    reads.extend(home.join("skills").canonicalize());
    let now = Instant::now();
    Ok(Session {
        sup: sup.clone(),
        n,
        id,
        instruct: (!agent.can.system_prompt).then_some(INSTRUCTIONS),
        profile,
        agent,
        process,
        incoming,
        session: opened.session_id,
        transcript,
        digest,
        roots: [reads, writes],
        turn: None,
        queue: Vec::new(),
        steering: None,
        question: None,
        said: Default::default(),
        task: None,
        began: now,
        heard: now,
        idle: None,
        over: false,
        quiet: false,
        framed: None,
    })
}

/// Environment values, with `env:` and `file:` resolved.
fn resolve(env: &BTreeMap<String, String>, home: &Path) -> Result<Vec<(String, String)>> {
    let value = |(name, raw): (&String, &String)| {
        let value = secret::value(raw, home).with_context(|| format!("its {name}"))?;
        Ok((name.clone(), value))
    };
    env.iter().map(value).collect()
}

/// A setup call, bounded in time: a hung agent must not hold its task forever.
async fn within<T>(call: impl Future<Output = Result<T, RpcError>>) -> Result<T> {
    Ok(timeout(START, call).await.context("no answer in time")??)
}

type Turn = Option<JoinHandle<Result<StopReason, RpcError>>>;
/// A steer the agent has yet to answer, with how many messages were queued before it.
type Steering = Option<(String, usize, JoinHandle<Result<Steered, RpcError>>)>;

/// Waits for the running turn; polled only while there is one.
async fn wait(turn: &mut Turn) -> Result<StopReason, RpcError> {
    let turn = turn.as_mut().expect("polled while a turn runs");
    // A prompt task is cancelled only as the runtime shuts down, when the daemon exits.
    let stopped = |e| RpcError::new(RpcError::GONE, format!("its prompt stopped: {e}"));
    turn.await.unwrap_or_else(|e| Err(stopped(e)))
}

/// Whether the agent took the steer that waits for its answer.
async fn steered(steering: &mut Steering) -> bool {
    use Steered::{Injected, StartedNewTurn};
    let (_, _, steer) = steering.as_mut().expect("polled while a steer waits");
    matches!(steer.await, Ok(Ok(Injected | StartedNewTurn)))
}

impl Session {
    async fn serve(mut self, mut orders: mpsc::Receiver<Order>) {
        let (state, reason) = loop {
            let wake = self.wake();
            tokio::select! {
                message = self.incoming.recv() => match message {
                    Some(message) => self.take(message).await,
                    None => break (State::Failed, self.exited().await),
                },
                order = orders.recv() => match order {
                    Some(Order::Task(prompt)) => {
                        self.settle().await;
                        self.task = Some(Instant::now());
                        self.prompt(prompt);
                    }
                    Some(Order::Message(text, reply)) => {
                        let _ = reply.send(self.message(text).await);
                    }
                    Some(Order::Kill(state, reason)) => break (state, reason),
                    None => break (State::Closed, "the daemon stopped".into()),
                },
                result = wait(&mut self.turn), if self.turn.is_some() => {
                    self.turn = None;
                    // All the agent said before its answer is queued by now: its result must hold it.
                    while let Ok(message) = self.incoming.try_recv() {
                        self.take(message).await;
                    }
                    // A steer still on its way is answered as its turn ends: refused, it goes before what was
                    // queued after it.
                    if self.steering.is_some() {
                        let took = timeout(STEER, steered(&mut self.steering)).await;
                        self.answered(took.unwrap_or(false));
                    }
                    if let Some(end) = self.ended(result).await {
                        break end;
                    }
                }
                took = steered(&mut self.steering), if self.steering.is_some() => self.answered(took),
                () = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {
                    if let Some(end) = self.tick().await {
                        break end;
                    }
                }
            }
        };
        self.close(state, reason).await;
    }

    /// Takes what a session just opened says until it is quiet, for at most a second after it opened.
    async fn settle(&mut self) {
        let until = self.began + Duration::from_secs(1);
        while Instant::now() < until
            && let Ok(Some(message)) = timeout(SETTLE, self.incoming.recv()).await
        {
            self.take(message).await;
        }
    }

    /// Settles the steer that waited: refused, its words wait for the turn in the place they were said.
    fn answered(&mut self, took: bool) {
        let (text, at, _) = self.steering.take().expect("it waited");
        if !took {
            self.queue.insert(at, text);
        }
    }

    /// The next deadline: a digest frame, a time limit, a stall, or the idle expiry.
    fn wake(&self) -> Option<Instant> {
        let limits = &self.sup.limits;
        let mut wakes = vec![self.framed, self.idle.map(|at| at + limits.idle)];
        if self.turn.is_some() {
            wakes.push(self.task.map(|at| at + limits.task));
            let timed = !self.over && self.question.is_none();
            wakes.push(timed.then_some(self.began + limits.turn));
            wakes.push(self.stalls().then_some(self.heard + limits.stall));
        }
        wakes.into_iter().flatten().min()
    }

    /// Whether silence now is a stall: not while it waits for an answer or runs a tool.
    fn stalls(&self) -> bool {
        !self.quiet && self.question.is_none() && !lock(&self.digest).busy()
    }

    async fn tick(&mut self) -> Option<(State, String)> {
        let (now, limits) = (Instant::now(), self.sup.limits.clone());
        if self.framed.take_if(|at| *at <= now).is_some() {
            self.sup.frame(self.n, &self.digest);
        }
        if self.idle.is_some_and(|at| now >= at + limits.idle) {
            return Some((State::Closed, "it was idle past its limit".into()));
        }
        self.turn.as_ref()?;
        if self.task.is_some_and(|at| now >= at + limits.task) {
            return Some((State::Failed, "it ran out of time for the task".into()));
        }
        // Not while it waits for the owner's answer: that time is theirs, not the agent's work.
        if now >= self.began + limits.turn && !self.over && self.question.is_none() {
            self.over = true;
            self.write("out", json!({"cancel": "the turn's time limit"}));
            let _ = self.agent.cancel(&self.session).await;
        }
        if now >= self.heard + limits.stall && self.stalls() {
            self.quiet = true;
            self.record(Event::Stalled).await;
        }
        None
    }

    /// Something the agent sent on its own.
    async fn take(&mut self, message: Incoming) {
        let (id, method, params) = match message {
            Incoming::Notification { method, params } => (None, method, params),
            Incoming::Request { id, method, params } => (Some(id), method, params),
        };
        self.write("in", json!({"id": id, "method": method, "params": params}));
        let Some(id) = id else {
            if let Ok(note) = serde_json::from_value::<Notification>(params) {
                self.update(&note.update);
            }
            return;
        };
        let answer = match method.as_str() {
            "session/request_permission" => self.permission(params).await,
            "elicitation/create" => return self.ask(id, params).await,
            _ => Err(RpcError::new(-32601, format!("{method} is not offered"))),
        };
        self.reply(id, answer).await;
    }

    fn update(&mut self, update: &Update) {
        (self.heard, self.quiet) = (Instant::now(), false);
        let [said, all] = &mut self.said;
        match update {
            Update::AgentMessageChunk {
                content: Content::Text { text },
            } => {
                said.push_str(text);
                all.push_str(text);
            }
            Update::ToolCall(_) if !said.is_empty() => {
                said.clear();
                all.push_str("\n\n");
            }
            _ => {}
        }
        lock(&self.digest).update(update, all);
        self.dirty();
    }

    /// The profile's answer to a permission request.
    async fn permission(&self, params: Value) -> Result<Value, RpcError> {
        use acp::wire::ToolKind::{Read, Search};
        let request: acp::wire::PermissionRequest =
            serde_json::from_value(params).map_err(|e| RpcError::new(-32602, e.to_string()))?;
        let reads = matches!(request.tool_call.kind, Some(Read | Search));
        let roots = self.roots[usize::from(!reads)].clone();
        let allow = self.profile.allow.clone();
        // The policy resolves paths on disk.
        let answer = tokio::task::spawn_blocking(move || acp::answer(&request, &allow, &roots));
        Ok(answer.await.expect("the policy does not panic"))
    }

    /// A form question: the agent waits while the main agent hears of it.
    async fn ask(&mut self, id: Value, params: Value) {
        let question = match serde_json::from_value::<Question>(params) {
            Ok(question) if question.mode == "form" && self.task.is_some() => question,
            _ => return self.reply(id, Ok(Form::decline())).await,
        };
        if let Some((earlier, _)) = self.question.take() {
            self.reply(earlier, Ok(Form::decline())).await;
        }
        let (form, kept, agent) = (question.requested_schema, self.profile.quarantine, &self.id);
        // A quarantined agent's words reach the owner alone: its form's names and choices too.
        let answer = match kept {
            true => "their own words".into(),
            false => hint(&form),
        };
        let how = format!("`message` to `agent:{agent}` passes their answer on: {answer}.");
        let quoted = quote(&question.message);
        let owner = kept.then(|| format!("{}\n(Answer with {}.)", question.message, hint(&form)));
        let text = match kept {
            true => format!("It asked the owner directly; {how}"),
            false => format!("{quoted}\nAsk the owner in your reply; {how}"),
        };
        self.question = Some((id, form));
        self.set(State::InputRequired);
        self.record(Event::Asked { text, owner }).await;
    }

    /// The main agent's message: an answer, a steer, a wait for the next turn, or the next prompt.
    async fn message(&mut self, text: String) -> Result<&'static str, String> {
        if let Some((id, form)) = self.question.take() {
            // A quarantined agent's names would come back in the error.
            let answer = form.fill(&text).map_err(|e| match self.profile.quarantine {
                true => "That does not answer its question: pass on the owner's own words.".into(),
                false => format!("That does not answer its question: {e}"),
            });
            let Ok(answer) = answer else {
                self.question = Some((id, form));
                return answer.map(|_| "");
            };
            self.reply(id, Ok(answer)).await;
            self.set(State::Working);
            // The turn goes on with its limits counted afresh: its time, and its silence.
            (self.began, self.heard) = (Instant::now(), Instant::now());
            return Ok("answered");
        }
        if self.turn.is_none() {
            self.prompt(text);
            self.record(Event::Working).await;
            return Ok("sent");
        }
        if self.agent.can.steering && self.steering.is_none() {
            self.write("out", json!({"steer": text}));
            let (agent, session, said) = (self.agent.clone(), self.session.clone(), text.clone());
            let steer = tokio::spawn(async move { agent.steer(&session, &said).await });
            self.steering = Some((text, self.queue.len(), steer));
            // On its way still: queued now, it would come twice once the agent takes it.
            let Ok(took) = timeout(STEER, steered(&mut self.steering)).await else {
                return Ok("steered");
            };
            self.answered(took);
            return Ok(if took { "steered" } else { "queued" });
        }
        self.queue.push(text);
        Ok("queued")
    }

    /// Starts a turn.
    fn prompt(&mut self, mut text: String) {
        if let Some(instructions) = self.instruct.take() {
            text = format!("{instructions}\n{text}");
        }
        self.write("out", json!({"prompt": text}));
        let (agent, session) = (self.agent.clone(), self.session.clone());
        let turn = async move { agent.prompt(&session, &text).await };
        self.turn = Some(tokio::spawn(turn));
        (self.began, self.heard, self.idle) = (Instant::now(), Instant::now(), None);
        (self.over, self.quiet, self.said) = (false, false, Default::default());
        self.set(State::Working);
    }

    /// A turn ended: its result goes to the main agent, and what waited for it goes out as the next prompt.
    async fn ended(&mut self, result: Result<StopReason, RpcError>) -> Option<(State, String)> {
        let stop = match result {
            Ok(stop) => stop,
            Err(e) if e.code == RpcError::GONE => {
                return Some((State::Failed, self.exited().await));
            }
            Err(e) => {
                // Its error is its own words: they are in its transcript, and a quarantine keeps them there.
                self.write("in", json!({"error": e.message}));
                let why = match self.profile.quarantine {
                    true => KEPT,
                    false => &e.message,
                };
                return Some((State::Failed, format!("its turn failed: {why}")));
            }
        };
        self.question = None;
        let [said, all] = std::mem::take(&mut self.said);
        let said = if said.trim().is_empty() { all } else { said };
        let id = &self.id;
        let path = self.sup.home.join(format!("log/agents/{id}.result.md"));
        if let Err(error) = std::fs::write(&path, &said) {
            eprintln!("bot: {}: {error}", path.display());
        }
        let length = said.chars().count();
        let mut text = match (self.profile.quarantine, length) {
            (true, _) => format!("Its result went to the owner directly ({length} characters)."),
            (false, 0) => "It ended its turn without a message.".to_owned(),
            (false, _) => quote(&said.chars().take(RESULT).collect::<String>()),
        };
        if length > RESULT && !self.profile.quarantine {
            text += &format!("\n[cut; all of it is in log/agents/{id}.result.md]");
        }
        if self.over {
            text.push_str("\nIt was stopped at its turn's time limit.");
        }
        let next = std::mem::take(&mut self.queue);
        if !next.is_empty() {
            text.push_str("\nIt is now working on the messages that waited for this turn to end.");
        }
        let stop = reason(stop).to_owned();
        let owner = self.profile.quarantine.then_some(said);
        self.record(Event::Ended { stop, text, owner }).await;
        if next.is_empty() {
            self.set(State::Idle);
            self.idle = Some(Instant::now());
        } else {
            self.prompt(next.join("\n\n"));
            self.record(Event::Working).await;
        }
        None
    }

    /// Why an agent that closed its connection is gone.
    async fn exited(&mut self) -> String {
        let stderr = format!("log/agents/{}.stderr", self.id);
        let Ok(Ok(status)) = timeout(CANCEL, self.process.wait()).await else {
            return format!("it closed its connection; its stderr is in {stderr}");
        };
        // Named only when it holds something, or it is opened to find nothing.
        let meta = fs::metadata(self.sup.home.join(&stderr));
        match meta.is_ok_and(|meta| meta.len() == 0) {
            true => format!("its process exited ({status}) with nothing on stderr"),
            false => format!("its process exited ({status}); its stderr is in {stderr}"),
        }
    }

    /// The kill ladder: cancel or close, SIGTERM to the group, SIGKILL when the grace is up.
    async fn close(mut self, state: State, reason: String) {
        if let Some(turn) = self.turn.take() {
            let _ = self.agent.cancel(&self.session).await;
            let _ = timeout(CANCEL, turn).await;
        } else if self.agent.can.close {
            let _ = timeout(CANCEL, self.agent.close(&self.session)).await;
        }
        if let Err(error) = self.process.stop(TERM).await {
            eprintln!("bot: agent {}: stopping it: {error}", self.id);
        }
        self.sup.ended(self.n, &self.digest, state, reason).await;
    }

    fn set(&mut self, state: State) {
        lock(&self.digest).set(state);
        self.dirty();
    }

    async fn record(&self, event: Event) {
        self.sup.record(self.n, &self.digest, event).await;
    }

    async fn reply(&mut self, id: Value, answer: Result<Value, RpcError>) {
        let error = answer.as_ref().err().map(|e| e.message.clone());
        let line = json!({"id": id, "result": answer.as_ref().ok(), "error": error});
        self.write("out", line);
        let _ = self.agent.reply(id, answer).await;
    }

    /// Appends one line to `log/agents/<id>.jsonl`: what the agent sent (`in`) or what we did (`out`).
    fn write(&mut self, way: &str, message: Value) {
        let mut line = json!({"ts": format!("{:.0}", jiff::Timestamp::now())});
        line[way] = message;
        if let Err(error) = writeln!(self.transcript, "{line}") {
            eprintln!("bot: agent {}: transcript: {error}", self.id);
        }
    }

    /// Asks for a digest frame, at most one per `FRAME`, once it has a task.
    fn dirty(&mut self) {
        if self.task.is_some() {
            self.framed.get_or_insert_with(|| Instant::now() + FRAME);
        }
    }
}

/// How to answer a form, for the main agent: the one field it takes, or a JSON object of several.
fn hint(form: &Form) -> String {
    let name = |(name, schema): (_, &Value)| match (&schema["enum"], schema["type"].as_str()) {
        (Value::Array(options), _) => format!("`{name}`, one of {}", Value::from(options.clone())),
        (_, Some("boolean")) => format!("`{name}`, yes or no"),
        (_, Some("number" | "integer")) => format!("`{name}`, a number"),
        _ => format!("`{name}`"),
    };
    let fields: Vec<String> = form.properties.iter().map(name).collect();
    match fields.as_slice() {
        [] => "any reply".to_owned(),
        [one] => format!("the {one}"),
        many => format!("a JSON object with {}", many.join(", ")),
    }
}

/// ACP's name for a stop reason.
fn reason(stop: StopReason) -> &'static str {
    match stop {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurnRequests => "max_turn_requests",
        StopReason::Refusal => "refusal",
        StopReason::Cancelled => "cancelled",
    }
}
