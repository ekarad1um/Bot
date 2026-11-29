//! `bot serve`: the hub and the main loop, wired from the home's config.

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agent::Agent;
use anyhow::{Context, Result};
use llm::{Provider, Slot, Target};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use tokio::net::TcpListener;
use tools::Roots;

use crate::brain::Brain;
use crate::config::{self, Config};
use crate::delegate::{self, Now};
use crate::dream;
use crate::hub::{self, Gate, Hub};
use crate::jobs::Jobs;
use crate::log::Log;
use crate::prompt;
use crate::supervisor::{Limits, Supervisor};

/// The output cap of each main call.
const MAX_TOKENS: u32 = 8192;
/// Model calls per turn.
const STEPS: u32 = 8;

/// How a run ended.
#[derive(Debug)]
pub enum Ended {
    /// The main loop stopped.
    Stopped,
    /// The WebUI wrote a config that a start's checks hold, which `bot serve` starts again on. The
    /// home's lock comes with it, held while what is left of the run ends.
    Applied(std::fs::File),
}

/// Loads the home, resolves its keys and serves until the process is stopped.
pub async fn serve(home: &Path) -> Result<Ended> {
    let config = ready(home, &config::read(home)?)?;
    let provider = Arc::new(slot(home, &config)?);
    let listener = TcpListener::bind(config.hub.listen).await;
    let listener = listener.with_context(|| format!("cannot listen on {}", config.hub.listen))?;
    eprintln!("bot: listening on {}", listener.local_addr()?);
    run(home, &config, provider, listener, Limits::of(&config)).await
}

/// A config's text checked as a start checks it before it listens: what the file says, its agents' probes, the
/// main slot's keys, the read roots, the channels' tokens and the dream's keys. The WebUI's Apply
/// runs it before it writes the file.
pub fn ready(home: &Path, text: &str) -> Result<Config> {
    let config = config::parse(home, text)?;
    crate::probe::check(home, &config)?;
    slot(home, &config)?;
    roots(home, &config)?;
    gates(home, &config)?;
    if let Some(dream) = &config.slot.dream {
        slot_of(home, &config, dream)?;
    }
    Ok(config)
}

/// Runs the hub on `listener`, the main loop on `provider` and the supervisor under `limits` until the hub
/// or the main loop stops. There is no shutdown path: the log is written as things happen, and the next
/// start replays it.
pub async fn run(
    home: &Path,
    config: &Config,
    provider: Arc<dyn Provider>,
    listener: TcpListener,
    limits: Limits,
) -> Result<Ended> {
    // One daemon to a home, held while it runs: a second would write the same log and memory.
    let held = std::fs::File::create(home.join("run/lock")).context("run/lock")?;
    held.try_lock().context("another daemon serves this home")?;
    let roots = Arc::new(roots(home, config)?);
    let log = Log::start(home)?;
    let gates = gates(home, config)?;
    let origins = origins(listener.local_addr()?, config);
    let marks = crate::mark::Marks(config.mark.clone());
    let (hub, inputs, signals) = Hub::new(gates, origins, log, marks);
    // Each reads the log's newest file through once, a record at a time: it carries what came before.
    let records = hub.records(false);
    let sup = Supervisor::start(home, config, hub.clone(), limits.clone(), records).await;
    let now = Arc::new(Mutex::new(Now::default()));
    // No model is shown a secret the daemon has read, wherever its words came from.
    let strike = |request: &mut llm::Request| request.texts().for_each(crate::secret::conceal);
    let gated = |provider: Arc<dyn Provider>| llm::gated(provider, Box::new(strike));
    let provider = gated(provider);
    let jobs = Jobs::new(hub.clone());
    // The main tools in their fixed order, part of the cached prompt prefix.
    let mut tools = tools::looking(&roots);
    tools.extend(delegate::tools(&sup, &hub, &roots, &now, &jobs));
    tools.retain(|tool| limits.note || !["note", "forget"].contains(&tool.spec().name.as_str()));
    let dreams = config.slot.dream.as_ref();
    let dreamer = Agent {
        provider: match dreams {
            Some(slot) => gated(Arc::new(slot_of(home, config, slot)?)),
            None => provider.clone(),
        },
        system: dream::ASK.into(),
        tools: Vec::new(),
        effort: dreams.unwrap_or(&config.slot.main).effort,
        image_effort: None,
        max_tokens: MAX_TOKENS,
        // Twice a turn's, for a batch that must also make room in full files.
        steps: 2 * STEPS,
    };
    let agent = Agent {
        provider,
        system: prompt::system(home, limits.note, &hub.marks),
        tools,
        effort: config.slot.main.effort,
        image_effort: config.slot.main.image_effort,
        max_tokens: MAX_TOKENS,
        steps: STEPS,
    };
    let (records, lanes, shared) = (hub.records(false), (inputs, signals), hub.clone());
    let brain = Brain::new((agent, dreamer), records, shared, lanes, sup, now, &limits);
    // Only now: a missed reminder it fires at once would otherwise reach the main loop twice, from the
    // log the main loop just read and from the inbox.
    tokio::spawn(jobs.run());
    let (applied, served) = (hub.applied.clone(), axum::serve(listener, hub::router(hub)));
    tokio::select! {
        served = served => served.map(|()| Ended::Stopped).context("the hub stopped"),
        () = brain.run() => Ok(Ended::Stopped),
        () = applied.cancelled() => Ok(Ended::Applied(held)),
    }
}

/// Starts `bot serve` again in place, on the config an apply wrote. The run's tasks end first, as at a crash, and
/// its agents with them; each is waited for, or it would be left a zombie of this process.
pub fn again(home: &Path, runtime: tokio::runtime::Runtime) -> Result<()> {
    // A moment for the apply's answer to go out; then no task is left to start an agent or log one's end.
    std::thread::sleep(std::time::Duration::from_millis(200));
    runtime.shutdown_timeout(std::time::Duration::from_secs(1));
    let seats = std::fs::read_dir(home.join("run/agents"));
    for seat in seats.into_iter().flatten().flatten() {
        let group = std::fs::read_to_string(seat.path()).unwrap_or_default();
        let group = group.trim().parse().unwrap_or_default();
        let pid = nix::unistd::Pid::from_raw(group);
        // Only a child still running is one of this run's agents: an id a record names may be another's by now.
        // It is waited for even when the kill finds it gone, since macOS signals no group of zombies.
        if group > 1 && waitpid(pid, Some(WaitPidFlag::WNOHANG)) == Ok(WaitStatus::StillAlive) {
            acp::reap(group);
            let _ = waitpid(pid, None);
        }
    }
    // As it was started, which finds a binary an upgrade put in its place; its own path then names none on Linux.
    let mut args = std::env::args_os();
    let me = args.next().unwrap_or_default();
    let error = std::process::Command::new(me).args(args).exec();
    Err(error).context("cannot start again")
}

/// The origins a browser may present to a hub at `addr`: its own, which a page it serves presents, then the
/// configured ones.
pub fn origins(addr: std::net::SocketAddr, config: &Config) -> Vec<String> {
    let mut origins = vec![format!("http://{addr}")];
    if addr.ip().is_loopback() {
        origins.push(format!("http://localhost:{}", addr.port()));
    }
    origins.extend(config.hub.origins.iter().cloned());
    origins
}

/// What the main agent may read: the home, and the configured roots as they really are.
fn roots(home: &Path, config: &Config) -> Result<Roots> {
    let roots: Vec<PathBuf> = config.main.roots.iter().map(PathBuf::from).collect();
    Roots::new(home, &roots).context("the read roots")
}

/// The channels allowed to connect, each with the token its config names.
fn gates(home: &Path, config: &Config) -> Result<Vec<Gate>> {
    let gate = |channel: &config::Channel| {
        let name = &channel.name;
        let token = channel.token.resolve(home);
        let token = token.with_context(|| format!("channel {name}"))?;
        // An empty one would match an empty bearer, and sign passes with no key.
        anyhow::ensure!(!token.is_empty(), "channel {name}: its token is empty");
        Ok(Gate {
            name: name.clone(),
            token,
            observe: channel.observe,
            medium: channel.medium,
        })
    };
    config.channel.iter().map(gate).collect()
}

/// The main slot: its model, then its fallback. Keys are resolved now, so a missing one fails at start.
pub fn slot(home: &Path, config: &Config) -> Result<Slot> {
    slot_of(home, config, &config.slot.main)
}

/// A slot of the config, as [`slot`] builds the main one.
fn slot_of(home: &Path, config: &Config, slot: &config::Slot) -> Result<Slot> {
    let target = |name: &str, model: &str| -> Result<Target> {
        let provider = &config.provider[name];
        let key = provider.api_key.resolve(home);
        let key = key.with_context(|| format!("the key of provider.{name}"))?;
        Ok(Target {
            provider: llm::connect(provider.dialect, &provider.base_url, key),
            model: model.to_owned(),
        })
    };
    let fallback = match &slot.fallback {
        Some(f) => Some(target(&f.provider, &f.model)?),
        None => None,
    };
    Ok(Slot::new(target(&slot.provider, &slot.model)?, fallback))
}
