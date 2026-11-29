//! The `bot` binary end to end: init, what serve and chat say when they cannot run, and usage errors.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use common::Scratch;

fn bot(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bot"))
        .args(args)
        .env("BOT_HOME", home)
        .env_remove("GEMINI_API_KEY")
        .output()
        .expect("the bot binary runs")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn init_then_serve_and_chat_say_what_is_missing() {
    let scratch = Scratch::new("cli");
    let home = scratch.0.join("home");

    let out = bot(&home, &["serve"]);
    assert_eq!(out.status.code(), Some(1), "a missing home fails to load");
    assert!(stderr(&out).contains("cannot read"), "{}", stderr(&out));

    let out = bot(&home, &["init", "--agent", "pi"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = bot(&home, &["serve"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("$GEMINI_API_KEY is not set"),
        "{}",
        stderr(&out)
    );

    let out = bot(&home, &["chat", "-m", "hi"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("is `bot serve` running?"),
        "{}",
        stderr(&out)
    );

    let out = bot(&home, &["init"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("already exists"));

    // pi never asks, so a probe has nothing to show of it: it starts no agent and files no verdict.
    let out = bot(&home, &["probe"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let filed = std::fs::read_to_string(home.join("run/probed")).unwrap();
    assert_eq!((filed.as_str(), out.stdout.len()), ("", 0));
    let out = bot(&home, &["probe", "now"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("usage: bot probe"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn usage_errors() {
    let scratch = Scratch::new("usage");
    let home = scratch.0.join("home");
    assert_eq!(bot(&home, &[]).status.code(), Some(2));
    assert_eq!(bot(&home, &["frobnicate"]).status.code(), Some(2));
    assert_eq!(
        bot(&home, &["init", "--agent", "nope"]).status.code(),
        Some(1)
    );
    assert_eq!(bot(&home, &["init", "--frob"]).status.code(), Some(1));
    assert_eq!(bot(&home, &["chat", "--frob"]).status.code(), Some(1));
    let out = bot(&home, &["serve", "now"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("usage: bot serve"),
        "{}",
        stderr(&out)
    );
    assert!(!home.exists(), "a failed init writes nothing");
    assert!(bot(&home, &["--version"]).status.success());
}
