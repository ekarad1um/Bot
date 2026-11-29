//! The rule of two, checked at load: no profile holds untrusted input, private data and outbound effects
//! together unless it says so.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::Deserialize;

pub use acp::wire::ToolKind as Kind;

use crate::config::{Agent, Config, Mcp, Profile};

/// What a capability brings toward the rule of two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Leg {
    /// Content an attacker may have written.
    Untrusted,
    /// The owner's private data.
    Private,
    /// Changes to the owner's files, and changes or messages that leave the machine.
    Effects,
}

/// Rejects a profile whose legs cover all three without `accept_risk`, and limits its agent cannot honour.
pub fn check(name: &str, profile: &Profile, agent: &Agent, config: &Config) -> Result<()> {
    if profile.allow.contains(&Kind::SwitchMode) {
        bail!("profile.{name}: `switch_mode` is always rejected; the profile fixes the mode");
    }
    if !agent.asks && !profile.allow.is_empty() {
        bail!(
            "profile.{name}: `allow` cannot bind agent `{}`, which sends no permission requests",
            profile.agent
        );
    }
    if may(profile, agent, Kind::Execute) && !agent.sandbox && profile.network == Some(false) {
        bail!(
            "profile.{name}: `network = false` cannot bind agent `{}`, which has no shell sandbox",
            profile.agent
        );
    }
    if all_three(&legs(profile, agent, &config.mcp)) && !profile.accept_risk {
        bail!(
            "profile.{name} holds untrusted input, private data and outbound effects (the rule of two); \
             remove one, or set `accept_risk = true`"
        );
    }
    Ok(())
}

/// What a profile brings toward the rule of two.
pub fn legs(profile: &Profile, agent: &Agent, mcp: &BTreeMap<String, Mcp>) -> Vec<Leg> {
    let execute = may(profile, agent, Kind::Execute);
    let mut legs = Vec::new();
    if may(profile, agent, Kind::Fetch) {
        legs.extend([Leg::Untrusted, Leg::Effects]);
    }
    if execute && (!agent.sandbox || profile.network != Some(false)) {
        legs.push(Leg::Effects);
    }
    // What it writes in the owner's files, the main agent reads back as theirs.
    let changes = [Kind::Edit, Kind::Delete, Kind::Move, Kind::Execute];
    if !profile.roots.is_empty() && changes.iter().any(|kind| may(profile, agent, *kind)) {
        legs.push(Leg::Effects);
    }
    // Without permission requests nothing checks paths, and without a sandbox the shell reaches every file.
    if !profile.roots.is_empty() || !agent.asks || (execute && !agent.sandbox) {
        legs.push(Leg::Private);
    }
    legs.extend(profile.mcp.iter().flat_map(|server| &mcp[server].legs));
    legs
}

/// Whether legs cover untrusted input, private data and outbound effects together.
pub fn all_three(legs: &[Leg]) -> bool {
    legs.contains(&Leg::Untrusted) && legs.contains(&Leg::Private) && legs.contains(&Leg::Effects)
}

/// Whether the profile's agent may use a tool kind: an agent that never asks can use any.
fn may(profile: &Profile, agent: &Agent, kind: Kind) -> bool {
    !agent.asks || profile.allow.contains(&kind)
}
