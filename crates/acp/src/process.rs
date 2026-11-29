//! An agent process: started as the leader of its own process group, with only the environment
//! it is given and its stderr in a file, and stopped by signalling the whole group.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use crate::rpc::{Incoming, Rpc};

/// How often a stop checks whether the group has emptied.
const POLL: Duration = Duration::from_millis(20);

/// How to start an agent.
pub struct Launch<'a> {
    /// Program and arguments.
    pub command: &'a [String],
    /// Its working directory.
    pub cwd: &'a Path,
    /// Its whole environment: nothing is inherited.
    pub env: &'a [(String, String)],
    /// The file its stderr goes to.
    pub stderr: &'a Path,
}

/// A running agent and its process group.
pub struct Process {
    child: Child,
    group: Pid,
    stopped: bool,
}

/// Starts an agent and connects to its stdio.
pub fn spawn(launch: &Launch<'_>) -> io::Result<(Process, Rpc, mpsc::Receiver<Incoming>)> {
    let Some((program, args)) = launch.command.split_first() else {
        return Err(io::Error::new(ErrorKind::InvalidInput, "an empty command"));
    };
    let mut child = Command::new(program)
        .args(args)
        .current_dir(launch.cwd)
        .env_clear()
        .envs(launch.env.iter().map(|(name, value)| (name, value)))
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(File::create(launch.stderr)?)
        .spawn()?;
    let id = child
        .id()
        .expect("a child that has not been waited on has an id");
    let group = Pid::from_raw(i32::try_from(id).expect("process ids fit in a pid_t"));
    let stdin = child.stdin.take().expect("stdin is piped");
    let stdout = child.stdout.take().expect("stdout is piped");
    let (rpc, incoming) = Rpc::start(stdout, stdin);
    let process = Process {
        child,
        group,
        stopped: false,
    };
    Ok((process, rpc, incoming))
}

impl Process {
    /// Its process id, which is also its group's.
    pub fn id(&self) -> i32 {
        self.group.as_raw()
    }

    /// Waits for the agent itself to exit. Its children may outlive it: [`Process::stop`] ends them.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }

    /// SIGTERM to the whole group, then SIGKILL to whatever is left of it when `grace` is up.
    pub async fn stop(&mut self, grace: Duration) -> io::Result<ExitStatus> {
        let deadline = tokio::time::Instant::now() + grace;
        // An empty group's id can be reused, so an empty group gets no signal.
        if self.alive() {
            let _ = killpg(self.group, Signal::SIGTERM);
        }
        let exited = tokio::time::timeout_at(deadline, self.child.wait()).await;
        // The agent can exit before its children finish; they get what is left of the grace.
        while exited.is_ok() && self.alive() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(POLL).await;
        }
        if self.alive() {
            let _ = killpg(self.group, Signal::SIGKILL);
        }
        self.stopped = true;
        match exited {
            Ok(status) => status,
            Err(_) => self.child.wait().await,
        }
    }

    /// Whether any process of the group is left.
    fn alive(&self) -> bool {
        killpg(self.group, None).is_ok()
    }
}

/// Kills what is left of a group that an earlier run of the daemon started, and says whether anything was.
/// The caller must know the group is still that run's: an id is reused once its group is empty.
pub fn reap(group: i32) -> bool {
    let group = Pid::from_raw(group);
    group.as_raw() > 1 && killpg(group, None).is_ok() && killpg(group, Signal::SIGKILL).is_ok()
}

impl Drop for Process {
    /// A process dropped before it was stopped takes what is left of its group with it.
    fn drop(&mut self) {
        if !self.stopped && self.alive() {
            let _ = killpg(self.group, Signal::SIGKILL);
        }
    }
}
