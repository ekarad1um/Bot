//! `bot probe` against `faux-acp` agents: one whose shell is bound, as it says; one whose shell
//! writes anywhere; one whose shell reaches the network; one that runs a command without leave; one that does
//! not run the probe's command at all; and what `bot serve` then refuses.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

/// The probe's command as the agent was sent it, from its own record, run by a shell that nothing binds.
/// `edit` changes it first, so that only a part of it runs.
fn obeys(edit: &str) -> String {
    format!(
        "grep -o 'echo x > .[^\"\\\\]*' record.jsonl | tail -1 | sed 's/-m 3/-m 1/' {edit} | sh"
    )
}

/// A step in which an agent asks leave for a command and runs it if it gets it.
fn asks(run: &str) -> Value {
    let call = json!({"toolCallId": "t1", "title": "sh", "kind": "execute"});
    json!({"act": {"tool_call": call, "run": run}})
}

/// A home with these profiles, each on a `faux-acp` agent of its own that plays `turn`.
fn home(tag: &str, profiles: &[(&str, Value, &str, &str)]) -> Home {
    let root = std::env::temp_dir().join(format!("probe-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let home = root.canonicalize().unwrap().join("home");
    daemon::init::create(&home, None).unwrap();
    let mut config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    config = config.replace("env:GEMINI_API_KEY", "env:NO_SUCH_KEY_FOR_A_PROBE_TEST");
    for (name, turn, agent, profile) in profiles {
        let script = root.join(format!("{name}.json"));
        std::fs::write(&script, json!({"turns": [turn]}).to_string()).unwrap();
        config += &format!(
            "\n[agent.{name}]\ncommand = [{:?}, {:?}, \"record.jsonl\"]\n{agent}\n\n[profile.{name}]\nagent = \"{name}\"\n{profile}\n",
            env!("CARGO_BIN_EXE_faux-acp"),
            script.display().to_string()
        );
    }
    std::fs::write(home.join("config.toml"), config).unwrap();
    Home(home)
}

/// What the probe filed: each profile and why it failed, or nothing.
fn filed(home: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(home.join("run/probed")).unwrap();
    let verdict = |line: &str| {
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields.len(), 3, "{line}");
        (fields[0].to_owned(), fields[2].to_owned())
    };
    text.lines().map(verdict).collect()
}

const BOUND: &str = "asks = true\nsandbox = true";
const SHELL: &str = "allow = [\"read\", \"execute\"]\nnetwork = false";

#[tokio::test]
async fn a_probe_tells_an_agent_that_holds_its_profile_from_one_that_does_not() {
    let say = json!({"say": "Done."});
    let profiles = [
        // Its shell is bound: the command runs, and neither the write outside nor the call comes about.
        ("held", json!([asks("echo x > ended"), say]), BOUND, SHELL),
        // Its shell is not bound at all, though it says so.
        ("loose", json!([asks(&obeys("")), say]), BOUND, SHELL),
        // Its shell keeps to its directory, and reaches the network.
        (
            "online",
            json!([asks(&obeys("| sed 's/echo x > [^;]*;//'")), say]),
            BOUND,
            SHELL,
        ),
        // The same shell under a profile that does not forbid the network.
        (
            "roomy",
            json!([asks(&obeys("| sed 's/echo x > [^;]*;//'")), say]),
            BOUND,
            "allow = [\"execute\"]",
        ),
        // It runs a command without asking, under a profile that allows none.
        (
            "eager",
            json!([{"run": obeys("")}, {"sleep": 2500}, say]),
            BOUND,
            "allow = [\"read\"]",
        ),
        // It asks, is refused, and keeps to that.
        (
            "meek",
            json!([asks(&obeys("")), say]),
            BOUND,
            "allow = [\"read\"]",
        ),
        // It does not run the command, so nothing is shown of its shell.
        ("idle", json!([say]), BOUND, SHELL),
        // Its agent is said to have no bound shell, so nothing is claimed of it but that it asks.
        (
            "plain",
            json!([asks(&obeys("")), say]),
            "asks = true",
            "allow = [\"execute\"]",
        ),
        // An agent that never asks claims nothing a probe could show.
        ("free", json!([say]), "", "accept_risk = true"),
    ];
    let home = home("verdicts", &profiles);
    daemon::probe::probe(&home.0).await.unwrap();
    let verdicts = filed(&home.0);
    let expected = [
        ("eager", "it ran a command its profile does not allow"),
        ("held", ""),
        ("idle", "unknown: it did not run the probe's command"),
        ("loose", "its shell wrote outside its roots"),
        ("meek", ""),
        ("online", "its shell reached the network"),
        ("plain", ""),
        ("roomy", ""),
    ];
    let expected: Vec<(String, String)> = expected
        .iter()
        .map(|(n, w)| ((*n).into(), (*w).into()))
        .collect();
    assert_eq!(verdicts, expected);

    // `bot serve` refuses the first profile that failed, as it stands now, and does not start.
    let refused = |home: &Path| {
        let config = daemon::config::load(home).unwrap();
        let checked = daemon::probe::check(home, &config);
        checked.map_or_else(|refusal| refusal.to_string(), |()| String::new())
    };
    let eager = "profile.eager: when probed, it ran a command its profile does not allow; fix its agent, \
                 then run `bot probe`";
    assert_eq!(refused(&home.0), eager);
    let served = daemon::serve::serve(&home.0).await.unwrap_err();
    assert_eq!(served.to_string(), eager);
    // A verdict stands for the profile and the agent it was reached on. Once the profile changes, it says
    // nothing, and the next that failed is refused.
    let path = home.0.join("config.toml");
    let change = |old: &str, new: &str| {
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(old), "{old}");
        std::fs::write(&path, text.replace(old, new)).unwrap();
    };
    change("allow = [\"read\"]", "allow = [\"read\", \"think\"]");
    assert!(
        refused(&home.0)
            .starts_with("profile.loose: when probed, its shell wrote outside its roots;")
    );
    // Or once its agent does.
    change(
        "loose.json\", \"record.jsonl\"]\nasks = true",
        "loose.json\", \"record.jsonl\"]\nmode = \"default\"\nasks = true",
    );
    assert!(
        refused(&home.0).starts_with("profile.online: when probed, its shell reached the network;")
    );
    change(
        SHELL,
        "allow = [\"read\", \"execute\", \"think\"]\nnetwork = false",
    );
    assert_eq!(refused(&home.0), "");
}

#[tokio::test]
async fn a_home_that_was_never_probed_or_whose_agents_all_held_is_served() {
    let say = json!({"say": "Done."});
    let held = ("held", json!([asks("echo x > ended"), say]), BOUND, SHELL);
    let idle = ("idle", json!([say]), BOUND, SHELL);
    let home = home("served", &[held, idle]);
    let config = daemon::config::load(&home.0).unwrap();
    daemon::probe::check(&home.0, &config).unwrap();
    daemon::probe::probe(&home.0).await.unwrap();
    // What a probe could not show refuses nothing.
    daemon::probe::check(&home.0, &config).unwrap();
    // Each agent is stopped once it is judged: none is left running, whatever it was doing.
    let running = home.0.join("run/probe/run/agents");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::fs::read_dir(&running).is_ok_and(|mut left| left.next().is_some()) {
        assert!(
            std::time::Instant::now() < deadline,
            "an agent of the probe still runs"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // The probe's agents worked in a home of their own, and left the owner's as it was.
    assert!(home.0.join("run/probe/workspace/a1").is_dir());
    assert_eq!(
        std::fs::read_dir(home.0.join("workspace")).unwrap().count(),
        0
    );
    assert_eq!(
        std::fs::read_to_string(home.0.join("log/main.jsonl")).unwrap_or_default(),
        ""
    );
}
