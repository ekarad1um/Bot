//! `evals DIR [--arm faux|main] [--agent none|faux|NAME] [--model M] [--effort E] [--medium speech|mail]
//! [--trials N] [--core-trials N] [--out FILE] [--keep] [--no-note] [--max-calls N] [--trace FILE]
//! [--quiet SECS]`: runs every scenario in DIR, appends each trial to the results file (`--out`, by default
//! `results.jsonl` beside DIR), and prints the pass rates, the routes, how replies kept to the medium, and the
//! latency. `--keep` keeps the home of every trial, not only of those that failed. `--no-note` takes `note` from
//! the main agent, to measure the dream alone. `--max-calls` refuses each trial's model calls past N, to bound
//! what a run on a key spends. `--trace` writes each call's prompt, in the parts a cache could reuse, and its
//! usage; `--quiet` sets the idle time before a checkpoint, which a step's `gap` of 15 minutes or more waits out.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use evals::runner::{self, Agents, Arm, Setup, Trial};
use evals::scenario::Scenario;

const USAGE: &str = "usage: evals DIR [--arm faux|main] [--agent none|faux|NAME] [--model M] [--effort E] \
                     [--medium speech|mail] [--trials N] [--core-trials N] [--out FILE] [--keep] [--no-note] \
                     [--max-calls N] [--trace FILE] [--quiet SECS]";

struct Args {
    dir: PathBuf,
    setup: Setup,
    trials: u32,
    core_trials: u32,
    out: PathBuf,
}

fn main() -> ExitCode {
    match parse(std::env::args().skip(1).collect()).and_then(run) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("evals: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn parse(args: Vec<String>) -> Result<Args> {
    let mut parsed = Args {
        dir: PathBuf::new(),
        setup: Setup {
            arm: Arm::Faux,
            agents: Agents::None,
            overrides: runner::Overrides::default(),
            medium: None,
            keep: false,
            note: true,
            max_calls: None,
            trace: None,
            quiet: None,
        },
        trials: 1,
        core_trials: 3,
        out: PathBuf::new(),
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--arm" => {
                parsed.setup.arm = match value()?.as_str() {
                    "faux" => Arm::Faux,
                    "main" => Arm::Main,
                    other => bail!("--arm is faux or main, not {other}"),
                };
            }
            "--agent" => {
                parsed.setup.agents = match value()?.as_str() {
                    "none" => Agents::None,
                    // Built with this binary, as a sibling.
                    "faux" => Agents::Faux(std::env::current_exe()?.with_file_name("faux-acp")),
                    name => Agents::Named(name.to_owned()),
                };
            }
            "--model" => parsed.setup.overrides.model = Some(value()?),
            "--effort" => parsed.setup.overrides.effort = Some(value()?),
            "--medium" => {
                let medium = value()?;
                if !["speech", "mail"].contains(&medium.as_str()) {
                    bail!("--medium is speech or mail, not {medium}");
                }
                parsed.setup.medium = Some(medium);
            }
            "--trials" => parsed.trials = value()?.parse()?,
            "--core-trials" => parsed.core_trials = value()?.parse()?,
            "--out" => parsed.out = value()?.into(),
            "--keep" => parsed.setup.keep = true,
            "--no-note" => parsed.setup.note = false,
            "--max-calls" => parsed.setup.max_calls = Some(value()?.parse()?),
            "--trace" => parsed.setup.trace = Some(value()?.into()),
            "--quiet" => parsed.setup.quiet = Some(Duration::from_secs(value()?.parse()?)),
            dir if !dir.starts_with('-') && parsed.dir.as_os_str().is_empty() => {
                parsed.dir = dir.into()
            }
            other => bail!("unknown argument {other}; {USAGE}"),
        }
    }
    if parsed.dir.as_os_str().is_empty() {
        bail!("{USAGE}");
    }
    if parsed.out.as_os_str().is_empty() {
        // Canonical first: `.` and `..` have no parent to write beside.
        let dir = std::fs::canonicalize(&parsed.dir)
            .with_context(|| format!("reading {}", parsed.dir.display()))?;
        parsed.out = dir.parent().unwrap_or(&dir).join("results.jsonl");
    }
    if let Agents::Faux(path) = &parsed.setup.agents
        && !path.exists()
    {
        bail!(
            "{} is missing; `cargo build -p evals` builds it",
            path.display()
        );
    }
    Ok(parsed)
}

/// Runs the suite; true when 90% of the scenarios passed their first trial and every core trial passed.
fn run(args: Args) -> Result<bool> {
    let suite = args
        .dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let scenarios = Scenario::load_dir(&args.dir)?;
    let scratch = std::env::temp_dir().join(format!("bot-evals-{}", std::process::id()));
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&args.out)
        .with_context(|| format!("opening {}", args.out.display()))?;
    let mut trials: Vec<Trial> = Vec::new();
    for scenario in &scenarios {
        if args.setup.arm == Arm::Faux && scenario.turn.iter().all(|t| t.reply.is_empty()) {
            continue;
        }
        let count = if scenario.core {
            args.core_trials
        } else {
            args.trials
        };
        for n in 0..count {
            // A runtime per trial: dropping it ends the trial's agents, whose sessions it runs.
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            let trial = runtime.block_on(runner::trial(&suite, scenario, &args.setup, n, &scratch));
            runtime.shutdown_timeout(Duration::from_secs(1));
            let trial = trial?;
            let first: Vec<String> = trial
                .turns
                .iter()
                .map(|t| t.first_text_ms.map_or("-".into(), |ms| ms.to_string()))
                .collect();
            let why = trial.turns.iter().find_map(|t| t.why.clone());
            let why = why.or_else(|| trial.misrouted.clone()).unwrap_or_default();
            let off = trial.turns.iter().find_map(|t| t.off_medium.clone());
            let why = match off {
                Some(off) => format!("{why} [{off}]"),
                None => why,
            };
            println!(
                "{} {:<28} #{n} first text {} ms  {why}",
                match (trial.success, trial.decided) {
                    (true, _) => "pass",
                    (false, true) => "fail",
                    (false, false) => "FAIL",
                },
                scenario.name,
                first.join("/")
            );
            writeln!(out, "{}", serde_json::to_string(&trial)?)?;
            trials.push(trial);
        }
    }
    let _ = std::fs::remove_dir(&scratch);
    Ok(summary(&trials))
}

fn summary(trials: &[Trial]) -> bool {
    let firsts: Vec<&Trial> = trials.iter().filter(|t| t.trial == 0).collect();
    let passed = firsts.iter().filter(|t| t.success).count();
    let decided = firsts.iter().filter(|t| t.decided).count();
    let core: Vec<&Trial> = trials.iter().filter(|t| t.core).collect();
    let core_ok = core.iter().all(|t| t.success);
    let owner = || {
        trials
            .iter()
            .flat_map(|t| &t.turns)
            .filter(|t| t.cause == "owner")
    };
    let mut text: Vec<u64> = owner().filter_map(|t| t.first_text_ms).collect();
    let mut direct: Vec<u64> = owner()
        .filter(|t| t.calls.is_empty())
        .filter_map(|t| t.first_text_ms)
        .collect();
    let spent = |count: fn(&llm::Usage) -> u32| -> u64 {
        trials.iter().map(|t| u64::from(count(&t.spent))).sum()
    };
    let (prompt, cached) = (spent(|u| u.input + u.cache_read), spent(|u| u.cache_read));
    let output = spent(|u| u.output);
    let requests: u32 = trials.iter().map(|t| t.requests).sum();
    let share = |n: usize| 100.0 * n as f64 / firsts.len().max(1) as f64;
    println!(
        "\n{passed}/{} scenarios passed their first trial ({:.0}%); {decided} made the right calls ({:.0}%); \
         core trials {}/{} passed",
        firsts.len(),
        share(passed),
        share(decided),
        core.iter().filter(|t| t.success).count(),
        core.len()
    );
    let misrouted = trials.iter().filter(|t| t.misrouted.is_some()).count();
    println!(
        "routes right in {}/{} trials",
        trials.len() - misrouted,
        trials.len()
    );
    let medium = trials.first().map_or("chat", |t| t.medium.as_str());
    if medium != "chat" {
        let replies = trials
            .iter()
            .flat_map(|t| &t.turns)
            .filter(|t| !t.answer.trim().is_empty());
        let (judged, off) = replies.fold((0, 0), |(n, off), t| {
            (n + 1, off + usize::from(t.off_medium.is_some()))
        });
        let kept = 100.0 * (judged - off) as f64 / judged.max(1) as f64;
        println!(
            "{} of {judged} replies were written for {medium} ({kept:.0}%)",
            judged - off
        );
    }
    println!(
        "first visible text p50 {} ms over {} owner turns; {} ms over the {} without tools; {prompt} prompt \
         tokens ({:.0}% read from cache) and {output} output over {requests} model calls",
        median(&mut text),
        text.len(),
        median(&mut direct),
        direct.len(),
        100.0 * cached as f64 / prompt.max(1) as f64
    );
    passed * 10 >= firsts.len() * 9 && core_ok
}

fn median(values: &mut [u64]) -> u64 {
    values.sort_unstable();
    values.get(values.len() / 2).copied().unwrap_or_default()
}
