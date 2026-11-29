//! Agent processes: the whole group ends, children included, the environment is only what was given, and a
//! dropped process takes its group with it. Groups are counted with `ps`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use acp::{Launch, Process};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("acp-process-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The processes left in a group, zombies included.
fn members(group: i32) -> usize {
    let out = std::process::Command::new("ps")
        .args(["-A", "-o", "pgid="])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.trim().parse() == Ok(group))
        .count()
}

/// Waits until the group has `n` members, or fails after 5 s.
async fn until_members(group: i32, n: impl Fn(usize) -> bool) {
    let started = Instant::now();
    while !n(members(group)) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "group {group}: {} members",
            members(group)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn start(name: &str, script: &str, env: &[(String, String)]) -> (Process, PathBuf) {
    let dir = scratch(name);
    let stderr = dir.join("stderr");
    let command = ["sh".to_owned(), "-c".to_owned(), script.to_owned()];
    let launch = Launch {
        command: &command,
        cwd: &dir,
        env,
        stderr: &stderr,
    };
    let (process, _rpc, _incoming) = acp::spawn(&launch).expect("sh starts");
    (process, stderr)
}

fn path() -> Vec<(String, String)> {
    vec![("PATH".to_owned(), std::env::var("PATH").unwrap())]
}

#[tokio::test]
async fn stop_ends_the_group_even_when_it_ignores_sigterm() {
    let (mut process, _) = start("deaf", "trap '' TERM; sleep 30 & sleep 30 & wait", &path());
    let group = process.id();
    until_members(group, |n| n == 3).await;
    let started = Instant::now();
    let grace = Duration::from_millis(300);
    process.stop(grace).await.unwrap();
    assert!(
        started.elapsed() >= grace,
        "only SIGKILL ends it, after the grace"
    );
    until_members(group, |n| n == 0).await;
}

#[tokio::test]
async fn a_group_that_obeys_sigterm_stops_at_once() {
    let (mut process, _) = start("obedient", "sleep 30 & sleep 30 & wait", &path());
    let group = process.id();
    until_members(group, |n| n == 3).await;
    let started = Instant::now();
    process.stop(Duration::from_secs(5)).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    until_members(group, |n| n == 0).await;
}

#[tokio::test]
async fn children_left_after_their_agent_exits_are_stopped_too() {
    let (mut process, _) = start(
        "orphans",
        "trap '' TERM; sleep 30 & sleep 30 & exit 0",
        &path(),
    );
    let group = process.id();
    assert!(process.wait().await.unwrap().success());
    until_members(group, |n| n == 2).await;
    process.stop(Duration::from_millis(100)).await.unwrap();
    until_members(group, |n| n == 0).await;
}

#[tokio::test]
async fn the_environment_holds_only_what_it_is_given() {
    let mut env = path();
    env.push(("GIVEN".to_owned(), "yes".to_owned()));
    let (mut process, stderr) = start("env", "env >&2", &env);
    assert!(process.wait().await.unwrap().success());
    let seen = std::fs::read_to_string(stderr).unwrap();
    assert!(seen.lines().any(|l| l == "GIVEN=yes"), "{seen}");
    assert!(!seen.lines().any(|l| l.starts_with("HOME=")), "{seen}");
}

#[tokio::test]
async fn a_dropped_process_takes_its_group_with_it() {
    let (process, _) = start("dropped", "sleep 30 & sleep 30 & wait", &path());
    let group = process.id();
    until_members(group, |n| n == 3).await;
    drop(process);
    until_members(group, |n| n == 0).await;
}

#[test]
fn an_empty_command_is_refused() {
    let dir = scratch("empty");
    let launch = Launch {
        command: &[],
        cwd: &dir,
        env: &[],
        stderr: &dir.join("stderr"),
    };
    assert!(acp::spawn(&launch).is_err());
}
