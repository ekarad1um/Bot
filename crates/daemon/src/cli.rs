//! Command-line dispatch for `bot init`, `bot serve`, `bot probe` and `bot chat`.

use std::process::ExitCode;

use anyhow::{Context, Result, bail, ensure};

use crate::chat::{self, Mode};
use crate::{home, init, probe, serve};

const USAGE: &str = "usage: bot <command>

  init [--agent pi|claude|codex|goose|opencode]   create the home ($BOT_HOME, default ~/.bot)
  serve                                           run the daemon
  probe                                           check that each profile's agent holds its limits
  chat [-m TEXT] [--observe [--frames]]           talk to the daemon, or print every frame as JSON
";

/// Runs one command and returns the process exit code.
pub fn run(args: Vec<String>) -> ExitCode {
    let result = match args.first().map(String::as_str) {
        Some("init") => parse_init(&args[1..]).and_then(init_home),
        Some(command @ ("serve" | "probe")) => serve(command, &args[1..]),
        Some("chat") => parse_chat(&args[1..]).and_then(chat),
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("-V" | "--version") => {
            println!("bot {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    result.unwrap_or_else(|error| {
        eprintln!("bot: {error:#}");
        ExitCode::FAILURE
    })
}

/// The config of the agent asked for, checked before anything is written.
fn parse_init(args: &[String]) -> Result<Option<&'static str>> {
    match args {
        [] => Ok(None),
        [flag, name] if flag == "--agent" => init::agent(name).map(Some),
        _ => bail!("usage: bot init [--agent pi|claude|codex|goose|opencode]"),
    }
}

fn init_home(agent: Option<&str>) -> Result<ExitCode> {
    let home = home::dir()?;
    init::create(&home, agent)?;
    println!("created {}", home.display());
    println!("set the keys its config names with `env:`, then run `bot serve`");
    Ok(ExitCode::SUCCESS)
}

fn serve(command: &str, args: &[String]) -> Result<ExitCode> {
    ensure!(args.is_empty(), "usage: bot {command}");
    let home = home::dir()?;
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    let runtime = builder.worker_threads(2).enable_all().build();
    let runtime = runtime.context("starting the runtime")?;
    match command {
        "probe" => runtime.block_on(probe::probe(&home))?,
        _ => match runtime.block_on(serve::serve(&home))? {
            // The home stays locked until the process is replaced: the run's tasks still write as it ends.
            serve::Ended::Applied(_held) => serve::again(&home, runtime)?,
            serve::Ended::Stopped => {}
        },
    }
    Ok(ExitCode::SUCCESS)
}

fn parse_chat(args: &[String]) -> Result<Mode> {
    match args {
        [] => Ok(Mode::Lines),
        [flag] if flag == "--observe" => Ok(Mode::Observe),
        [a, b] if a == "--observe" && b == "--frames" => Ok(Mode::Frames),
        [flag, text] if flag == "-m" => Ok(Mode::Once(text.clone())),
        _ => bail!("usage: bot chat [-m TEXT] [--observe [--frames]]"),
    }
}

fn chat(mode: Mode) -> Result<ExitCode> {
    let home = home::dir()?;
    let mut builder = tokio::runtime::Builder::new_current_thread();
    let runtime = builder.enable_all().build();
    let runtime = runtime.context("starting the runtime")?;
    runtime.block_on(chat::chat(&home, mode))
}
