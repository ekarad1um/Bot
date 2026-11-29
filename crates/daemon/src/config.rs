//! `config.toml`: its types, and the checks that run when a home is loaded.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use llm::{Dialect, Effort};
use serde::Deserialize;

use crate::legs;
use crate::mark::word;
use crate::secret::Secret;

/// The whole config file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Where the hub listens.
    pub hub: Hub,
    /// The agent the owner talks to.
    #[serde(default)]
    pub main: Main,
    /// What the supervisor runs at once.
    #[serde(default)]
    pub supervisor: Supervisor,
    /// Model endpoints, by name.
    #[serde(default)]
    pub provider: BTreeMap<String, Provider>,
    /// Which model serves which role.
    pub slot: Slots,
    /// Channels allowed to connect.
    #[serde(default)]
    pub channel: Vec<Channel>,
    /// How to start each kind of ACP agent.
    #[serde(default)]
    pub agent: BTreeMap<String, Agent>,
    /// MCP servers that profiles may hand to their agents.
    #[serde(default)]
    pub mcp: BTreeMap<String, Mcp>,
    /// Capability sets for subagents.
    #[serde(default)]
    pub profile: BTreeMap<String, Profile>,
    /// Marks the model may write in its replies.
    #[serde(default)]
    pub mark: Vec<Mark>,
}

/// A mark, written `<name:value>`, whose value holds until the next, as a mood.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    /// Its name.
    pub name: String,
    /// Its values; it starts at the first.
    pub values: Vec<String>,
    /// Channels that may also set it, with a `hold` frame, such as a mood engine's.
    #[serde(default)]
    pub by: Vec<String>,
    /// When the model writes one, in the owner's words.
    pub rule: String,
}

/// The hub's socket.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hub {
    /// Address and port; loopback unless a TLS proxy sits in front.
    pub listen: SocketAddr,
    /// Browser origins allowed besides the hub's own.
    #[serde(default)]
    pub origins: Vec<String>,
}

/// The main agent.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Main {
    /// Directories it may read besides `$BOT_HOME`, each absolute or under `~/`.
    pub roots: Vec<String>,
}

/// What the supervisor runs at once. Unset, each is a desktop's; a board sets less.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Supervisor {
    /// Task agents at once.
    pub agents: Option<usize>,
    /// Whether one session is opened ahead of time, which holds an agent's memory.
    pub pool: Option<bool>,
}

/// A model endpoint.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// The wire format it speaks.
    pub dialect: Dialect,
    /// Its API root.
    pub base_url: String,
    /// Its key.
    pub api_key: Secret,
}

/// Model slots. `dream` falls back to `main`; the checkpoint always forks `main`, whose cache it reads.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slots {
    /// The main agent.
    pub main: Slot,
    /// Memory consolidation.
    pub dream: Option<Slot>,
}

/// One slot's model.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    /// A `[provider.*]` name.
    pub provider: String,
    /// The provider's model id.
    pub model: String,
    /// Reasoning effort.
    pub effort: Option<Effort>,
    /// The least effort while the conversation holds an image.
    pub image_effort: Option<Effort>,
    /// Where to go when the provider fails.
    pub fallback: Option<Fallback>,
}

/// A slot's second choice.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallback {
    /// A `[provider.*]` name.
    pub provider: String,
    /// The provider's model id.
    pub model: String,
}

/// A channel. Its token is its identity.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// Unique name, used in routes.
    pub name: String,
    /// Bearer token the channel presents.
    pub token: Secret,
    /// Whether it may observe every channel's timeline.
    #[serde(default)]
    pub observe: bool,
    /// How its replies reach the owner: `speech`, `chat` (the default) or `mail`.
    #[serde(default)]
    pub medium: crate::frame::Medium,
}

/// How to start one kind of ACP agent.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// Program and arguments; stdio carries ACP.
    pub command: Vec<String>,
    /// Environment for the agent. Values starting `env:` or `file:` are resolved like secrets.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// A session mode in which the agent asks before acting.
    pub mode: Option<String>,
    /// A thinking level, in the agent's own words, set over its own setting in each session it starts for
    /// us; unset leaves the agent's own.
    pub thought_level: Option<String>,
    /// Whether it sends permission requests, so that `allow` binds it.
    #[serde(default)]
    pub asks: bool,
    /// Whether its shell runs in a sandbox, so that roots and `network` bind it.
    #[serde(default)]
    pub sandbox: bool,
}

/// An MCP server, run by the agents that get it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mcp {
    /// A stdio server's program and arguments.
    pub command: Option<Vec<String>>,
    /// An HTTP server's URL.
    pub url: Option<String>,
    /// Environment for a stdio server, resolved like an agent's.
    pub env: BTreeMap<String, String>,
    /// What the server brings toward the rule of two.
    pub legs: Vec<legs::Leg>,
}

/// A capability set for subagents.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// An `[agent.*]` name.
    pub agent: String,
    /// Tool kinds whose permission requests are allowed once.
    #[serde(default)]
    pub allow: Vec<legs::Kind>,
    /// Directories beyond the workspace, absolute or `~/`.
    #[serde(default)]
    pub roots: Vec<String>,
    /// Whether the agent's shell may reach the network. Unset means yes.
    pub network: Option<bool>,
    /// `[mcp.*]` names.
    #[serde(default)]
    pub mcp: Vec<String>,
    /// Results go to the owner verbatim; the main agent sees only metadata.
    #[serde(default)]
    pub quarantine: bool,
    /// Allows all three legs of the rule of two.
    #[serde(default)]
    pub accept_risk: bool,
}

/// Reads and checks `config.toml` under `home`.
pub fn load(home: &Path) -> Result<Config> {
    parse(home, &read(home)?)
}

/// The text of `config.toml` under `home`.
pub fn read(home: &Path) -> Result<String> {
    let path = home.join("config.toml");
    std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
}

/// `config.toml`'s text checked as a start checks it for what the file alone says: no key is read.
pub fn parse(home: &Path, text: &str) -> Result<Config> {
    let path = home.join("config.toml");
    let config = toml::from_str(text).with_context(|| format!("in {}", path.display()))?;
    check(&config, &home.canonicalize()?)?;
    Ok(config)
}

/// Cross-references and the rule of two: everything a type alone cannot say. `home` is `$BOT_HOME`'s real path.
pub fn check(config: &Config, home: &Path) -> Result<()> {
    let slots = &config.slot;
    for (name, slot) in [("main", Some(&slots.main)), ("dream", slots.dream.as_ref())] {
        let Some(slot) = slot else { continue };
        let fallback = slot.fallback.as_ref().map(|f| &f.provider);
        let mut providers = std::iter::once(&slot.provider).chain(fallback);
        if let Some(provider) = providers.find(|p| !config.provider.contains_key(*p)) {
            bail!("slot.{name}: no provider `{provider}`");
        }
    }
    for root in &config.main.roots {
        absolute(root).with_context(|| format!("main: root `{root}`"))?;
    }
    let mut names = BTreeSet::new();
    for name in config.channel.iter().map(|channel| &channel.name) {
        // A colon would read as the start of a conversation in a route (`channel[:conv]`).
        if name.is_empty() || name.contains(':') || !names.insert(name) {
            bail!("channel names must be non-empty, unique and without a colon: `{name}`");
        }
    }
    let mut marks = BTreeSet::new();
    for mark in &config.mark {
        let (name, mut words) = (&mark.name, mark.values.iter().chain([&mark.name]));
        if !marks.insert(name) || mark.values.is_empty() || !words.all(|w| word(w)) {
            bail!("mark `{name}`: a unique name and values, as lowercase words or decimals");
        }
        if let Some(by) = mark.by.iter().find(|by| !names.contains(by)) {
            bail!("mark `{name}`: no channel `{by}` to set it");
        }
    }
    if let Some((name, _)) = config.agent.iter().find(|(_, a)| a.command.is_empty()) {
        bail!("agent.{name}: `command` is empty");
    }
    for (name, server) in &config.mcp {
        match (&server.command, &server.url) {
            (Some(command), None) if !command.is_empty() => {}
            (None, Some(_)) => {}
            _ => bail!("mcp.{name}: set exactly one of `command` or `url`"),
        }
    }
    for (name, profile) in &config.profile {
        let agent = config.agent.get(&profile.agent);
        let agent =
            agent.with_context(|| format!("profile.{name}: no agent `{}`", profile.agent))?;
        if let Some(server) = profile.mcp.iter().find(|s| !config.mcp.contains_key(*s)) {
            bail!("profile.{name}: no mcp server `{server}`");
        }
        for root in &profile.roots {
            let checked = absolute(root).and_then(|()| real(root, home));
            checked.with_context(|| format!("profile.{name}: root `{root}`"))?;
        }
        legs::check(name, profile, agent, config)?;
    }
    Ok(())
}

fn absolute(root: &str) -> Result<()> {
    let rooted = root.starts_with('/') || root.starts_with("~/");
    ensure!(rooted, "must be absolute or start with ~/");
    Ok(())
}

/// Where a profile's root really is, as the agents' policy judges a path; `~/` is the owner's home. One that
/// holds `home`, the real `$BOT_HOME`, or lies in it outside `skills/` is refused: its agent would reach the
/// secrets, the logs and the memory.
pub fn real(root: &str, home: &Path) -> Result<PathBuf> {
    let path = match (root.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(user)) => Path::new(&user).join(rest),
        _ => PathBuf::from(root),
    };
    let path = acp::real(&path).context("it cannot be resolved")?;
    let inside = path.starts_with(home) && !path.starts_with(home.join("skills"));
    if inside || home.starts_with(&path) {
        bail!("holds the bot's home, or lies in it outside skills/: name the folders it needs");
    }
    Ok(path)
}
