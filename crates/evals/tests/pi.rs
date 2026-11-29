//! The supervisor on real pi through `pi-acp`: asking by ending the turn, a queued message, a kill mid-command, and
//! a cold and a pooled session's first report. They need `pi-acp` on PATH and `GEMINI_API_KEY`; run them as an
//! unprivileged user, one at a time: `cargo test -p evals --test pi -- --ignored --test-threads 1 --nocapture`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use daemon::hub::{Hub, Signal};
use daemon::log::{Entry, Event, Log, Record};
use daemon::supervisor::{Limits, Spawn, Supervisor};
use serde_json::Value;
use tokio::sync::mpsc;

/// A pi turn calls a real model, so an event gets this long.
const WAIT: Duration = Duration::from_secs(90);

struct Rig {
    root: PathBuf,
    home: PathBuf,
    sup: Arc<Supervisor>,
    inbox: mpsc::Receiver<Record>,
    _signals: mpsc::Receiver<Signal>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// A home with pi as `bot init --agent pi` configures it, and its supervisor.
async fn rig(tag: &str, pool: bool) -> Rig {
    let root = std::env::temp_dir().join(format!("pi-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let home = root.join("home");
    daemon::init::create(&home, Some(daemon::init::agent("pi").unwrap())).unwrap();
    let config = daemon::config::load(&home).unwrap();
    let (log, records) = Log::open(&home).unwrap();
    let (hub, inbox, signals) = Hub::new(Vec::new(), Vec::new(), log, Default::default());
    let limits = Limits {
        pool,
        ..Limits::default()
    };
    let sup = Supervisor::start(&home, &config, hub, limits, records).await;
    Rig {
        root,
        home,
        sup,
        inbox,
        _signals: signals,
    }
}

impl Rig {
    fn spawn(&self, task: &str) -> Result<String, String> {
        self.sup.spawn(Spawn {
            task: task.into(),
            done_when: None,
            profile: None,
            title: None,
            to: "cli".into(),
            context: String::new(),
            files: Vec::new(),
            private: false,
        })
    }

    /// The next event that wakes the main loop.
    async fn next(&mut self) -> (String, Event) {
        let record = tokio::time::timeout(WAIT, self.inbox.recv())
            .await
            .expect("an agent event in time")
            .expect("the inbox is open");
        match record.entry {
            Entry::Agent { id, event, .. } => (id, event),
            entry => panic!("not an agent event: {entry:?}"),
        }
    }

    /// Waits until `ps` on `id` shows what `wanted` looks for.
    async fn until(&self, id: &str, wanted: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let ps = self.sup.ps(Some(id), true).unwrap_or_default();
            if wanted(&ps) {
                return ps;
            }
            assert!(Instant::now() < deadline, "ps never showed it: {ps}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The lines of agent `id`'s transcript.
    fn transcript(&self, id: &str) -> Vec<Value> {
        let path = self.home.join(format!("log/agents/{id}.jsonl"));
        let text = std::fs::read_to_string(path).unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// How long after `since` agent `id` sent its first update after its first prompt, and its first that
    /// shows work: words, thoughts, a tool call or a plan. pi-acp's first is a bare `session_info_update`.
    async fn first_updates(&self, id: &str, since: Instant) -> (Duration, Duration) {
        let deadline = Instant::now() + WAIT;
        let mut any = None;
        loop {
            let lines = self.transcript(id);
            // The transcript writes a prompt as `{"out": {"prompt": …}}`, and what comes in as it arrived.
            let prompt = lines.iter().position(|l| l["out"].get("prompt").is_some());
            let updates: Vec<&Value> = prompt.map_or(Vec::new(), |at| {
                lines[at..]
                    .iter()
                    .filter(|l| l["in"]["method"] == "session/update")
                    .collect()
            });
            if !updates.is_empty() {
                any.get_or_insert_with(|| since.elapsed());
            }
            let work = [
                "agent_message_chunk",
                "agent_thought_chunk",
                "tool_call",
                "plan",
            ];
            let kind = |l: &&Value| l["in"]["params"]["update"]["sessionUpdate"].clone();
            if updates.iter().any(|l| work.iter().any(|w| kind(l) == *w)) {
                return (any.expect("set above"), since.elapsed());
            }
            assert!(Instant::now() < deadline, "no update after the prompt");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Processes whose working directory is under this rig: pi-acp, pi, and what pi runs.
    fn processes(&self) -> usize {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return 0;
        };
        entries
            .filter_map(|entry| std::fs::read_link(entry.ok()?.path().join("cwd")).ok())
            .filter(|cwd| cwd.starts_with(&self.root))
            .count()
    }
}

fn ended(event: &Event) -> &str {
    match event {
        Event::Ended { text, .. } => text,
        other => panic!("not a result: {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs pi-acp and GEMINI_API_KEY"]
async fn pi_asks_by_ending_its_turn_and_takes_the_answer_as_its_next_prompt() {
    let mut rig = rig("ask", false).await;
    let task = "I want the population of Springfield. Many places have that name, so before anything else, ask \
                me which one I mean by ending your turn with that question. Use no tools.";
    assert_eq!(rig.spawn(task).as_deref(), Ok("a1"));
    let (_, asked) = rig.next().await;
    let question = ended(&asked);
    println!("asked: {question}");
    assert!(question.contains('?'), "{question}");
    let answer = "Springfield, Illinois. Answer from what you know; use no tools.";
    assert_eq!(rig.sup.message("a1", answer.into()).await, Ok("sent"));
    let (_, done) = rig.next().await;
    let result = ended(&done);
    println!("result: {result}");
    assert!(result.chars().any(|c| c.is_ascii_digit()), "{result}");
}

#[tokio::test]
#[ignore = "needs pi-acp and GEMINI_API_KEY"]
async fn a_message_to_pi_mid_turn_waits_for_its_next_turn() {
    let mut rig = rig("queue", false).await;
    let task = "Run the shell command `sleep 8; echo first-done` with your bash tool, then report its output. \
                Do nothing else.";
    rig.spawn(task).unwrap();
    let ps = rig.until("a1", |ps| ps.contains("\ntool: ")).await;
    println!("{ps}");
    let more = "When that is done, run `echo second-done` and report its output too.";
    assert_eq!(rig.sup.message("a1", more.into()).await, Ok("queued"));
    let (_, first) = rig.next().await;
    let text = ended(&first);
    println!("first: {text}");
    assert!(text.contains("first-done"), "{text}");
    assert!(
        text.ends_with("It is now working on the messages that waited for this turn to end."),
        "{text}"
    );
    let (_, second) = rig.next().await;
    let text = ended(&second);
    println!("second: {text}");
    assert!(text.contains("second-done"), "{text}");
}

#[tokio::test]
#[ignore = "needs pi-acp and GEMINI_API_KEY"]
async fn killing_pi_mid_command_leaves_no_process() {
    let rig = rig("kill", false).await;
    rig.spawn("Run the shell command `sleep 120` with your bash tool, then say done.")
        .unwrap();
    rig.until("a1", |ps| ps.contains("(running)")).await;
    let running = rig.processes();
    println!("{running} processes under the rig before the kill");
    assert!(running >= 3, "pi-acp, pi and the sleep: {running}");
    let start = Instant::now();
    assert_eq!(
        rig.sup.kill("a1", "not needed").await,
        Ok("Stopping a1.".into())
    );
    rig.until("a1", |ps| ps.contains(" closed ")).await;
    println!("closed after {:?}", start.elapsed());
    assert_eq!(rig.processes(), 0);
}

#[tokio::test]
#[ignore = "needs pi-acp and GEMINI_API_KEY"]
async fn pi_first_reports_within_6_s_cold_and_3_s_pooled() {
    for (tag, pool, limit) in [("cold", false, 6), ("pooled", true, 3)] {
        let mut rig = rig(tag, pool).await;
        if pool {
            // The pooled session is ready once pi's banner, which follows `session/new`, is in its transcript.
            let deadline = Instant::now() + WAIT;
            while rig.transcript("a1").is_empty() {
                assert!(Instant::now() < deadline, "the pool never opened");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let start = Instant::now();
        assert_eq!(
            rig.spawn("Say hello in one word. Use no tools.").as_deref(),
            Ok("a1")
        );
        let spawned = start.elapsed();
        let (first, work) = rig.first_updates("a1", start).await;
        let (_, done) = rig.next().await;
        println!(
            "{tag}: spawn returned in {spawned:?}; the first update came after {first:?}, the first showing work \
             after {work:?}, the result after {:?}: {}",
            start.elapsed(),
            ended(&done)
        );
        assert!(spawned < Duration::from_millis(50), "{spawned:?}");
        assert!(work < Duration::from_secs(limit), "{work:?}");
    }
}
