//! `bot init` writes a home that loads unedited, and loading rejects what the config's rules forbid.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::Scratch;
use daemon::config::{self, Config};
use daemon::init;
use daemon::secret::Secret;
use llm::Effort;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn every_init_loads_unedited() {
    let agents = init::AGENTS.map(|name| (name, Some(init::agent(name).unwrap())));
    for (name, agent) in std::iter::once(("no agent", None)).chain(agents) {
        let scratch = Scratch::new("init");
        let home = scratch.0.join("home");
        init::create(&home, agent).unwrap();
        let c = &config::load(&home).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert_eq!(c.agent.len(), usize::from(agent.is_some()), "{name}");
        assert_eq!(c.profile.len(), usize::from(agent.is_some()), "{name}");
        if name == "pi" {
            assert!(c.profile["dev"].accept_risk);
        }
        if name == "claude" {
            // A memory its tasks would share inside a git repository.
            let memory = c.agent["claude"].env.get("CLAUDE_CODE_DISABLE_AUTO_MEMORY");
            assert_eq!(memory.map(String::as_str), Some("1"));
        }
        let main = &c.slot.main;
        let efforts = (main.effort, main.image_effort);
        assert_eq!(efforts, (Some(Effort::Low), Some(Effort::Medium)), "{name}");

        let tokens: Vec<String> = c
            .channel
            .iter()
            .map(|ch| ch.token.resolve(&home).unwrap())
            .collect();
        assert_eq!(tokens.len(), 2);
        assert!(tokens.iter().all(|t| t.len() == 64));
        assert_ne!(tokens[0], tokens[1]);

        assert_eq!(mode(&home), 0o700);
        assert_eq!(mode(&home.join("secrets")), 0o700);
        assert_eq!(mode(&home.join("secrets/cli.token")), 0o600);
        assert_eq!(
            std::fs::read_to_string(home.join("mind/notebook.md")).unwrap(),
            ""
        );
        for dir in daemon::home::DIRS {
            assert!(home.join(dir).is_dir(), "{dir}");
        }
        let entries = std::fs::read_dir(&scratch.0).unwrap().count();
        assert_eq!(entries, 1, "a staging directory was left behind");
    }
}

#[test]
fn init_touches_nothing_that_exists() {
    let scratch = Scratch::new("exists");
    let home = scratch.0.join("home");
    std::fs::create_dir(&home).unwrap();
    init::create(&home, None).expect("an empty directory may become the home");
    let error = init::create(&home, None).unwrap_err();
    assert!(error.to_string().contains("already exists"), "{error:#}");

    let file = scratch.0.join("file");
    std::fs::write(&file, "keep").unwrap();
    assert!(init::create(&file, None).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
}

const BASE: &str = r#"
[hub]
listen = "127.0.0.1:7878"

[provider.p]
dialect = "openai"
base_url = "http://localhost"
api_key = "env:KEY"

[slot.main]
provider = "p"
model = "m"
"#;

/// Agents, MCP servers and profiles: a profile for each pair of legs, and one that accepts all three.
const EXAMPLE: &str = r#"
[agent.pi]
command = ["pi-acp"]
env = { GEMINI_API_KEY = "env:GEMINI_API_KEY" }
asks = false
sandbox = false

[agent.claude]
command = ["claude-agent-acp"]
env = { ANTHROPIC_API_KEY = "env:ANTHROPIC_API_KEY" }
mode = "default"
asks = true
sandbox = true

[mcp.calendar]
command = ["calendar-mcp"]
legs = ["private", "effects"]

[mcp.mail-read]
command = ["mail-mcp", "--read-only"]
legs = ["untrusted", "private"]

[profile.dev]
agent = "pi"
accept_risk = true

[profile.default]
agent = "claude"
allow = ["read", "search", "edit", "execute", "think", "other"]
roots = ["~/Documents"]
network = false
mcp = ["calendar"]

[profile.web]
agent = "claude"
allow = ["read", "search", "fetch", "think"]

[profile.inbox]
agent = "claude"
allow = ["read", "search", "think", "other"]
mcp = ["mail-read"]
quarantine = true
"#;

fn check(text: &str) -> anyhow::Result<()> {
    let config: Config = toml::from_str(text)?;
    config::check(&config, Path::new("/srv/bot"))
}

#[track_caller]
fn rejects(text: &str, needle: &str) {
    match check(text) {
        Ok(()) => panic!("accepted, expected an error containing {needle:?}"),
        Err(error) => {
            let message = format!("{error:#}");
            assert!(message.contains(needle), "{message}");
        }
    }
}

#[test]
fn example_passes() {
    check(&format!("{BASE}{EXAMPLE}")).unwrap();
}

#[test]
fn a_profile_root_may_not_hold_the_home_nor_lie_in_it_but_for_its_skills() {
    let scratch = Scratch::new("roots");
    let home = scratch.0.join("home");
    init::create(&home, Some(init::agent("claude").unwrap())).unwrap();
    let base = std::fs::read_to_string(home.join("config.toml")).unwrap();
    let load = |root: &Path| {
        let root = format!("{:?}", root.display().to_string());
        let profile =
            format!("[profile.x]\nagent = \"claude\"\nallow = [\"read\"]\nroots = [{root}]\n");
        std::fs::write(home.join("config.toml"), format!("{base}{profile}")).unwrap();
        config::load(&home)
    };
    // Its agent would reach the secrets, the logs and the memory; a folder not made yet counts where it would be.
    let inside = [home.join("mind"), home.join("workspace/a1")];
    for root in [PathBuf::from("/"), scratch.0.clone(), home.clone()]
        .iter()
        .chain(&inside)
    {
        let error = load(root).expect_err(&root.display().to_string());
        assert!(
            format!("{error:#}").contains("holds the bot's home"),
            "{error:#}"
        );
    }
    // Skills, which an agent may write at the owner's request, and folders beside the home.
    for root in [
        home.join("skills"),
        scratch.0.join("docs"),
        scratch.0.join("home2"),
    ] {
        load(&root).unwrap_or_else(|e| panic!("{}: {e:#}", root.display()));
    }
}

#[test]
fn rule_of_two() {
    let with = |profile: &str| format!("{BASE}{EXAMPLE}{profile}");
    let rule = "rule of two";
    rejects(
        &with(
            "[profile.x]\nagent = \"claude\"\nallow = [\"read\", \"fetch\"]\nroots = [\"~/Documents\"]\n",
        ),
        rule,
    );
    rejects(
        &with(
            "[profile.x]\nagent = \"claude\"\nallow = [\"read\", \"fetch\"]\nmcp = [\"mail-read\"]\n",
        ),
        rule,
    );
    // A shell with network brings effects; mail brings the other two.
    rejects(
        &with("[profile.x]\nagent = \"claude\"\nallow = [\"execute\"]\nmcp = [\"mail-read\"]\n"),
        rule,
    );
    check(&with("[profile.x]\nagent = \"claude\"\nallow = [\"execute\"]\nnetwork = false\nmcp = [\"mail-read\"]\n")).unwrap();
    // What it writes in the owner's files, the main agent reads back as theirs: an effect, as a shell's is.
    let roots = "roots = [\"~/Documents\"]\nmcp = [\"mail-read\"]\n";
    check(&with(&format!(
        "[profile.x]\nagent = \"claude\"\nallow = [\"read\"]\n{roots}"
    )))
    .unwrap();
    for change in ["edit", "delete", "move", "execute"] {
        let profile =
            format!("[profile.x]\nagent = \"claude\"\nallow = [\"{change}\"]\nnetwork = false\n");
        rejects(&with(&format!("{profile}{roots}")), rule);
    }
    // pi never asks and has no sandbox: every profile on it holds all three legs.
    rejects(&with("[profile.x]\nagent = \"pi\"\n"), rule);
    rejects(
        &with("[profile.x]\nagent = \"pi\"\nallow = [\"read\"]\naccept_risk = true\n"),
        "sends no permission requests",
    );
    rejects(
        &with("[profile.x]\nagent = \"pi\"\nnetwork = false\naccept_risk = true\n"),
        "no shell sandbox",
    );
    rejects(
        &with("[profile.x]\nagent = \"claude\"\nallow = [\"switch_mode\"]\n"),
        "always rejected",
    );
    // An agent that never asks reads any path, even with a sandboxed shell.
    let sandboxed = "[agent.s]\ncommand = [\"s\"]\nasks = false\nsandbox = true\n";
    rejects(
        &with(&format!(
            "{sandboxed}[profile.x]\nagent = \"s\"\nnetwork = false\n"
        )),
        rule,
    );
}

#[test]
fn references_must_resolve() {
    rejects(
        &format!("{BASE}[profile.x]\nagent = \"nobody\"\n"),
        "no agent `nobody`",
    );
    let agent = "[agent.a]\ncommand = [\"a\"]\nasks = true\nsandbox = true\n";
    rejects(
        &format!("{BASE}{agent}[profile.x]\nagent = \"a\"\nmcp = [\"nope\"]\n"),
        "no mcp server `nope`",
    );
    rejects(
        &format!("{BASE}{agent}[profile.x]\nagent = \"a\"\nroots = [\"Documents\"]\n"),
        "must be absolute",
    );
    rejects(
        &format!("{BASE}[slot.dream]\nprovider = \"q\"\nmodel = \"m\"\n"),
        "slot.dream: no provider `q`",
    );
    rejects(
        &format!("{BASE}[slot.main.fallback]\nprovider = \"q\"\nmodel = \"m\"\n"),
        "slot.main: no provider `q`",
    );
    rejects(
        &format!("{BASE}[agent.a]\ncommand = []\n"),
        "`command` is empty",
    );
    rejects(
        &format!("{BASE}[mcp.m]\ncommand = [\"m\"]\nurl = \"http://m\"\n"),
        "exactly one of",
    );
    let channel = "[[channel]]\nname = \"cli\"\ntoken = \"env:T\"\n";
    rejects(&format!("{BASE}{channel}{channel}"), "unique");
    let colon = channel.replace("cli", "tg:dm");
    rejects(&format!("{BASE}{colon}"), "without a colon");
}

#[test]
fn a_mark_is_a_unique_word_with_lowercase_words_for_values() {
    let mark =
        "[[mark]]\nname = \"mood\"\nvalues = [\"calm\", \"sad\"]\nrule = \"When it changes.\"\n";
    check(&format!("{BASE}{mark}")).unwrap();
    rejects(&format!("{BASE}{mark}{mark}"), "unique");
    let changed = |from: &str, to: &str| format!("{BASE}{}", mark.replace(from, to));
    rejects(&changed("[\"calm\", \"sad\"]", "[]"), "values");
    rejects(&changed("\"sad\"", "\"very sad\""), "lowercase word");
    rejects(&changed("\"sad\"", "\"Sad\""), "lowercase word");
    rejects(&changed("\"mood\"", "\"mood:x\""), "lowercase word");
    check(&changed(
        "[\"calm\", \"sad\"]",
        "[\"0.0\", \"0.5\", \"-1.0\"]",
    ))
    .expect("decimals");
    rejects(&changed("rule", "holds = \"2h\"\nrule"), "unknown field");
    rejects(
        &changed("rule", "by = [\"engine\"]\nrule"),
        "no channel `engine`",
    );
    let engine = "[[channel]]\nname = \"engine\"\ntoken = \"env:T\"\n";
    check(&format!(
        "{}{engine}",
        changed("rule", "by = [\"engine\"]\nrule")
    ))
    .unwrap();
}

#[test]
fn the_config_sets_what_the_supervisor_runs_at_once_and_unset_it_is_a_desktops() {
    use daemon::supervisor::Limits;
    let limits = |more: &str| {
        let config: Config = toml::from_str(&format!("{BASE}{more}")).unwrap();
        let limits = Limits::of(&config);
        (limits.agents, limits.pool)
    };
    assert_eq!(limits(""), (4, true));
    assert_eq!(
        limits("[supervisor]\nagents = 1\npool = false\n"),
        (1, false)
    );
    assert_eq!(limits("[supervisor]\npool = false\n"), (4, false));
    rejects(&format!("{BASE}[supervisor]\nagent = 1\n"), "unknown field");
    // The lines `bot init` leaves as comments say the same once they are taken as written.
    let template = include_str!("../templates/config.toml");
    let board = template.replace("# [supervisor]", "[supervisor]");
    let board = board.replace("# agents = 1", "agents = 1");
    let board = board.replace("# pool = false", "pool = false");
    let config: Config = toml::from_str(&board).unwrap();
    assert_eq!(
        (config.supervisor.agents, config.supervisor.pool),
        (Some(1), Some(false))
    );
}

#[test]
fn secrets_are_references() {
    rejects(
        &BASE.replace("env:KEY", "sk-live-123"),
        "never the value itself",
    );
    rejects(&BASE.replace("env:KEY", "env:"), "never the value itself");
    rejects(&format!("{BASE}[hub.extra]\n"), "unknown field");

    let scratch = Scratch::new("secret");
    let path = scratch.0.join("key");
    std::fs::write(&path, "s3cret\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let secret = Secret::File("key".into());
    let error = secret.resolve(&scratch.0).unwrap_err();
    assert!(
        error.to_string().contains("readable by others"),
        "{error:#}"
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(secret.resolve(&scratch.0).unwrap(), "s3cret");

    let error = Secret::Env("BOT_TEST_SURELY_UNSET".into())
        .resolve(&scratch.0)
        .unwrap_err();
    assert!(error.to_string().contains("is not set"), "{error:#}");
}

#[test]
fn a_secret_that_was_read_is_struck_from_text_unless_it_is_too_short_to_tell() {
    let scratch = Scratch::new("conceal");
    for (name, value) in [
        ("long", "long-secret-1234\n"),
        ("eight", "12345678"),
        ("short", "1234567"),
        ("unread", "never-read-0000"),
    ] {
        let path = scratch.0.join(name);
        std::fs::write(&path, value).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    for name in ["long", "eight", "short"] {
        Secret::File(name.into()).resolve(&scratch.0).unwrap();
    }
    let mut text =
        "long-secret-1234, 12345678 and 1234567; never-read-0000; long-secret-1234".to_owned();
    daemon::secret::conceal(&mut text);
    assert_eq!(
        text,
        "[secret], [secret] and 1234567; never-read-0000; [secret]"
    );
}

#[test]
fn a_secret_is_struck_whole_however_it_is_written_and_before_a_shorter_one_within_it() {
    let scratch = Scratch::new("conceal-forms");
    for (name, value) in [
        ("short", "pw-zq-12"),
        ("long", "pw-zq-1234"),
        ("quoted", "say \"zq\" \\ok-77"),
        ("lines", "zq-line-one-1\nzq-line-two-2"),
        ("config", "apiVersion: v1\nzq-token-abcdef"),
    ] {
        let path = scratch.0.join(name);
        std::fs::write(&path, value).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        Secret::File(name.into()).resolve(&scratch.0).unwrap();
    }
    let mut text = "pw-zq-1234".to_owned();
    daemon::secret::conceal(&mut text);
    assert_eq!(text, "[secret]", "the longer first, or its end is left");
    // A frame is struck as JSON, which escapes a quote, a backslash and a line break.
    let said = "say \"zq\" \\ok-77 and zq-line-one-1\nzq-line-two-2";
    let mut frame = serde_json::json!({ "text": said }).to_string();
    daemon::secret::conceal(&mut frame);
    assert!(!frame.contains("zq"), "{frame}");
    // An agent's words are quoted a line at a time.
    let mut quoted = "> zq-line-one-1\n> zq-line-two-2".to_owned();
    daemon::secret::conceal(&mut quoted);
    assert!(!quoted.contains("zq"), "{quoted}");
    let quoted = "> apiVersion: v1\n> zq-token-abcdef";
    let mut frame = serde_json::json!({ "text": quoted }).to_string();
    daemon::secret::conceal(&mut frame);
    assert!(!frame.contains("zq"), "{frame}");
    // Whole, never a line of it alone, which other text may hold too.
    let mut manifest = "apiVersion: v1\nkind: Pod".to_owned();
    daemon::secret::conceal(&mut manifest);
    assert_eq!(manifest, "apiVersion: v1\nkind: Pod");
}
