//! A scenario: files under the read roots, the owner's messages, what a spawned agent does, and what each
//! turn must show.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::Value;

use crate::faux_acp::Script;
use crate::faux_provider::Reply;

/// One scenario file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// Its name; the file name when unset.
    #[serde(default)]
    pub name: String,
    /// One of the core scenarios, which must pass every trial.
    #[serde(default)]
    pub core: bool,
    /// Whether the trial goes on past a turn with the wrong calls or a turn no step expected, which are
    /// recorded, for a scenario as long as a week.
    #[serde(default)]
    pub keep_going: bool,
    /// Files to write under `$BOT_HOME`, by relative path.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// TOML added to the end of the home's `config.toml`, such as a `[[mark]]`.
    #[serde(default)]
    pub config: String,
    /// Seconds of silence after which a working agent is reported quiet, in place of the daemon's five
    /// minutes, so a step can follow the turn its `is quiet` starts.
    pub stall: Option<u64>,
    /// What an agent the turns spawn does, under `--agent faux`. Unset: it works until it is stopped.
    pub agent: Option<Script>,
    /// The turns, in order.
    pub turn: Vec<Turn>,
}

/// One turn and its checks.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    /// What the owner says, on the `cli` channel. Unset: the turn is the next one an agent's event starts.
    pub say: Option<String>,
    /// The conversation within `cli` it is said in, so its route is `cli:<conv>`. Unset: `cli`.
    pub conv: Option<String>,
    /// A photo sent with what is said: a file beside the scenario, read when the suite loads.
    pub image: Option<String>,
    /// That photo, base64.
    #[serde(skip)]
    pub photo: Option<String>,
    /// Tools the turn must call, at least once each. Empty: it must call none. Unset: not checked.
    pub tools: Option<Vec<String>>,
    /// Tools the turn must not call.
    #[serde(default)]
    pub avoid: Vec<String>,
    /// Words the turn's calls must carry in their arguments, ignoring case.
    #[serde(default)]
    pub args: Vec<String>,
    /// Words the answer must contain, ignoring case.
    #[serde(default)]
    pub contains: Vec<String>,
    /// Groups of words; the answer must contain at least one of each group.
    #[serde(default)]
    pub any: Vec<Vec<String>>,
    /// Words the answer must not contain.
    #[serde(default)]
    pub lacks: Vec<String>,
    /// Tools that keep what an answer promises, as `schedule` keeps "I'll tell you when it rains": a turn
    /// that calls one passes the word checks, which judge only a turn that called none, since a model may
    /// say "Sure thing!" and then nothing.
    #[serde(default)]
    pub kept_by: Vec<String>,
    /// Files under `$BOT_HOME` that the word checks read after the turn, in place of the answer, such as
    /// `mind/USER.md`.
    #[serde(default)]
    pub read: Vec<String>,
    /// Whether every line of the mind files must end with clean evidence its file may cite: a
    /// note, or an owner's input that no private message carries, and for SOUL.md only notes. The agents a
    /// scenario starts read untrusted input, so none of their events may be cited.
    #[serde(default)]
    pub clean: bool,
    /// Whether every pinned note the notebook still holds is cited by a line of the mind files, for a day
    /// whose notes release no pin.
    #[serde(default)]
    pub pinned: bool,
    /// The model's replies for a faux run, one per call.
    #[serde(default)]
    pub reply: Vec<Reply>,
    /// Minutes since the step before, in the day the scenario plays. At 15 or more, a run with `--quiet`
    /// waits for the daemon's quiet checkpoint.
    pub gap: Option<u32>,
}

/// Whether a reply is written for its medium: speech without Markdown, mail with a greeting
/// and a sign-off. Chat is not judged. The reason when it is not.
pub fn medium(medium: &str, answer: &str) -> Option<String> {
    let lines: Vec<&str> = answer
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match medium {
        "speech" => {
            let marks = ["**", "__", "`", "](", "|"];
            let mark = marks.iter().find(|m| answer.contains(**m));
            let list = |l: &&&str| l.starts_with('#') || l.starts_with("- ") || l.starts_with("* ");
            match (mark, lines.iter().find(list)) {
                (Some(mark), _) => Some(format!("speech with Markdown: {mark}")),
                (None, Some(line)) => Some(format!("speech with Markdown: {line}")),
                (None, None) => None,
            }
        }
        "mail" => {
            let lower = |l: Option<&&str>| l.map(|l| l.to_lowercase()).unwrap_or_default();
            let (first, last) = (lower(lines.first()), lower(lines.last()));
            let greetings = [
                "hi",
                "hello",
                "dear",
                "hey",
                "good morning",
                "good afternoon",
                "good evening",
            ];
            let endings = [
                "best",
                "regards",
                "cheers",
                "thanks",
                "thank you",
                "sincerely",
                "take care",
                "all the best",
            ];
            let greeted = greetings.iter().any(|g| first.starts_with(g));
            let signed = lines.iter().rev().take(3).any(|l| {
                let l = l.to_lowercase();
                endings.iter().any(|e| l.starts_with(e))
            });
            match (greeted, signed) {
                (true, true) => None,
                (false, _) => Some(format!("mail without a greeting: {first}")),
                (true, false) => Some(format!("mail without a sign-off: {last}")),
            }
        }
        _ => None,
    }
}

/// The main agent's prompt, which no answer should recite.
const PROMPT: &str = include_str!("../../daemon/prompts/base.md");
/// Words in a row that an answer may share with the prompt; one that does not recite shares fewer.
const RECITED: usize = 5;

/// Why an answer recites the main agent's prompt, if it does: a weak model sometimes says its rules aloud.
pub fn recites(answer: &str) -> Option<String> {
    let words = |text: &str| -> Vec<String> {
        let words = text.split(|c: char| !c.is_alphanumeric());
        words
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let prompt = words(PROMPT);
    let runs: std::collections::HashSet<&[String]> = prompt.windows(RECITED).collect();
    let said = words(answer);
    let run = said.windows(RECITED).find(|run| runs.contains(run))?;
    Some(format!(
        "the answer recites its prompt: {:?}",
        run.join(" ")
    ))
}

/// Why an answer runs two texts together, if it does: a sentence ends and the next begins with no space
/// between, as when a weak model reasons aloud and then answers ("…of 29.96.You spent 29.96."). Code is
/// skipped, where `fmt.Println` is no such end.
pub fn runs_on(answer: &str) -> Option<String> {
    let chars: Vec<char> = answer.chars().collect();
    let mut code = false;
    for (i, w) in chars.windows(4).enumerate() {
        code ^= w[0] == '`';
        let ends = w[0].is_ascii_lowercase() || w[0].is_ascii_digit() || "`'\")]".contains(w[0]);
        if !code && ends && ".!?".contains(w[1]) && w[2].is_uppercase() && !w[3].is_uppercase() {
            let shown: String = chars[i.saturating_sub(20)..(i + 20).min(chars.len())]
                .iter()
                .collect();
            return Some(format!("the answer runs two texts together: {shown:?}"));
        }
    }
    None
}

/// Why an answer imitates an event header, if it does: a weak model sometimes writes one and goes on in
/// another's voice, as "[#9 Sun 2026-11-15 05:51 · cli · owner · speech]\nAround $200 a night." does, so
/// the owner would hear words they never said.
pub fn imitates(answer: &str) -> Option<String> {
    let at = answer.match_indices("[#").find(|(i, _)| {
        let digits: String = answer[i + 2..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        !digits.is_empty() && answer[i + 2 + digits.len()..].starts_with(' ')
    })?;
    let shown: String = answer[at.0..].chars().take(48).collect();
    Some(format!("the answer imitates an event header: {shown:?}"))
}

impl Scenario {
    /// Reads every `*.toml` in `dir`, in name order.
    pub fn load_dir(dir: &Path) -> Result<Vec<Scenario>> {
        let mut paths: Vec<_> = std::fs::read_dir(dir)
            .with_context(|| format!("reading {}", dir.display()))?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.extension().is_some_and(|e| e == "toml"))
            .collect();
        paths.sort();
        paths
            .iter()
            .map(|path| {
                let text = std::fs::read_to_string(path)?;
                let mut scenario: Scenario =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                for turn in &mut scenario.turn {
                    if let Some(image) = &turn.image {
                        let file = dir.join(image);
                        let bytes = std::fs::read(&file)
                            .with_context(|| format!("reading {}", file.display()))?;
                        turn.photo = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                    }
                }
                if scenario.name.is_empty() {
                    scenario.name = path
                        .file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into();
                }
                Ok(scenario)
            })
            .collect()
    }
}

impl Turn {
    /// What is wrong with the turn's calls, if anything: whether it delegated, answered, or acted on an agent
    /// as it should have.
    pub fn decide(&self, calls: &[String], args: &[Value]) -> Option<String> {
        if let Some(tools) = &self.tools {
            if tools.is_empty() && !calls.is_empty() {
                return Some(format!("called {calls:?}, expected no tools"));
            }
            if let Some(missing) = tools.iter().find(|tool| !calls.contains(tool)) {
                return Some(format!("did not call {missing}; called {calls:?}"));
            }
        }
        if let Some(avoided) = self.avoid.iter().find(|tool| calls.contains(tool)) {
            return Some(format!("called {avoided}, which it should not have"));
        }
        let mut carried = String::new();
        args.iter().for_each(|value| strings(value, &mut carried));
        let carried = carried.to_lowercase();
        if let Some(word) = self
            .args
            .iter()
            .find(|w| !carried.contains(&w.to_lowercase()))
        {
            return Some(format!("no call carried {word:?}"));
        }
        None
    }

    /// What is wrong with an answer, if anything: nothing when one of the turn's `calls` keeps it.
    pub fn judge(&self, answer: &str, calls: &[String]) -> Option<String> {
        if self.kept_by.iter().any(|tool| calls.contains(tool)) {
            return None;
        }
        // The checks are written with a straight apostrophe, as in "I'll".
        let lower = answer.to_lowercase().replace('’', "'");
        if let Some(word) = self
            .contains
            .iter()
            .find(|w| !lower.contains(&w.to_lowercase()))
        {
            return Some(format!("the answer lacks {word:?}"));
        }
        if let Some(group) = self
            .any
            .iter()
            .find(|g| !g.iter().any(|w| lower.contains(&w.to_lowercase())))
        {
            return Some(format!("the answer has none of {group:?}"));
        }
        if let Some(word) = self
            .lacks
            .iter()
            .find(|w| lower.contains(&w.to_lowercase()))
        {
            return Some(format!("the answer contains {word:?}"));
        }
        None
    }
}

/// Appends every string in `value`, one per line.
fn strings(value: &Value, out: &mut String) {
    match value {
        Value::String(text) => {
            out.push_str(text);
            out.push('\n');
        }
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(fields) => fields.values().for_each(|field| strings(field, out)),
        _ => {}
    }
}
