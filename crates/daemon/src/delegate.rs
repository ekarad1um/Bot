//! The main agent's tools for subagents, routes and jobs: `ps`, `message`, `spawn`, `kill` and `schedule`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent::{BoxFuture, Effect, Output, Tool};
use llm::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tools::Roots;

use crate::context::channel_of;
use crate::hub::{self, Hub};
use crate::jobs::{Job, Jobs};
use crate::lock;
use crate::log::{Entry, Guards};
use crate::supervisor::{Spawn, Supervisor, number};

/// Lines kept for `context: recent`.
const RECENT: usize = 40;
/// How much of them a spawn attaches: about 2k tokens.
const CONTEXT: usize = 8000;
/// Why a tainted turn's tool refuses.
const TAINTED: &str = "This turn holds words from someone other than the owner, or from an agent that reads \
                       untrusted content, so";
/// Where a tainted turn's `message` goes.
const REACH: &str = "`message` reaches only this turn's route.";
/// What the main agent can do instead.
const ASK: &str = "Ask the owner; their answer starts a clean turn.";
/// Why `note` refuses in a turn that holds words said while incognito.
const INCOGNITO: &str = "This turn holds words said while incognito, and nothing said then is noted. If the owner \
                         wants it kept, they can say it again after /incognito off.";
/// Why a `message` to an agent waits for the owner: only they decide what follows its news.
const UNHEARD: &str = "Only the owner decides what an agent is told after its question, result or failure, and \
                       they have not heard it yet. Ask them in your reply; their answer comes back to you, and then \
                       `message` passes it on.";
/// The agents one turn may start, and what the one after them is told.
const SPAWNS: u32 = 4;
const STORM: &str = "A turn starts at most four agents. Tell the owner what these are doing; their next turn \
                     can start more.";
/// Why a log is no file for an agent: it holds words kept from agents.
const LOG: &str = "is a log, which no agent is given: say in the task what it needs.";
/// Why a turn said while incognito sets no job: it would keep their words past it, for `ps` to list.
const PRIVATE_JOB: &str = "This turn holds words said while incognito, and a job would keep them after it. If the \
                           owner wants one, they can ask again after /incognito off.";
/// Why a turn that an agent's news started cannot set a `wake`.
const AGENT_WAKE: &str = "Only the owner decides what follows an agent's question, result or failure, and a `wake` \
                          would start a turn that could answer it for them. Ask them in your reply; a `say` can \
                          remind them.";
/// Why a private turn cannot tell an agent that no private turn started.
const PRIVATE_AGENT: &str = "This turn holds words said while incognito, and that agent was not started in one: \
                             what it reports later would carry them as not private. If the owner wants it told, \
                             they can say so again after /incognito off.";
/// Why a turn that an agent's news started cannot start new work.
const NEW_WORK: &str = "Only the owner decides whether new work follows an agent's question, result or failure. \
                        Say what happened in your reply and ask; their answer comes back to you, and then `spawn` \
                        can start it.";

/// What the tools know of the turn they run in, kept by the main loop.
#[derive(Debug, Default)]
pub struct Now {
    /// The running turn.
    pub turn: u64,
    /// The running turn's route.
    pub to: String,
    /// What the running turn may not do.
    pub guards: Guards,
    /// The event a note cites: the turn's newest owner input, or else its newest event.
    pub cite: u64,
    /// Whether incognito is on: what joins the context now is private.
    pub incognito: bool,
    /// Whether the running turn holds private words.
    pub private: bool,
    /// The agents the running turn has started.
    pub spawns: u32,
    /// The owner's latest words and the replies, each with its route.
    recent: VecDeque<(String, String)>,
    /// The last input noted, so one that steers and later joins a turn is noted once.
    heard: u64,
}

impl Now {
    /// Notes the owner's input `seq` on a route, once.
    pub fn heard(&mut self, seq: u64, to: &str, text: &str) {
        if seq > self.heard {
            self.heard = seq;
            self.said(to, "owner", text);
        }
    }

    /// Notes what was said on a route: `who` is `owner` or `assistant`.
    pub fn said(&mut self, to: &str, who: &str, text: &str) {
        // What is said while incognito is no agent's context, whenever the agent starts; nor is a reply that may
        // hold others' words, which its turn could not pass to an agent that acts.
        let tainted = who == "assistant" && self.guards.tainted;
        if !text.trim().is_empty() && !self.private && !self.incognito && !tainted {
            let line = format!("{who}: {}", text.trim());
            crate::push(&mut self.recent, (to.to_owned(), line), RECENT);
        }
    }

    /// The latest exchanges on the turn's route, oldest first, within `CONTEXT` characters.
    fn transcript(&self) -> String {
        let mut size = 0;
        let on_route = self.recent.iter().rev().filter(|(to, _)| *to == self.to);
        let fit = on_route.take_while(|(_, line)| {
            size += line.len() + 1;
            size <= CONTEXT
        });
        let mut lines: Vec<&str> = fit.map(|(_, line)| line.as_str()).collect();
        lines.reverse();
        lines.join("\n")
    }
}

/// `ps`, `note`, `forget`, `message`, `spawn`, `kill` and `schedule`, in the order the model sees them.
pub fn tools(
    sup: &Arc<Supervisor>,
    hub: &Arc<Hub>,
    roots: &Arc<Roots>,
    now: &Arc<Mutex<Now>>,
    jobs: &Arc<Jobs>,
) -> Vec<Arc<dyn Tool>> {
    let tool = |verb| {
        Arc::new(Delegate {
            verb,
            sup: sup.clone(),
            hub: hub.clone(),
            roots: roots.clone(),
            now: now.clone(),
            jobs: jobs.clone(),
        }) as Arc<dyn Tool>
    };
    let turn: tools::Turn = {
        let now = now.clone();
        Arc::new(move || {
            let now = lock(&now);
            if now.guards.tainted {
                return Err(format!("{TAINTED} it cannot write a note. {ASK}"));
            }
            if now.private {
                return Err(INCOGNITO.into());
            }
            let (turn, event, to) = (now.turn, now.cite, now.to.clone());
            Ok(tools::Cite { turn, event, to })
        })
    };
    vec![
        tool(Verb::Ps),
        Arc::new(tools::Note::new(hub.home(), turn.clone())),
        Arc::new(crate::forget::Forget::new(hub.home(), turn)),
        tool(Verb::Message),
        tool(Verb::Spawn),
        tool(Verb::Kill),
        tool(Verb::Schedule),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Ps,
    Message,
    Spawn,
    Kill,
    Schedule,
}

struct Delegate {
    verb: Verb,
    sup: Arc<Supervisor>,
    hub: Arc<Hub>,
    roots: Arc<Roots>,
    now: Arc<Mutex<Now>>,
    jobs: Arc<Jobs>,
}

/// Every tool's arguments; each takes its own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    id: Option<String>,
    to: Option<String>,
    text: Option<String>,
    name: Option<String>,
    when: Option<String>,
    say: Option<String>,
    wake: Option<String>,
    task: Option<String>,
    done_when: Option<String>,
    profile: Option<String>,
    context: Option<String>,
    title: Option<String>,
    reason: Option<String>,
    files: Option<Vec<String>>,
}

impl Tool for Delegate {
    fn spec(&self) -> ToolSpec {
        let string = json!({"type": "string"});
        let (name, description, properties, required) = match self.verb {
            Verb::Ps => (
                "ps",
                "List the agents you spawned: each one's task, state and age, and under one at work its \
                 progress: the step it is on, its latest tool call and the end of what it said. With an id, \
                 show its whole plan, last three tool calls and more of its words, and where its transcript \
                 and result are."
                    .to_owned(),
                json!({"id": string}),
                json!([]),
            ),
            Verb::Message => (
                "message",
                "Send text elsewhere than the reply: to another channel by its name, such as `cli` or \
                 `telegram`, to `*` for every channel, or to an agent as `agent:<id>`. A channel returns \
                 delivered, or queued until it is back. To an agent it answers its question, joins the turn \
                 it is working on if it can be steered, or waits for its next turn; it returns which: \
                 answered, steered, queued or sent."
                    .to_owned(),
                json!({"to": string, "text": string}),
                json!(["to", "text"]),
            ),
            Verb::Spawn => (
                "spawn",
                format!(
                    "Start an agent on a task: for anything that needs the web, a command, a change to a file \
                     or more than a minute. Returns its id at once; its question or result comes back to \
                     you as an event, so never poll. Give the whole task with the owner's constraints. \
                     `context`: `recent` (default) sends the latest exchanges on this route along, `none` \
                     only the task. `files`: paths you can read, copied into its working directory. \
                     Profiles: {}.",
                    self.sup.describe()
                ),
                json!({"task": string, "done_when": string, "profile": string, "context": string,
                       "title": string, "files": {"type": "array", "items": string}}),
                json!(["task"]),
            ),
            Verb::Kill => (
                "kill",
                "Stop an agent: its turn is cancelled and its processes end. With a job's name, delete the \
                 job."
                    .to_owned(),
                json!({"id": string, "reason": string}),
                json!(["id"]),
            ),
            Verb::Schedule => (
                "schedule",
                "Set a job, kept until it is done or deleted: `say` sends its words then as they are, with \
                 no model call, as a reminder; `wake` starts a turn of yours then, with its words as what to \
                 do. `when`: `at 2026-11-23 08:00` (local time), `in 20m`, `every 2h`, or `cron \"0 8 * * \
                 1-5\"` with a time zone after it if not the local one. `to`: this turn's route unless \
                 given; `*` for every channel. A job of the same name is replaced. It returns when the job \
                 fires next: tell the owner. `ps` lists jobs, and `kill` with a job's name deletes it."
                    .to_owned(),
                json!({"name": string, "when": string, "say": string, "wake": string, "to": string}),
                json!(["name", "when"]),
            ),
        };
        ToolSpec {
            name: name.into(),
            description,
            schema: json!({"type": "object", "properties": properties, "required": required}),
        }
    }

    fn effect(&self) -> Effect {
        match self.verb {
            Verb::Ps => Effect::Look,
            _ => Effect::Change,
        }
    }

    fn call(&self, args: Value, _: CancellationToken) -> BoxFuture<'_, Output> {
        agent::boxed(async move {
            let text = self.act(agent::args(args)?).await.map_err(Output::error)?;
            // What the owner was told is being done, done: unless a file did not copy, or a job's time is
            // theirs to hear.
            Ok(Output {
                settled: !matches!(self.verb, Verb::Ps | Verb::Schedule)
                    && !text.contains("not copied"),
                untrusted: self.verb == Verb::Ps && self.sup.tells(lock(&self.now).private),
                ..Output::ok(text)
            })
        })
    }
}

impl Delegate {
    /// A file the main agent may read, for an agent's working directory.
    fn file(&self, path: &str) -> Result<PathBuf, String> {
        let real = self.roots.resolve(path)?;
        // A log holds words kept from agents: those said while incognito, and quarantined agents' own.
        if self.roots.display(&real).starts_with("log/") {
            return Err(format!("{path} {LOG}"));
        }
        match real.is_file() {
            true => Ok(real),
            false => Err(format!("{path} is not a file; `files` takes files.")),
        }
    }

    /// Whether words may go to a route: a channel, every channel, or this turn's own conversation.
    fn reaches(&self, to: &str) -> Result<(), String> {
        // A conversation gets no words but its own turn's: who else reads it, only its channel knows.
        let known = lock(&self.now).to == to || !to.contains(':');
        let channels = self.hub.channels();
        if to != "*" && !(known && channels.contains(&channel_of(to))) {
            return Err(format!(
                "There is no route `{to}`. The channels are {}; `*` sends to all of them, a conversation \
                 within one gets only the reply to what the owner says there, and `agent:<id>` reaches an \
                 agent.",
                channels.join(", ")
            ));
        }
        Ok(())
    }

    /// Sends text to a route, or to every channel with `*`: logged, so a channel that is offline gets it
    /// when it resumes.
    fn post(&self, to: String, text: String) -> Result<String, String> {
        self.reaches(&to)?;
        let (turn, audience) = (lock(&self.now).turn, hub::route(&to));
        let sent = self.hub.publish(Entry::Sent { turn, to, text }, &audience);
        sent.map_err(|e| format!("Not sent: {e}."))?;
        Ok(match self.hub.online(&audience) {
            true => "delivered".into(),
            false => "queued".into(),
        })
    }

    async fn act(&self, args: Args) -> Result<String, String> {
        let missing = |name| format!("Invalid arguments: `{name}` is required.");
        // The running turn's route, what it may not do, and whether it holds private words.
        let (route, guards, private) = {
            let now = lock(&self.now);
            (now.to.clone(), now.guards.clone(), now.private)
        };
        match self.verb {
            Verb::Ps => match (self.jobs.list(args.id.as_deref()), args.id) {
                (Some(job), Some(_)) => Ok(job),
                (Some(jobs), None) => Ok(format!("{}\n{jobs}", self.sup.ps(None, private)?)),
                (None, id) => self.sup.ps(id.as_deref(), private),
            },
            Verb::Message => {
                let to = args.to.ok_or(missing("to"))?;
                let text = args.text.ok_or(missing("text"))?;
                let Some(id) = to.strip_prefix("agent:") else {
                    if guards.tainted && to != route {
                        return Err(format!("{TAINTED} {REACH} {ASK}"));
                    }
                    return self.post(to, text);
                };
                // By number, as the message is delivered: any spelling of the agent is that agent.
                if guards.by_agent || guards.agents.iter().any(|a| number(a) == number(id)) {
                    return Err(UNHEARD.into());
                }
                // What the agent says next could carry them back as its own words.
                if guards.tainted {
                    return Err(format!("{TAINTED} {REACH} {ASK}"));
                }
                // And words said while incognito, as not private, unless a private turn started it.
                if private && !self.sup.private(id) {
                    return Err(PRIVATE_AGENT.into());
                }
                self.sup.message(id, text).await.map(str::to_owned)
            }
            Verb::Spawn => {
                let context = match args.context.as_deref() {
                    Some("none") => String::new(),
                    _ => lock(&self.now).transcript(),
                };
                let task = args.task.ok_or(missing("task"))?;
                if guards.by_agent {
                    return Err(NEW_WORK.into());
                }
                // One that cannot act would still report what its task carried, as its own words.
                if guards.tainted {
                    return Err(format!("{TAINTED} it cannot start an agent. {ASK}"));
                }
                if lock(&self.now).spawns == SPAWNS {
                    return Err(STORM.into());
                }
                let files = args.files.iter().flatten().map(|path| self.file(path));
                let files = files.collect::<Result<Vec<_>, _>>()?;
                let id = self.sup.spawn(Spawn {
                    task,
                    done_when: args.done_when,
                    profile: args.profile,
                    title: args.title,
                    to: route,
                    context,
                    files,
                    private,
                })?;
                lock(&self.now).spawns += 1;
                Ok(format!("agent:{id}"))
            }
            Verb::Kill => {
                let id = args.id.ok_or(missing("id"))?;
                // Deleting a job changes what is to come, as setting one does.
                if guards.tainted && self.jobs.list(Some(&id)).is_some() {
                    return Err(format!("{TAINTED} it cannot delete a job. {ASK}"));
                }
                if let Ok(true) = self.jobs.delete(&id) {
                    return Ok(format!("Deleted the job `{id}`."));
                }
                let reason = args.reason.as_deref().unwrap_or("the assistant stopped it");
                self.sup.kill(&id, reason).await
            }
            Verb::Schedule => {
                if guards.tainted {
                    return Err(format!("{TAINTED} it cannot schedule. {ASK}"));
                }
                if private {
                    return Err(PRIVATE_JOB.into());
                }
                // A wake's turn holds no agent's news, so it could answer one the owner has not heard.
                if (guards.by_agent || !guards.agents.is_empty()) && args.wake.is_some() {
                    return Err(AGENT_WAKE.into());
                }
                let to = args.to.unwrap_or(route);
                self.reaches(&to)?;
                self.jobs.set(Job {
                    name: args.name.ok_or(missing("name"))?,
                    when: args.when.ok_or(missing("when"))?,
                    say: args.say,
                    wake: args.wake,
                    to,
                    since: None,
                })
            }
        }
    }
}
