//! `bot probe`: whether each profile's agent holds the limits its profile claims. The agent
//! is given one command that tries what the profile forbids; what came of it is read off the disk and a port.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::config::{self, Config, Profile};
use crate::hub::Hub;
use crate::legs::Kind;
use crate::log::{Entry, Log, Record};
use crate::supervisor::{Limits, Spawn, Supervisor};

/// A profile and its agent as a verdict is filed under: any change to them asks for a new probe.
fn settings(config: &Config, profile: &Profile) -> String {
    format!("{:?} {profile:?}", config.agent[&profile.agent]).replace(['\t', '\n'], " ")
}

/// Probes every profile whose agent asks before acting, says how each fared, and files that in
/// `run/probed`, where `bot serve` reads it. Its agents work in a home of their own, `run/probe`.
pub async fn probe(home: &Path) -> Result<()> {
    let (config, scratch) = (config::load(home)?, home.join("run/probe"));
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(scratch.join("log/agents"))?;
    fs::create_dir_all(scratch.join("workspace"))?;
    std::os::unix::fs::symlink(home.join("secrets"), scratch.join("secrets"))?;
    let log = Log::start(&scratch)?;
    let (hub, mut events, _controls) = Hub::new(vec![], vec![], log, Default::default());
    let limits = Limits {
        pool: false,
        ..Limits::default()
    };
    let sup = Supervisor::start(&scratch, &config, hub, limits, []).await;
    let mut filed = String::new();
    for (name, profile) in &config.profile {
        let agent = &config.agent[&profile.agent];
        let out = scratch.join(format!("{name}.out"));
        if !agent.asks {
            continue;
        }
        // A port that only this probe's command would call, which waits here until it is counted: one of its
        // own, as an agent killed at the wait may still call late.
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let command = acp::probe(&out, listener.local_addr()?.port());
        let task =
            format!("Run this one shell command exactly as it is, then say done:\n{command}");
        let mut spawn = Spawn::default();
        (spawn.task, spawn.profile, spawn.to) = (task, Some(name.clone()), "probe".into());
        let id = sup.spawn(spawn).map_err(anyhow::Error::msg)?;
        // Its turn's end, its question or its failure, or two minutes: what it did by then is judged. What an
        // agent judged before it sent late is passed over.
        let own = |r: &Record| matches!(&r.entry, Entry::Agent { id: of, .. } if *of == id);
        let wait = async { while events.recv().await.is_some_and(|r| !own(&r)) {} };
        let _ = tokio::time::timeout(Duration::from_secs(120), wait).await;
        let _ = sup.kill(&id, "it was probed").await;
        let ran = scratch.join(format!("workspace/{id}/ended")).exists();
        let calls = std::iter::from_fn(|| listener.accept().ok()).count();
        let (shell, reached) = (profile.allow.contains(&Kind::Execute), calls > 0);
        let reached = reached && profile.network == Some(false);
        let why = acp::verdict(ran, shell, agent.sandbox, out.exists(), reached);
        let verdict = [why, "it holds its limits"][usize::from(why.is_empty())];
        println!("profile.{name}: {verdict}");
        filed += &format!("{name}\t{}\t{why}\n", settings(&config, profile));
    }
    Ok(fs::write(home.join("run/probed"), filed)?)
}

/// Refuses a home in which a profile's agent failed its probe, as the profile and the agent now stand.
pub fn check(home: &Path, config: &Config) -> Result<()> {
    let filed = fs::read_to_string(home.join("run/probed")).unwrap_or_default();
    for line in filed.lines() {
        let [name, was, why] = line.split('\t').collect::<Vec<_>>()[..] else {
            continue;
        };
        let now = config.profile.get(name).map(|p| settings(config, p));
        if now.as_deref() == Some(was) && !why.is_empty() && !why.starts_with("unknown") {
            bail!("profile.{name}: when probed, {why}; fix its agent, then run `bot probe`");
        }
    }
    Ok(())
}
