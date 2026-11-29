//! The supervisor: starts subagents under their profiles, keeps their state, passes the main
//! agent's messages on, and stops them. Each agent's session runs on its own task (`session.rs`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fs, io};

use tokio::sync::{mpsc, oneshot};

use crate::config::{Agent, Config, Mcp, Profile};
use crate::digest::Digest;
use crate::hub::{self, Hub, To};
use crate::legs::{self, Leg};
use crate::lock;
use crate::log::{Agents, Entry, Event, Record, State};
use crate::session::{self, Order};

/// Agents that ended and that `ps` still lists.
const ENDED: usize = 32;

/// How much the supervisor lets agents do.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Task agents at once: 4 on a desktop, 1 on a small board.
    pub agents: usize,
    /// Whether one session is opened ahead of time, for the profile spawned most.
    pub pool: bool,
    /// Wall-clock time per agent turn; then the turn is cancelled.
    pub turn: Duration,
    /// Time from a task's start; then its agent is killed.
    pub task: Duration,
    /// Silence after which a working agent is reported quiet.
    pub stall: Duration,
    /// Idle time after which a session closes.
    pub idle: Duration,
    /// Idle time after which the main context is checkpointed, if anything happened.
    pub quiet: Duration,
    /// Idle time after which the dream runs, if a turn ran since the last.
    pub dream: Duration,
    /// How long a provider keeps a prefix cached: the owner's presence after that long since the last call
    /// warms it again.
    pub cached: Duration,
    /// Whether the main agent has `note`: off only to measure the dream alone.
    pub note: bool,
}

impl Default for Limits {
    fn default() -> Self {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        Limits {
            agents: 4,
            pool: true,
            turn: minutes(20),
            task: minutes(120),
            stall: minutes(5),
            idle: minutes(30),
            quiet: minutes(15),
            dream: minutes(30),
            cached: minutes(5),
            note: true,
        }
    }
}

impl Limits {
    /// The defaults, with what the config sets for a smaller machine.
    pub fn of(config: &Config) -> Limits {
        let limits = Limits::default();
        Limits {
            agents: config.supervisor.agents.unwrap_or(limits.agents),
            pool: config.supervisor.pool.unwrap_or(limits.pool),
            ..limits
        }
    }
}

/// What the main agent's `spawn` asks for.
#[derive(Default)]
pub struct Spawn {
    /// The task.
    pub task: String,
    /// How the agent can tell it is finished.
    pub done_when: Option<String>,
    /// A `[profile.*]` name; the default one if unset.
    pub profile: Option<String>,
    /// A short title; the task's first words if unset.
    pub title: Option<String>,
    /// The route its events go to: the spawning turn's.
    pub to: String,
    /// The recent conversation on that route, or nothing.
    pub context: String,
    /// Files the main agent may read, copied into the agent's working directory.
    pub files: Vec<PathBuf>,
    /// Whether the spawning turn held words said while incognito.
    pub private: bool,
}

/// The supervisor's state, shared by the main tools, the main loop and every session.
pub struct Supervisor {
    pub(crate) home: PathBuf,
    pub(crate) agents: BTreeMap<String, Agent>,
    pub(crate) profiles: BTreeMap<String, Profile>,
    pub(crate) mcp: BTreeMap<String, Mcp>,
    pub(crate) limits: Limits,
    hub: Arc<Hub>,
    seats: Mutex<Seats>,
}

#[derive(Default)]
struct Seats {
    next: u64,
    all: BTreeMap<u64, Seat>,
    /// The session opened ahead of time, not yet anyone's.
    pool: Option<(u64, Seat)>,
    /// Spawns per profile, which pick the pooled one.
    used: BTreeMap<String, usize>,
    /// Agents a private turn spawned, whose reports are private too.
    private: BTreeSet<u64>,
}

struct Seat {
    digest: Arc<Mutex<Digest>>,
    /// Its session's orders, while it runs.
    orders: Option<mpsc::Sender<Order>>,
}

impl Supervisor {
    /// The supervisor after a start. Agents die with the daemon, so one the log shows working is reported
    /// failed, and one that was idle is closed.
    pub async fn start(
        home: &Path,
        config: &Config,
        hub: Arc<Hub>,
        limits: Limits,
        records: impl IntoIterator<Item = Record>,
    ) -> Arc<Supervisor> {
        reap(home);
        let agents = Agents::of(records);
        let sup = Arc::new(Supervisor {
            home: home.to_path_buf(),
            agents: config.agent.clone(),
            profiles: config.profile.clone(),
            mcp: config.mcp.clone(),
            limits,
            hub,
            seats: Mutex::new(Seats {
                next: agents.next,
                used: agents.used,
                private: agents.private,
                ..Seats::default()
            }),
        });
        // Logged only: the main loop's replay of the log, which comes next, delivers each failure once.
        for (n, title, to, state) in agents.last {
            let reason = "the daemon restarted".to_owned();
            let event = match state {
                State::Idle => Event::Closed { reason },
                _ => Event::Failed { reason },
            };
            sup.publish(n, &title, &to, event);
        }
        sup.refill();
        sup
    }

    /// Starts an agent on a task and returns its id at once.
    pub fn spawn(self: &Arc<Self>, mut spawn: Spawn) -> Result<String, String> {
        let name = self.profile(spawn.profile.as_deref())?;
        let profile = &self.profiles[&name];
        let mut legs = self.legs(profile);
        legs.push(Leg::Private);
        if !spawn.files.is_empty() && !profile.accept_risk && legs::all_three(&legs) {
            return Err(format!(
                "Files are private data, and `{name}` reads untrusted input and acts outside: with them it \
                 would hold all three (the rule of two). Give them to another profile."
            ));
        }
        let title = spawn.title.take().unwrap_or_else(|| title(&spawn.task));
        let mut seats = lock(&self.seats);
        self.room(&mut seats)?;
        *seats.used.entry(name.clone()).or_default() += 1;
        let (n, seat) = match seats.pool.take_if(|(_, s)| lock(&s.digest).profile == name) {
            Some(pooled) => pooled,
            None => self.seat(&mut seats, &name)?,
        };
        if spawn.private {
            seats.private.insert(n);
        }
        let (profile, private) = (name.clone(), spawn.private);
        self.publish(n, &title, &spawn.to, Event::Spawned { profile, private });
        lock(&seat.digest).task(&title, &spawn.to);
        let orders = seat.orders.clone().expect("a seat being filled runs");
        seats.all.insert(n, seat);
        forget(&mut seats);
        drop(seats);
        // Copies may take a while, so they are made outside the lock; the session waits for its task.
        let (copied, failed) = copy(&spawn.files, &self.home.join(format!("workspace/a{n}")));
        // A pooled session that ends meanwhile still holds its receiver, and fails the task once it ends.
        let _ = orders.try_send(Order::Task(prompt(&spawn, &copied)));
        self.refill();
        match failed.is_empty() {
            true => Ok(format!("a{n}")),
            false => Ok(format!("a{n}; not copied: {}", failed.join("; "))),
        }
    }

    /// Passes the main agent's text to an agent: an answer, a steer, or its next prompt.
    pub async fn message(&self, id: &str, text: String) -> Result<&'static str, String> {
        let orders = self.orders(id, false)?;
        let (reply, answer) = oneshot::channel();
        let gone = || format!("{id} stopped before it took the message.");
        let sent = orders.send(Order::Message(text, reply)).await;
        sent.map_err(|_| gone())?;
        answer.await.unwrap_or_else(|_| Err(gone()))
    }

    /// Stops an agent: cancel, then SIGTERM to its process group, then SIGKILL.
    pub async fn kill(&self, id: &str, reason: &str) -> Result<String, String> {
        let orders = self.orders(id, true)?;
        let _ = orders.send(Order::Kill(State::Closed, reason.into())).await;
        Ok(format!("Stopping {id}."))
    }

    /// Stops every task agent, for the owner's `/stop`, and returns their ids.
    pub async fn stop_all(&self) -> Vec<String> {
        let ids = live(&lock(&self.seats), true);
        for id in &ids {
            let _ = self.kill(id, "the owner stopped it").await;
        }
        ids
    }

    /// The profile an agent of this run works under.
    fn profile_of(&self, id: &str) -> Option<&Profile> {
        let seats = lock(&self.seats);
        let name = lock(&seats.all.get(&number(id)?)?.digest).profile.clone();
        self.profiles.get(&name)
    }

    /// Whether what an agent asks, finds or fails with can carry untrusted words: its profile reads untrusted
    /// input and does not keep it from the main agent with `quarantine`. One this run does not
    /// know counts as untrusted.
    pub fn untrusted(&self, id: &str) -> bool {
        let profile = self.profile_of(id);
        profile.is_none_or(|p| !p.quarantine && self.legs(p).contains(&Leg::Untrusted))
    }

    /// Whether `ps` may show such an agent's plan, calls and words, which taint the turn that looks: one a
    /// private turn started only if `private`, as `ps` shows them.
    pub fn tells(&self, private: bool) -> bool {
        let seats = lock(&self.seats);
        let shown = |n: &&u64| private || !seats.private.contains(n);
        let ids: Vec<u64> = seats.all.keys().filter(shown).copied().collect();
        drop(seats);
        ids.iter().any(|n| self.untrusted(&format!("a{n}")))
    }

    /// Whether what a profile's agents report may be cited in memory: it reads no untrusted input and keeps
    /// nothing from the main agent. A profile no longer configured may not.
    pub fn citable(&self, profile: &str) -> bool {
        let profile = self.profiles.get(profile);
        profile.is_some_and(|p| !p.quarantine && !self.legs(p).contains(&Leg::Untrusted))
    }

    /// Whether a private turn spawned an agent, so that what it reports is private too.
    pub fn private(&self, id: &str) -> bool {
        number(id).is_some_and(|n| lock(&self.seats).private.contains(&n))
    }

    fn legs(&self, profile: &Profile) -> Vec<Leg> {
        legs::legs(profile, &self.agents[&profile.agent], &self.mcp)
    }

    /// The agents at work or waiting for an answer, a line each, for the start of a turn. One a
    /// private turn started is listed to a private one only, as what it is for is private too.
    pub fn running(&self, private: bool) -> Vec<String> {
        let seats = lock(&self.seats);
        let digests = seats.all.iter().map(|(n, seat)| (n, lock(&seat.digest)));
        let busy =
            |d: &Digest| d.tasked() && matches!(d.state, State::Working | State::InputRequired);
        let listed = digests.filter(|(n, d)| busy(d) && (private || !seats.private.contains(n)));
        listed.map(|(n, d)| d.line(*n)).collect()
    }

    /// `ps`: the agents of this run, a line each and their progress under it while they work, or one agent's
    /// digest. One a private turn started is shown to a private one only, as in `running`.
    pub fn ps(&self, id: Option<&str>, private: bool) -> Result<String, String> {
        let seats = lock(&self.seats);
        let shown = |n: &u64| private || !seats.private.contains(n);
        if let Some(id) = id {
            let n = number(id).filter(|n| seats.all.contains_key(n) && shown(n));
            let n = n.ok_or_else(|| unknown(&seats, id, private))?;
            let result = self.home.join(format!("log/agents/a{n}.result.md"));
            return Ok(lock(&seats.all[&n].digest).detail(n, result.is_file()));
        }
        let lines = seats.all.iter().filter(|(n, _)| shown(n)).map(|(n, seat)| {
            let digest = lock(&seat.digest);
            match digest.progress() {
                Some(progress) => format!("{}\n   {progress}", digest.line(*n)),
                None => digest.line(*n),
            }
        });
        let lines: Vec<String> = lines.collect();
        match lines.is_empty() {
            true => Ok("No agents have run since the daemon started.".into()),
            false => Ok(lines.join("\n")),
        }
    }

    /// The profiles, for the `spawn` tool: each with its agent and the tool kinds it may use.
    pub fn describe(&self) -> String {
        let describe = |(name, profile): (&String, &Profile)| {
            let kinds = profile.allow.iter().map(|k| format!("{k:?}"));
            let may = match self.agents[&profile.agent].asks {
                true if profile.allow.is_empty() => "nothing that needs permission".to_owned(),
                true => kinds.collect::<Vec<_>>().join(", ").to_lowercase(),
                false => "anything".to_owned(),
            };
            format!("`{name}` ({} agent; may {may})", profile.agent)
        };
        let profiles: Vec<String> = self.profiles.iter().map(describe).collect();
        profiles.join(", ")
    }

    /// Logs a session's event under its title and route; what the main agent must hear of also waits for a
    /// main turn. A log that cannot be written stops the daemon, whose restart replays what was written.
    pub(crate) async fn record(&self, n: u64, digest: &Mutex<Digest>, event: Event) {
        let (title, to) = lock(digest).meta();
        if !event.wakes() {
            return self.publish(n, &title, &to, event);
        }
        let (entry, audience) = entry(n, &title, &to, event);
        if let Err(error) = self.hub.queue(entry, &audience).await {
            eprintln!("bot: the log is not writable: {error}");
            std::process::exit(1);
        }
    }

    /// Sends a session's digest to observers.
    pub(crate) fn frame(&self, n: u64, digest: &Mutex<Digest>) {
        let frame = lock(digest).frame(self.hub.seq(), n);
        self.hub.deliver(&frame, &To::Observers);
    }

    /// A session ended: its seat is free, and it is logged closed or failed.
    pub(crate) async fn ended(&self, n: u64, digest: &Mutex<Digest>, state: State, reason: String) {
        let _ = fs::remove_file(self.home.join(format!("run/agents/a{n}.pid")));
        {
            let mut seats = lock(&self.seats);
            seats.pool.take_if(|(p, _)| *p == n);
            seats.all.entry(n).and_modify(|seat| seat.orders = None);
        }
        lock(digest).set(state);
        if lock(digest).tasked() {
            self.frame(n, digest);
            let event = match state {
                State::Failed => Event::Failed { reason },
                _ => Event::Closed { reason },
            };
            self.record(n, digest, event).await;
        } else {
            eprintln!("bot: the pooled agent a{n} ended: {reason}");
        }
    }

    /// Logs an event nobody waits on.
    fn publish(&self, n: u64, title: &str, to: &str, event: Event) {
        let (entry, audience) = entry(n, title, to, event);
        if let Err(error) = self.hub.publish(entry, &audience) {
            eprintln!("bot: the log is not writable: {error}");
            std::process::exit(1);
        }
    }

    /// Room for one more task agent. At the limit, the agent idle longest closes to make it.
    fn room(&self, seats: &mut Seats) -> Result<(), String> {
        let running = seats.all.values().filter(|s| s.orders.is_some()).count();
        if running < self.limits.agents {
            return Ok(());
        }
        let all = seats.all.values_mut();
        let idle = all.filter(|s| s.orders.is_some() && lock(&s.digest).state == State::Idle);
        let longest = idle.min_by_key(|s| lock(&s.digest).changed);
        let Some(orders) = longest.and_then(|seat| seat.orders.take()) else {
            let most = self.limits.agents;
            return Err(format!(
                "No room for another agent: {most} are working. Wait for one to finish, or kill one."
            ));
        };
        let reason = "it was idle, and its place went to a new agent".into();
        let _ = orders.try_send(Order::Kill(State::Closed, reason));
        Ok(())
    }

    /// Opens a session ahead of time for the profile spawned most, when there is none.
    fn refill(self: &Arc<Self>) {
        let mut seats = lock(&self.seats);
        if !self.limits.pool || seats.pool.is_some() {
            return;
        }
        // The log may count a profile the config has since dropped.
        let used = seats.used.iter();
        let configured = used.filter(|(name, _)| self.profiles.contains_key(*name));
        let most = configured.max_by_key(|(_, count)| **count);
        let most = most.map(|(name, _)| name.clone());
        if let Some(profile) = most.or_else(|| self.profile(None).ok()) {
            seats.pool = self.seat(&mut seats, &profile).ok();
        }
    }

    /// A new seat in a new working directory, its session starting.
    fn seat(self: &Arc<Self>, seats: &mut Seats, profile: &str) -> Result<(u64, Seat), String> {
        let n = self.workspace(seats)?;
        let config = &self.profiles[profile];
        let digest = Digest::new(profile, &config.agent, config.quarantine);
        let digest = Arc::new(Mutex::new(digest));
        let (orders, inbox) = mpsc::channel(16);
        tokio::spawn(session::run(self.clone(), n, inbox, digest.clone()));
        let orders = Some(orders);
        Ok((n, Seat { digest, orders }))
    }

    /// The orders of a running agent; `take` them to stop it.
    fn orders(&self, id: &str, take: bool) -> Result<mpsc::Sender<Order>, String> {
        let mut seats = lock(&self.seats);
        let unknown = unknown(&seats, id, false);
        let seat = number(id).and_then(|n| seats.all.get_mut(&n));
        let seat = seat.ok_or(unknown)?;
        let state = lock(&seat.digest).state.name();
        let orders = match take {
            true => seat.orders.take(),
            false => seat.orders.clone(),
        };
        orders.ok_or_else(|| format!("{id} is {state}."))
    }

    /// The profile a spawn names, or the default: `default` if there is one, else the only one.
    fn profile(&self, name: Option<&str>) -> Result<String, String> {
        let names: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
        let known = |name| self.profiles.contains_key(name);
        match (name, names.as_slice()) {
            (_, []) => Err("No agent is configured; `bot init --agent` adds one.".into()),
            (Some(name), _) if known(name) => Ok(name.to_owned()),
            (None, _) if known("default") => Ok("default".into()),
            (None, [only]) => Ok((*only).to_owned()),
            (_, names) => Err(format!("Name a profile: {}.", names.join(", "))),
        }
    }

    /// A new agent's number and working directory, `workspace/a<n>/`, with the skills linked in.
    fn workspace(&self, seats: &mut Seats) -> Result<u64, String> {
        loop {
            seats.next += 1;
            let dir = self.home.join(format!("workspace/a{}", seats.next));
            match std::fs::create_dir(&dir) {
                // An earlier run's pooled session left it.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Cannot create {}: {e}.", dir.display())),
                Ok(()) => {}
            }
            for link in [".agents/skills", ".claude/skills"] {
                let link = dir.join(link);
                let linked = std::fs::create_dir_all(link.parent().expect("a link has a parent"))
                    .and_then(|()| std::os::unix::fs::symlink(self.home.join("skills"), &link));
                if let Err(error) = linked {
                    eprintln!("bot: {}: {error}", link.display());
                }
            }
            return Ok(seats.next);
        }
    }
}

/// Kills what an earlier run's agents left behind, from the process groups recorded in `run/agents/`.
/// A group is killed only while one of its processes still works in our workspace, so an id
/// reused since is left alone. That check needs /proc; without it, nothing is killed.
fn reap(home: &Path) {
    let records = fs::read_dir(home.join("run/agents"));
    let (Ok(records), Ok(workspace)) = (records, home.join("workspace").canonicalize()) else {
        return;
    };
    for record in records.flatten() {
        let group = fs::read_to_string(record.path()).ok();
        let group = group.and_then(|text| text.trim().parse().ok());
        if let Some(group) = group.filter(|g| ours(*g, &workspace))
            && acp::reap(group)
        {
            eprintln!("bot: killed process group {group}, which an earlier run left");
        }
        let _ = fs::remove_file(record.path());
    }
}

/// Whether a process of group `group` works under `workspace`, as /proc shows it.
fn ours(group: i32, workspace: &Path) -> bool {
    let Ok(procs) = fs::read_dir("/proc") else {
        return false;
    };
    procs.flatten().any(|proc| {
        let stat = fs::read_to_string(proc.path().join("stat")).unwrap_or_default();
        let rest = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
        let pgrp = rest.split_whitespace().nth(2).and_then(|g| g.parse().ok());
        let cwd = fs::read_link(proc.path().join("cwd"));
        pgrp == Some(group) && cwd.is_ok_and(|cwd| cwd.starts_with(workspace))
    })
}

/// A record of agent `n`, and who sees it.
fn entry(n: u64, title: &str, to: &str, event: Event) -> (Entry, To) {
    let audience = hub::audience(to, &event);
    let entry = Entry::Agent {
        id: format!("a{n}"),
        title: title.to_owned(),
        to: to.to_owned(),
        event,
    };
    (entry, audience)
}

/// An agent's number, from its id `a<n>`.
pub(crate) fn number(id: &str) -> Option<u64> {
    let id = id.strip_prefix("agent:").unwrap_or(id);
    id.strip_prefix('a')?.parse().ok()
}

/// The error for an id that names no agent: which ones are running, those of private turns if `private`.
fn unknown(seats: &Seats, id: &str, private: bool) -> String {
    match live(seats, private).as_slice() {
        [] => format!("No agent {id}; none is running."),
        live => format!("No agent {id}. Running: {}.", live.join(", ")),
    }
}

/// The ids of the agents whose sessions run, those a private turn started only if `private`.
fn live(seats: &Seats, private: bool) -> Vec<String> {
    let shown = |n: &u64| private || !seats.private.contains(n);
    let all = seats.all.iter();
    let live = all.filter(|(n, s)| s.orders.is_some() && shown(n));
    live.map(|(n, _)| format!("a{n}")).collect()
}

/// Forgets the oldest agents that ended, beyond the few `ps` lists.
fn forget(seats: &mut Seats) {
    let ended = seats.all.iter().filter(|(_, s)| s.orders.is_none());
    let ended: Vec<u64> = ended.map(|(n, _)| *n).collect();
    for n in &ended[..ended.len().saturating_sub(ENDED)] {
        seats.all.remove(n);
    }
}

/// The first prompt: the task, its test, and the conversation that led to it.
fn prompt(spawn: &Spawn, files: &[String]) -> String {
    let mut prompt = format!("Task: {}", spawn.task.trim());
    if let Some(test) = &spawn.done_when {
        prompt += &format!("\n\nDone when: {}", test.trim());
    }
    if !files.is_empty() {
        let files = files.join(", ");
        prompt += &format!("\n\nIts files are in your working directory: {files}.");
    }
    if !spawn.context.is_empty() {
        prompt.push_str("\n\nThe conversation that led to it, oldest first:\n");
        prompt.push_str(&spawn.context);
    }
    prompt
}

/// Copies files into an agent's working directory: the names copied, and the ones that were not, with why.
fn copy(files: &[PathBuf], dir: &Path) -> (Vec<String>, Vec<String>) {
    let (mut copied, mut failed) = (Vec::new(), Vec::new());
    for file in files {
        let name = file.file_name().unwrap_or_default().display().to_string();
        let to = dir.join(&name);
        // Opened as `read` opens it: a link swapped in since `spawn` checked the path copies nothing.
        let copy = |mut from: fs::File| io::copy(&mut from, &mut fs::File::create(&to)?);
        match to.exists() {
            true => failed.push(format!("{name}: another file has its name")),
            false => match tools::Roots::open(file).and_then(copy) {
                Ok(_) => copied.push(name),
                Err(e) => failed.push(format!("{name}: {e}")),
            },
        }
    }
    (copied, failed)
}

/// A title from a task's first words.
fn title(task: &str) -> String {
    let words: Vec<&str> = task.split_whitespace().collect();
    match words.len() {
        0..=6 => words.join(" "),
        _ => format!("{}…", words[..6].join(" ")),
    }
}
