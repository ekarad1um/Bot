//! Delegation to another machine, by hand: with `BOT_FAR` set to the words that start a command
//! there, such as `ssh -T desk`, a task handed to an agent on the far side completes, and a kill leaves
//! nothing of the agent on either side. `BOT_FAR_THEN` is what the far side's shell runs after the agent,
//! such as `; kill 0`. The far side needs `sh`, `cat`, `pgrep`, `mkdir` and `rm`. Without `BOT_FAR` the
//! tests do nothing.
//! - The scripted agent: `BOT_FAR_AGENT` is where the far side has `faux-acp`.
//!   `BOT_FAR="ssh -T localhost" BOT_FAR_AGENT=/path/to/faux-acp BOT_FAR_THEN="; kill 0" cargo test -p evals
//!   --test far -- --nocapture`
//! - pi, on about four calls of its model: `BOT_FAR_PI` is what starts `pi-acp` there, such as
//!   `GEMINI_API_KEY=$LC_BOT_KEY pi-acp`. pi's key is this side's `GEMINI_API_KEY`, which ssh carries as
//!   `LC_BOT_KEY`, a name sshd takes as it comes, once `-o SendEnv=LC_BOT_KEY` is among `BOT_FAR`'s words.

mod common;

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::*;
use evals::faux_provider::Reply;
use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

/// A command on the far side: its exit status and what it printed.
fn far(words: &[String], command: &str, input: &str) -> (bool, String) {
    let mut child = Command::new(&words[0])
        .args(&words[1..])
        .arg(command)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the far side is reached as BOT_FAR says");
    let mut stdin = child.stdin.take().expect("a pipe");
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let printed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success(), printed)
}

/// How many processes there hold `mark` in their command line. The brackets keep the search from finding
/// its own shell.
fn left(words: &[String], mark: &str) -> usize {
    let (first, rest) = mark.split_at(1);
    let (_, found) = far(words, &format!("pgrep -f '[{first}]{rest}' | wc -l"), "");
    found.trim().parse().expect("a count")
}

/// A home whose default profile's agent is what `agent` starts on the far side. `entry` and `profile` are
/// the rest of its `[agent.far]` and of the profile.
fn home_far(tag: &str, words: &[String], agent: &str, entry: &str, profile: &str) -> Home {
    let root = std::env::temp_dir().join(format!("far-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let home = root.canonicalize().unwrap().join("home");
    daemon::init::create(&home, None).unwrap();
    let mut command: Vec<String> = words.to_vec();
    let then = std::env::var("BOT_FAR_THEN").unwrap_or_default();
    command.push(format!("{agent}{then}"));
    let agent = format!(
        "\n[agent.far]\ncommand = {command:?}\n{entry}\n\n[profile.default]\nagent = \"far\"\n{profile}\n"
    );
    let config = home.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap() + &agent;
    std::fs::write(config, text).unwrap();
    Home(home)
}

/// A home whose agent is `faux-acp` on the far side, playing `script` from a file there.
fn home_faux(tag: &str, words: &[String], agent: &str, script: &Value) -> (Home, String) {
    let there = format!("/tmp/bot-far-{tag}-{}.json", std::process::id());
    let (written, _) = far(words, &format!("cat > {there}"), &script.to_string());
    assert!(written, "the script could not be written on the far side");
    let entry = "asks = true\nsandbox = true";
    let home = home_far(tag, words, &format!("{agent} {there}"), entry, "");
    (home, there)
}

/// Waits until what `count` finds is as `wanted`, for at most `within`, and says what it found last.
fn settles(count: impl Fn() -> usize, wanted: impl Fn(usize) -> bool, within: Duration) -> usize {
    let until = Instant::now() + within;
    loop {
        let now = count();
        if wanted(now) || Instant::now() > until {
            return now;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// As `Client::until`, for an agent that calls a model: a frame may be this long in coming.
async fn patiently(cli: &mut Client, count: usize, wanted: impl Fn(&Value) -> bool) {
    let mut seen = 0;
    while seen < count {
        let message = tokio::time::timeout(Duration::from_secs(90), cli.0.next()).await;
        if let Message::Text(text) = message.expect("a frame in time").unwrap().unwrap() {
            seen += usize::from(wanted(&serde_json::from_str(&text).unwrap()));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_completes_on_the_far_side_and_a_kill_leaves_nothing_there_or_here() {
    let Ok(far_words) = std::env::var("BOT_FAR") else {
        return;
    };
    let words: Vec<String> = far_words.split_whitespace().map(str::to_owned).collect();
    let agent = std::env::var("BOT_FAR_AGENT").expect("BOT_FAR_AGENT: faux-acp on the far side");
    // A task, to its end.
    let said = json!({"turns": [[{"say": "Done on the far side."}]]});
    let (home, script) = home_faux("done", &words, &agent, &said);
    let replies = vec![
        Reply::tool("c1", "spawn", json!({"task": "Say that it is done."})),
        Reply::text("On it."),
        Reply::text("It is done."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Have it done over there.").await;
    cli.until(2, |f| f["type"] == "done").await;
    let result = text_of(provider.requests()[2].messages.last().unwrap());
    assert!(result.contains("Done on the far side."), "{result}");
    // Its session stays for a word more, until it is stopped.
    cli.command("/stop").await;
    let gone = settles(
        || left(&words, &script),
        |n| n == 0,
        Duration::from_secs(12),
    );
    assert_eq!(gone, 0);
    far(&words, &format!("rm -f {script}"), "");

    // An agent with a command of its own still running, killed.
    let mark = format!("far-mark-{}", std::process::id());
    let run = format!("sleep 600; : {mark}");
    let working = json!({"turns": [[{"run": run}, {"say": "Working."}, "hang"]]});
    let (home, script) = home_faux("kill", &words, &agent, &working);
    let replies = vec![
        Reply::tool("c1", "spawn", json!({"task": "Work on it."})),
        Reply::text("On it."),
    ];
    let (addr, _provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Have it work over there.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let running = settles(|| left(&words, &mark), |n| n == 1, Duration::from_secs(10));
    assert_eq!(running, 1, "its command runs on the far side");
    let answer = cli.command("/kill a1").await;
    println!("far: /kill a1 answered {answer:?}");
    // The supervisor cancels, then ends the group, then kills it after five seconds.
    let (agents, commands) = (
        settles(
            || left(&words, &script),
            |n| n == 0,
            Duration::from_secs(12),
        ),
        settles(|| left(&words, &mark), |n| n == 0, Duration::from_secs(3)),
    );
    let here = Command::new("pgrep").args(["-f", &script]).output();
    let here = here.map_or(0, |o| String::from_utf8_lossy(&o.stdout).lines().count());
    println!("far: left there, the agent {agents} and its command {commands}; left here {here}");
    // What was left is cleared away before the verdict, a command's own children first.
    let clear = "for p in $(pgrep -f '[f]ar-mark-'); do pkill -P $p; kill $p; done";
    far(&words, &format!("{clear}; rm -f {script}"), "");
    assert_eq!((agents, commands, here), (0, 0, 0));
}

/// pi on the far side works in the directory this side names, and a kill leaves nothing of it there or here.
#[tokio::test(flavor = "multi_thread")]
async fn pi_on_the_far_side_works_where_it_is_told_and_a_kill_leaves_nothing_there_or_here() {
    let (Ok(far_words), Ok(pi)) = (std::env::var("BOT_FAR"), std::env::var("BOT_FAR_PI")) else {
        return;
    };
    let words: Vec<String> = far_words.split_whitespace().map(str::to_owned).collect();
    let pid = std::process::id();
    // What is pi's over there: the shell that starts it, known by a word in its command, its adapter and pi.
    let ours = format!("bot-far-pi-{pid}");
    let found = format!(
        "{{ pgrep -f '[b]ot-far-pi-{pid}'; pgrep -f '[p]i-acp'; pgrep -x pi; }} | sort -u | wc -l"
    );
    let there = || far(&words, &found, "").1.parse::<usize>().expect("a count");
    let before = there();
    let entry = "env = { LC_BOT_KEY = \"env:GEMINI_API_KEY\" }\nasks = false\nsandbox = false";
    let home_pi = |tag: &str| {
        let agent = format!(": {ours}; {pi}");
        let home = home_far(tag, &words, &agent, entry, "accept_risk = true");
        let dir = home.0.join("workspace/a1").display().to_string();
        // Where the far side does not show this home, as a mount would, the first agent's directory is made
        // there in its place.
        let mounted = far(&words, &format!("test -d '{}'", home.0.display()), "").0;
        assert!(mounted || far(&words, &format!("mkdir -p '{dir}'"), "").0);
        (home, dir, mounted)
    };
    // What the test made over there goes again: only directories, and only empty ones.
    let unmake = |dir: &str, mounted: bool| {
        if !mounted {
            far(&words, &format!("rmdir -p '{dir}' 2>/dev/null"), "");
        }
    };

    // A task, to its end, in the directory it was told.
    let (home, dir, mounted) = home_pi("pi-done");
    let task = "Run the shell command `pwd` with your bash tool and report exactly what it prints. Do \
                nothing else.";
    let replies = vec![
        Reply::tool("c1", "spawn", json!({"task": task})),
        Reply::text("On it."),
        Reply::text("It is there."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    let asked = Instant::now();
    cli.say("i1", "Have it say where it works.").await;
    patiently(&mut cli, 2, |f| f["type"] == "done").await;
    let result = text_of(provider.requests()[2].messages.last().unwrap());
    println!("far: pi answered after {:?}: {result:?}", asked.elapsed());
    cli.command("/stop").await;
    let agents = settles(there, |n| n == before, Duration::from_secs(12));
    unmake(&dir, mounted);
    assert!(result.contains(&dir), "{result}");
    assert_eq!(agents, before, "its session is closed");

    // pi with a command of its own still running, killed.
    let (home, dir, mounted) = home_pi("pi-kill");
    let mark = format!("600.{pid}");
    let task = format!("Run the shell command `sleep {mark}` with your bash tool, then say done.");
    let replies = vec![
        Reply::tool("c1", "spawn", json!({"task": task})),
        Reply::text("On it."),
    ];
    let (addr, _provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Have it wait over there.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let running = settles(|| left(&words, &mark), |n| n > 0, Duration::from_secs(60));
    let answer = cli.command("/kill a1").await;
    println!("far: {running} of its command ran; /kill a1 answered {answer:?}");
    let (agents, commands) = (
        settles(there, |n| n == before, Duration::from_secs(12)),
        settles(|| left(&words, &mark), |n| n == 0, Duration::from_secs(3)),
    );
    let here = Command::new("pgrep").args(["-f", &ours]).output();
    let here = here.map_or(0, |o| String::from_utf8_lossy(&o.stdout).lines().count());
    println!(
        "far: left there, of pi {} and of its command {commands}; left here {here}",
        agents - before.min(agents)
    );
    // What was left and is known to be this test's is cleared away before the verdict.
    far(
        &words,
        &format!("pkill -f '[6]00.{pid}'; pkill -f '[b]ot-far-pi-{pid}'"),
        "",
    );
    unmake(&dir, mounted);
    assert!(running > 0, "its command ran on the far side");
    assert_eq!((agents, commands, here), (before, 0, 0));
}
