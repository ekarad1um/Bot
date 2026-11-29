//! The agent loop on the faux provider: tool batches, steering, interrupts, cutoffs and the step cap.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent::{
    Agent, BoxFuture, Control, Effect, Ended, Io, Kind, Output, Progress, Reason, Steer, Tool,
};
use evals::faux_provider::{FauxProvider, Reply};
use llm::{
    ErrorKind, Event, Message, Outcome, Part, ProviderError, Role, StopReason, ToolCall,
    ToolChoice, ToolSpec,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Sleeps, notes when it started and ended, and answers with its name. Honours cancellation.
struct Sleepy {
    name: &'static str,
    ms: u64,
    effect: Effect,
    log: Arc<Mutex<Vec<String>>>,
}

impl Tool for Sleepy {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: "Waits.".into(),
            schema: json!({"type": "object"}),
        }
    }

    fn effect(&self) -> Effect {
        self.effect
    }

    fn call(&self, _: Value, cancel: CancellationToken) -> BoxFuture<'_, Output> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("start {}", self.name));
            tokio::select! {
                () = cancel.cancelled() => return Output::error("cancelled"),
                () = tokio::time::sleep(Duration::from_millis(self.ms)) => {}
            }
            if self.name == "refused" {
                // It claims to need no word; a failure is answered all the same.
                return Output {
                    settled: true,
                    ..Output::error("refused")
                };
            }
            self.log.lock().unwrap().push(format!("end {}", self.name));
            let mut output = Output::ok(format!("{} done", self.name));
            output.settled = self.name == "started";
            if self.name == "photo" {
                output.images.push(Part::Image {
                    mime: "image/png".into(),
                    path: "photo.png".into(),
                });
            }
            output
        })
    }
}

/// Panics when called.
struct Broken;

impl Tool for Broken {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "broken".into(),
            description: "Panics.".into(),
            schema: json!({"type": "object"}),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call(&self, _: Value, _: CancellationToken) -> BoxFuture<'_, Output> {
        Box::pin(async { panic!("boom") })
    }
}

struct World {
    log: Arc<Mutex<Vec<String>>>,
    provider: Arc<FauxProvider>,
    agent: Agent,
}

fn world(replies: Vec<Reply>, steps: u32) -> World {
    let log = Arc::new(Mutex::new(Vec::new()));
    let tool = |name, ms, effect| -> Arc<dyn Tool> {
        Arc::new(Sleepy {
            name,
            ms,
            effect,
            log: log.clone(),
        })
    };
    let provider = Arc::new(FauxProvider::new(replies));
    let agent = Agent {
        provider: provider.clone(),
        system: "You are bot.".into(),
        tools: vec![
            tool("read", 10, Effect::Look),
            tool("slow", 300, Effect::Look),
            tool("slower", 300, Effect::Look),
            tool("photo", 1, Effect::Look),
            tool("first", 30, Effect::Change),
            tool("second", 1, Effect::Change),
            tool("hang", 60_000, Effect::Look),
            Arc::new(Broken),
            tool("refused", 1, Effect::Change),
            tool("started", 1, Effect::Change),
        ],
        effort: None,
        image_effort: None,
        max_tokens: 1000,
        steps,
    };
    World {
        log,
        provider,
        agent,
    }
}

fn input(text: &str) -> Vec<Message> {
    vec![Message {
        role: Role::User,
        parts: vec![Part::Text { text: text.into() }],
    }]
}

fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: name.into(),
        args,
        signature: None,
    }
}

fn calls(list: &[(&str, &str)]) -> Reply {
    let mut events: Vec<Event> = list
        .iter()
        .map(|(id, name)| Event::ToolCall(call(id, name, json!({}))))
        .collect();
    events.push(Event::Stop {
        reason: StopReason::ToolUse,
    });
    Reply {
        events,
        ..Reply::default()
    }
}

/// A reply that says `text`, then makes these calls.
fn said_then(text: &str, list: &[(&str, &str)]) -> Reply {
    let mut reply = calls(list);
    let said = Event::TextDelta { text: text.into() };
    reply.events.insert(0, said);
    reply
}

type React = Box<dyn FnMut(&Progress, &mpsc::Sender<Steer>, &mpsc::Sender<Control>) + Send>;

/// Runs one turn, recording its progress; `react` may answer each piece with steers or controls.
async fn run(
    agent: &Agent,
    history: &mut Vec<Message>,
    mut react: React,
) -> (Ended, Vec<Progress>) {
    let (steer_tx, mut steer) = mpsc::channel(8);
    let (control_tx, mut control) = mpsc::channel(8);
    let mut seen = Vec::new();
    let mut progress = |p: Progress| {
        react(&p, &steer_tx, &control_tx);
        seen.push(p);
    };
    let io = Io {
        steer: &mut steer,
        control: &mut control,
        progress: &mut progress,
    };
    let ended = agent.turn(history, io).await;
    (ended, seen)
}

fn quiet() -> React {
    Box::new(|_, _, _| {})
}

fn results(message: &Message) -> Vec<(String, Outcome, String)> {
    message
        .parts
        .iter()
        .filter_map(|part| match part {
            Part::ToolResult {
                call_id,
                text,
                outcome,
            } => Some((call_id.clone(), *outcome, text.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_tool_call_then_an_answer() {
    let w = world(vec![calls(&[("a", "read")]), Reply::text("It says hi.")], 8);
    let mut history = input("What does it say?");
    let (ended, progress) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(
        ended,
        Ended {
            reason: Reason::Completed,
            text: "It says hi.".into()
        }
    );
    assert_eq!(history.len(), 4);
    assert_eq!(
        results(&history[2]),
        [("a".into(), Outcome::Ok, "read done".into())]
    );
    let messages = progress
        .iter()
        .filter(|p| matches!(p, Progress::Message { .. }))
        .count();
    assert_eq!(messages, 3, "each appended message is reported");
    assert!(progress.contains(&Progress::Delta {
        seg: 1,
        kind: agent::Kind::Text,
        text: "It says hi.".into()
    }));
}

#[tokio::test]
async fn looks_run_in_parallel_and_changes_in_order() {
    let w = world(
        vec![
            calls(&[
                ("a", "slow"),
                ("b", "first"),
                ("c", "slower"),
                ("d", "second"),
            ]),
            Reply::text("ok"),
        ],
        8,
    );
    let mut history = input("go");
    let started = Instant::now();
    run(&w.agent, &mut history, quiet()).await;
    assert!(
        started.elapsed() < Duration::from_millis(550),
        "{:?}",
        started.elapsed()
    );
    let ids: Vec<String> = results(&history[2]).into_iter().map(|r| r.0).collect();
    assert_eq!(ids, ["a", "b", "c", "d"], "results keep the call order");
    let log = w.log.lock().unwrap().clone();
    let first = log.iter().position(|l| l == "end first").unwrap();
    let second = log.iter().position(|l| l == "start second").unwrap();
    assert!(first < second, "changes run one at a time: {log:?}");
}

#[tokio::test]
async fn a_change_that_worked_is_not_made_again_in_the_same_turn() {
    let again = Reply {
        events: vec![
            Event::ToolCall(call("c", "first", json!({}))),
            Event::ToolCall(call("d", "first", json!({"n": 2}))),
            Event::ToolCall(call("e", "refused", json!({}))),
            Event::Stop {
                reason: StopReason::ToolUse,
            },
        ],
        ..Reply::default()
    };
    let batch = calls(&[
        ("a", "first"),
        ("b", "first"),
        ("r", "read"),
        ("s", "read"),
        ("t", "refused"),
    ]);
    let w = world(vec![batch, again, Reply::text("ok")], 8);
    let mut history = input("go");
    run(&w.agent, &mut history, quiet()).await;
    let log = w.log.lock().unwrap().clone();
    let runs = |name: &str| {
        log.iter()
            .filter(|l| **l == format!("start {name}"))
            .count()
    };
    let counts = (runs("first"), runs("read"), runs("refused"));
    assert_eq!(counts, (2, 2, 2), "looks and failures run again: {log:?}");
    let texts = |m: &Message| -> Vec<String> {
        let results = results(m).into_iter();
        results
            .map(|(id, _, text)| format!("{id}: {text}"))
            .collect()
    };
    let repeat = "Not run again: this turn already made this call, which returned: first done";
    assert_eq!(
        texts(&history[2]),
        [
            "a: first done".into(),
            format!("b: {repeat}"),
            "r: read done".into(),
            "s: read done".into(),
            "t: refused".into(),
        ]
    );
    assert_eq!(
        texts(&history[4]),
        [
            format!("c: {repeat}"),
            "d: first done".into(),
            "e: refused".into()
        ]
    );
}

#[tokio::test]
async fn a_reply_that_spoke_ends_once_its_effects_are_done() {
    let mut first = said_then("Looking for hotels.", &[("a", "started"), ("b", "started")]);
    if let Event::ToolCall(call) = &mut first.events[2] {
        call.args = json!({"task": "trains"});
    }
    let w = world(vec![first, Reply::text("I've started looking.")], 8);
    let mut history = input("Find me a hotel.");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(
        ended,
        Ended {
            reason: Reason::Completed,
            text: "Looking for hotels.".into()
        }
    );
    assert_eq!(w.provider.requests().len(), 1, "no second call");
    assert_eq!(history.len(), 3, "the turn ends with the results");
    assert_eq!(results(&history[2]).len(), 2);
}

#[tokio::test]
async fn a_turn_goes_on_while_something_is_left_to_say() {
    let cases = [
        ("nothing said first", calls(&[("a", "started")])),
        ("only a blank line", said_then("\n", &[("a", "started")])),
        ("only a mark", said_then("<mood:calm>", &[("a", "started")])),
        (
            "a call failed",
            said_then("On it.", &[("a", "started"), ("b", "refused")]),
        ),
        (
            "a look in the batch",
            said_then("On it.", &[("a", "started"), ("b", "read")]),
        ),
        ("a change to report", said_then("On it.", &[("a", "first")])),
    ];
    for (case, first) in cases {
        let w = world(vec![first, Reply::text("Started.")], 8);
        let mut history = input("go");
        let (ended, _) = run(&w.agent, &mut history, quiet()).await;
        assert_eq!(w.provider.requests().len(), 2, "{case}");
        assert!(ended.text.ends_with("Started."), "{case}: {}", ended.text);
    }
}

#[tokio::test]
async fn a_steer_during_effects_that_need_no_word_is_still_answered() {
    let first = said_then("Looking for hotels.", &[("a", "started")]);
    let w = world(vec![first, Reply::text("Near the station, then.")], 8);
    let mut history = input("Find me a hotel.");
    let react: React = Box::new(|p, steer, _| {
        if matches!(p, Progress::ToolStart { .. }) {
            let parts = vec![Part::Text {
                text: "[#9 · cli · owner] near the station".into(),
            }];
            steer.try_send(Steer { id: 9, parts }).unwrap();
        }
    });
    let (ended, _) = run(&w.agent, &mut history, react).await;
    assert_eq!(w.provider.requests().len(), 2);
    assert_eq!(ended.text, "Looking for hotels.\n\nNear the station, then.");
}

#[tokio::test]
async fn a_reply_that_says_more_follows_goes_on_once() {
    let cases = [
        ("an ellipsis", "Checking the receipt…"),
        ("three dots, then a space", "Checking the receipt... "),
    ];
    for (case, first) in cases {
        let replies = vec![Reply::text(first), Reply::text("You spent 29.96.")];
        let w = world(replies, 8);
        let mut history = input("What did I spend?");
        let (ended, _) = run(&w.agent, &mut history, quiet()).await;
        assert_eq!(ended.reason, Reason::Completed, "{case}");
        assert_eq!(ended.text, format!("{first}\n\nYou spent 29.96."), "{case}");
        let choices: Vec<ToolChoice> = w
            .provider
            .requests()
            .iter()
            .map(|r| r.tool_choice)
            .collect();
        assert_eq!(
            choices,
            [ToolChoice::Auto, ToolChoice::Required],
            "{case}: a call is owed"
        );
        let note = &history[2];
        let noted = matches!(&note.parts[..], [Part::Text { text }] if text.starts_with("[your reply ended with"));
        assert!(note.role == Role::User && noted, "{case}: {note:?}");
    }
    let again = vec![Reply::text("Checking…"), Reply::text("Still checking…")];
    let w = world(again, 8);
    let (ended, _) = run(&w.agent, &mut input("go"), quiet()).await;
    assert_eq!(w.provider.requests().len(), 2, "once a turn");
    assert_eq!(ended.text, "Checking…\n\nStill checking…");
    let capped = vec![Reply::text("Checking…"), Reply::text("It is 4.")];
    let w = world(capped, 2);
    let (ended, _) = run(&w.agent, &mut input("go"), quiet()).await;
    let choices: Vec<ToolChoice> = w
        .provider
        .requests()
        .iter()
        .map(|r| r.tool_choice)
        .collect();
    assert_eq!(
        choices,
        [ToolChoice::Auto, ToolChoice::Off],
        "the cap outranks the owed call"
    );
    assert_eq!(ended.text, "Checking…\n\nIt is 4.");
}

#[tokio::test]
async fn only_words_that_end_by_saying_more_follows_and_make_no_call_go_on() {
    let cut = Reply {
        events: vec![
            Event::TextDelta {
                text: "Checking…".into(),
            },
            Event::Stop {
                reason: StopReason::Length,
            },
        ],
        ..Reply::default()
    };
    let cases = [
        (
            "an ellipsis inside",
            vec![Reply::text("Hmm… it is 4.")],
            8,
            1,
        ),
        ("cut at the output limit", vec![cut], 8, 1),
        (
            "with its calls",
            vec![said_then("Looking for hotels…", &[("a", "started")])],
            8,
            1,
        ),
        (
            "on the last step",
            vec![calls(&[("a", "read")]), Reply::text("Checking more…")],
            2,
            2,
        ),
    ];
    for (case, replies, steps, requests) in cases {
        let w = world(replies, steps);
        run(&w.agent, &mut input("go"), quiet()).await;
        assert_eq!(w.provider.requests().len(), requests, "{case}");
    }
}

#[tokio::test]
async fn a_header_copied_at_the_start_of_a_reply_is_dropped() {
    let header = "[#9 Sun 2026-11-15 05:51 · cli · owner · speech]";
    let kept = "Asked.\n[#9 Sun 2026-11-15 05:51 · cli · owner · speech]";
    let cases = [
        (
            "over several deltas",
            vec![
                "[#",
                "9 Sun 2026-11-15 05:51 · cli",
                " · owner · speech]",
                "\n",
                "Your budget?",
            ],
            "Your budget?",
        ),
        (
            "on the same line",
            vec!["[#9 Sat 2026-11-14 16:09 · cli · owner · chat] Your budget?"],
            "Your budget?",
        ),
        ("alone", vec![header], ""),
        (
            "not one",
            vec!["[#8 asks: The address?]"],
            "[#8 asks: The address?]",
        ),
        ("an issue", vec!["[#42] is fixed."], "[#42] is fixed."),
        (
            "no number",
            vec!["[# Notes · draft] here"],
            "[# Notes · draft] here",
        ),
        (
            "a link",
            vec!["[", "Louvre](https://louvre.fr) is open."],
            "[Louvre](https://louvre.fr) is open.",
        ),
        ("further on", vec![kept], kept),
    ];
    for (case, deltas, left) in cases {
        let mut events: Vec<Event> = deltas
            .iter()
            .map(|text| Event::TextDelta {
                text: (*text).into(),
            })
            .collect();
        events.push(Event::Stop {
            reason: StopReason::End,
        });
        let w = world(
            vec![Reply {
                events,
                ..Reply::default()
            }],
            8,
        );
        let mut history = input("go");
        let (ended, seen) = run(&w.agent, &mut history, quiet()).await;
        let shown: String = seen.iter().filter_map(text_delta).collect();
        assert_eq!(shown, left, "{case}: what observers see");
        assert_eq!(ended.text, left, "{case}: what the turn said");
        let stored: String = history[1..].iter().map(|m| text_of(&m.parts)).collect();
        assert_eq!(stored, left, "{case}: what the history keeps");
        if left.is_empty() {
            assert_eq!(history.len(), 1, "{case}: no empty reply is kept");
        }
    }
    let w = world(vec![two_deltas("Hel", "lo.")], 8);
    let (_, seen) = run(&w.agent, &mut input("go"), quiet()).await;
    let shown: Vec<&str> = seen.iter().filter_map(text_delta).collect();
    assert_eq!(
        shown,
        ["Hel", "lo."],
        "a reply that cannot be one streams as it comes"
    );
    let long = format!("[#9 {}", "x".repeat(450));
    let w = world(vec![two_deltas(&long, " more")], 8);
    let (_, seen) = run(&w.agent, &mut input("go"), quiet()).await;
    let shown: Vec<&str> = seen.iter().filter_map(text_delta).collect();
    assert_eq!(
        shown,
        [long.as_str(), " more"],
        "nor one too long to be one"
    );
}

fn text_delta(progress: &Progress) -> Option<&str> {
    match progress {
        Progress::Delta {
            kind: Kind::Text,
            text,
            ..
        } => Some(text.as_str()),
        _ => None,
    }
}

fn text_of(parts: &[Part]) -> String {
    let texts = parts.iter().filter_map(|part| match part {
        Part::Text { text } => Some(text.as_str()),
        _ => None,
    });
    texts.collect()
}

fn two_deltas(first: &str, second: &str) -> Reply {
    let text = |text: &str| Event::TextDelta { text: text.into() };
    let events = vec![
        text(first),
        text(second),
        Event::Stop {
            reason: StopReason::End,
        },
    ];
    Reply {
        events,
        ..Reply::default()
    }
}

#[tokio::test]
async fn what_a_line_that_says_more_follows_owes_depends_on_the_batch_before_it() {
    let choices = |w: &World| -> Vec<ToolChoice> {
        let requests = w.provider.requests();
        requests.iter().map(|r| r.tool_choice).collect()
    };
    let (auto, required) = (ToolChoice::Auto, ToolChoice::Required);
    let told = vec![
        calls(&[("a", "started")]),
        Reply::text("Looking for hotels…"),
    ];
    let w = world(told, 8);
    let (ended, _) = run(&w.agent, &mut input("Find me a hotel."), quiet()).await;
    assert_eq!(ended.reason, Reason::Completed);
    assert_eq!(ended.text, "Looking for hotels…");
    assert_eq!(
        choices(&w),
        [auto, auto],
        "the line tells of the started agent"
    );
    let repeat = vec![
        calls(&[("a", "started"), ("b", "read")]),
        calls(&[("c", "started")]),
        Reply::text("Booked…"),
    ];
    let w = world(repeat, 8);
    run(&w.agent, &mut input("Book it."), quiet()).await;
    assert_eq!(
        choices(&w),
        [auto, auto, auto],
        "a repeat hands nothing new on"
    );
    let look = vec![
        calls(&[("a", "read")]),
        Reply::text("Checking more…"),
        Reply::text("It is 4."),
    ];
    let w = world(look, 8);
    let mut history = input("go");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(
        choices(&w),
        [auto, auto, ToolChoice::Off],
        "after a look, the answer"
    );
    assert_eq!(ended.text, "Checking more…\n\nIt is 4.");
    let note = &history[4];
    let noted =
        matches!(&note.parts[..], [Part::Text { text }] if text.contains("answer from them now"));
    assert!(note.role == Role::User && noted, "{note:?}");
    // Gemini may call though the request leaves the tools out: a call that hands work on is no answer.
    let called = vec![
        calls(&[("a", "read")]),
        Reply::text("Checking more…"),
        calls(&[("b", "started")]),
        Reply::text("It is 4."),
    ];
    let w = world(called, 8);
    let (ended, _) = run(&w.agent, &mut input("go"), quiet()).await;
    assert_eq!(
        ended.text, "Checking more…\n\nIt is 4.",
        "the answer still comes"
    );
    let steered = vec![
        calls(&[("a", "started")]),
        Reply::text("Looking near the station…"),
        calls(&[("b", "read")]),
        Reply::text("Found one."),
    ];
    let w = world(steered, 8);
    let mut sent = false;
    let react: React = Box::new(move |p, steer, _| {
        if !sent && matches!(p, Progress::ToolStart { .. }) {
            sent = true;
            let parts = vec![Part::Text {
                text: "[#9 · cli · owner] near the station".into(),
            }];
            steer.try_send(Steer { id: 9, parts }).unwrap();
        }
    });
    run(&w.agent, &mut input("Find me a hotel."), react).await;
    assert_eq!(
        choices(&w),
        [auto, auto, required, auto],
        "after the owner's word"
    );
}

#[tokio::test]
async fn the_line_that_said_more_follows_counts_for_the_calls_right_after_it() {
    let replies = vec![
        Reply::text("Looking for hotels…"),
        calls(&[("a", "started")]),
    ];
    let w = world(replies, 8);
    let (ended, _) = run(&w.agent, &mut input("Find me a hotel."), quiet()).await;
    assert_eq!(
        w.provider.requests().len(),
        2,
        "the started agent needs no word"
    );
    assert_eq!(ended.text, "Looking for hotels…");
    let later = vec![
        Reply::text("Looking for hotels…"),
        calls(&[("a", "read")]),
        calls(&[("b", "started")]),
        Reply::text("Started."),
    ];
    let w = world(later, 8);
    let (ended, _) = run(&w.agent, &mut input("Find me a hotel."), quiet()).await;
    let choices: Vec<ToolChoice> = w
        .provider
        .requests()
        .iter()
        .map(|r| r.tool_choice)
        .collect();
    let (auto, required) = (ToolChoice::Auto, ToolChoice::Required);
    assert_eq!(
        choices,
        [auto, required, auto, auto],
        "only the next reply's calls"
    );
    assert!(ended.text.ends_with("Started."), "{}", ended.text);
}

#[tokio::test]
async fn owner_input_that_came_meanwhile_joins_the_note() {
    let replies = vec![Reply::text("Checking the receipt…"), Reply::text("4.74.")];
    let w = world(replies, 8);
    let mut sent = false;
    let react: React = Box::new(move |p, steer, _| {
        if !sent
            && matches!(p, Progress::Message { message, .. } if message.role == Role::Assistant)
        {
            let parts = vec![Part::Text {
                text: "[#9 · cli · owner] and the apples?".into(),
            }];
            steer.try_send(Steer { id: 9, parts }).unwrap();
            sent = true;
        }
    });
    let (ended, progress) = run(&w.agent, &mut input("What did I spend?"), react).await;
    assert_eq!(ended.text, "Checking the receipt…\n\n4.74.");
    let joined = progress.iter().find_map(|p| match p {
        Progress::Message { message, steers } if !steers.is_empty() => Some((message, steers)),
        _ => None,
    });
    let (message, steers) = joined.expect("the note carries the steer");
    assert_eq!(steers, &[9]);
    assert_eq!(message.parts.len(), 2, "the note, then the owner's words");
    let asked = w.provider.requests()[1].messages.last().unwrap().clone();
    assert_eq!(&asked, message, "the next call sees both");
}

#[tokio::test]
async fn a_steer_during_a_batch_joins_the_next_call() {
    let w = world(vec![calls(&[("a", "slow")]), Reply::text("ok")], 8);
    let mut history = input("go");
    let react: React = Box::new(|p, steer, _| {
        if matches!(p, Progress::ToolStart { .. }) {
            let parts = vec![Part::Text {
                text: "[#9 · cli · owner] also check B".into(),
            }];
            steer.try_send(Steer { id: 9, parts }).unwrap();
        }
    });
    let (_, progress) = run(&w.agent, &mut history, react).await;
    let second = &w.provider.requests()[1];
    let last = second.messages.last().unwrap();
    assert_eq!(results(last).len(), 1);
    assert_eq!(
        last.parts.last(),
        Some(&Part::Text {
            text: "[#9 · cli · owner] also check B".into()
        })
    );
    let reported: Vec<Vec<u64>> = progress
        .iter()
        .filter_map(|p| match p {
            Progress::Message { steers, .. } => Some(steers.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reported,
        [vec![], vec![9], vec![]],
        "the results message reports the steer it carries"
    );
}

#[tokio::test]
async fn an_interrupt_mid_stream_keeps_what_was_said_and_what_was_heard() {
    let streaming = Reply {
        events: vec![
            Event::TextDelta {
                text: "Hello there, ".into(),
            },
            Event::TextDelta {
                text: "never heard".into(),
            },
        ],
        delay_ms: 50,
        hang: true,
    };
    let w = world(vec![streaming], 8);
    let mut history = input("hi");
    let react: React = Box::new(|p, _, control| {
        if matches!(p, Progress::Delta { .. }) {
            let heard = Some("Hello".into());
            let _ = control.try_send(Control::Interrupt { heard });
        }
    });
    let (ended, _) = run(&w.agent, &mut history, react).await;
    assert_eq!(ended.reason, Reason::Interrupted);
    assert_eq!(
        history[1].parts,
        [Part::Text {
            text: "Hello there, ".into()
        }]
    );
    assert_eq!(
        history[2].parts,
        [Part::Text {
            text: "[interrupted; owner heard: \"Hello\"]".into()
        }]
    );
}

#[tokio::test]
async fn the_heard_note_quotes_only_the_end() {
    let words: Vec<String> = (1..=20).map(|n| format!("w{n}")).collect();
    for (heard, quoted) in [
        (words.join(" "), format!("…{}", words[8..].join(" "))),
        (
            "我们明天下午三点在公司门口见面然后一起去机场接朋友".into(),
            "…午三点在公司门口见面然后一起去机场接朋友".into(),
        ),
    ] {
        let w = world(
            vec![Reply {
                events: vec![Event::TextDelta { text: "x".into() }],
                hang: true,
                ..Reply::default()
            }],
            8,
        );
        let mut history = input("hi");
        let react: React = Box::new(move |p, _, control| {
            if matches!(p, Progress::Delta { .. }) {
                let heard = Some(heard.clone());
                let _ = control.try_send(Control::Interrupt { heard });
            }
        });
        run(&w.agent, &mut history, react).await;
        let Some(Part::Text { text }) = history.last().unwrap().parts.last() else {
            panic!("a note")
        };
        assert_eq!(text, &format!("[interrupted; owner heard: \"{quoted}\"]"));
    }
}

#[tokio::test]
async fn a_stop_during_a_batch_cancels_the_tools() {
    let w = world(vec![calls(&[("a", "read"), ("b", "hang")])], 8);
    let mut history = input("go");
    let react: React = Box::new(|p, _, control| {
        if matches!(p, Progress::ToolStart { call, .. } if call == "b") {
            let _ = control.try_send(Control::Stop);
        }
    });
    let started = Instant::now();
    let (ended, _) = run(&w.agent, &mut history, react).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(ended.reason, Reason::Cancelled);
    let last = history.last().unwrap();
    let outcome = results(last);
    assert_eq!(outcome[1].1, Outcome::Error);
    assert_eq!(
        last.parts.last(),
        Some(&Part::Text {
            text: "[stopped by the owner]".into()
        })
    );
}

#[tokio::test]
async fn a_turn_a_restart_cut_short_goes_on_from_its_history() {
    // A complete reply only lacks its end: the turn ends on it, without a call.
    let w = world(vec![], 8);
    let mut history = input("hi");
    history.push(Message {
        role: Role::Assistant,
        parts: vec![Part::Text {
            text: "Hello.".into(),
        }],
    });
    let (ended, progress) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(
        (ended.reason, ended.text.as_str()),
        (Reason::Completed, "Hello.")
    );
    assert!(progress.is_empty() && w.provider.requests().is_empty());

    // Calls left without results get errors first, then the turn goes on.
    let w = world(vec![Reply::text("Done.")], 8);
    let mut history = input("go");
    history.push(Message {
        role: Role::Assistant,
        parts: vec![Part::ToolCall(call("a", "read", json!({})))],
    });
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(ended.reason, Reason::Completed);
    let unrun = "Unknown: the agent restarted while this ran; it may have taken effect.".to_owned();
    assert_eq!(results(&history[2]), [("a".into(), Outcome::Error, unrun)]);
    assert_eq!(w.provider.requests()[0].messages.len(), 3);
    assert!(w.log.lock().unwrap().is_empty(), "the cut call is not run");
}

#[tokio::test]
async fn a_call_cut_at_the_output_limit_asks_to_be_made_again() {
    let cut = Reply {
        events: vec![
            Event::ToolCall(call("a", "read", json!("{\"path\": \"lo"))),
            Event::Stop {
                reason: StopReason::Length,
            },
        ],
        ..Reply::default()
    };
    let w = world(vec![cut, Reply::text("done")], 8);
    let mut history = input("go");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(ended.reason, Reason::Completed);
    let (_, outcome, text) = results(&history[2]).remove(0);
    assert_eq!(outcome, Outcome::Error);
    assert!(text.contains("cut off at the output limit"), "{text}");
    assert!(w.log.lock().unwrap().is_empty(), "the cut call did not run");
}

#[tokio::test]
async fn a_reply_cut_at_the_length_limit_ends_cut_and_the_history_says_so() {
    let cut = Reply {
        events: vec![
            Event::TextDelta {
                text: "The first half".into(),
            },
            Event::Stop {
                reason: StopReason::Length,
            },
        ],
        ..Reply::default()
    };
    let w = world(vec![cut], 8);
    let mut history = input("tell me everything");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(
        (ended.reason, ended.text.as_str()),
        (Reason::Cut, "The first half")
    );
    // So the next turn's model knows where it stopped, and can go on.
    let note = history.last().unwrap();
    assert_eq!(note.role, Role::User);
    assert_eq!(
        text_of(&note.parts),
        "[your reply was cut off at the length limit]"
    );
    assert_eq!(w.provider.requests().len(), 1, "it is not asked again");
}

#[tokio::test]
async fn the_step_cap_ends_with_tools_off() {
    let w = world(
        vec![
            calls(&[("a", "read")]),
            calls(&[("b", "read")]),
            calls(&[("c", "read")]),
        ],
        3,
    );
    let mut history = input("go");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(ended.reason, Reason::Limit);
    let choices: Vec<ToolChoice> = w
        .provider
        .requests()
        .iter()
        .map(|r| r.tool_choice)
        .collect();
    assert_eq!(
        choices,
        [ToolChoice::Auto, ToolChoice::Auto, ToolChoice::Off]
    );
    let (id, outcome, _) = results(history.last().unwrap()).remove(0);
    assert_eq!((id.as_str(), outcome), ("c", Outcome::Error));
}

#[tokio::test]
async fn unknown_tools_bad_arguments_and_panics_are_results() {
    let reply = Reply {
        events: vec![
            Event::ToolCall(call("a", "nope", json!({}))),
            Event::ToolCall(call("b", "read", json!([1]))),
            Event::ToolCall(call("c", "broken", json!({}))),
            Event::ToolCall(call("d", "photo", json!({}))),
            Event::Stop {
                reason: StopReason::ToolUse,
            },
        ],
        ..Reply::default()
    };
    let w = world(vec![reply, Reply::text("ok")], 8);
    let mut history = input("go");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(ended.reason, Reason::Completed);
    let outcome = results(&history[2]);
    assert!(outcome[0].2.contains("no tool named `nope`") && outcome[0].2.contains("read, slow"));
    assert!(outcome[1].2.contains("not a JSON object"));
    assert!(outcome[2].2.contains("The tool failed"), "{}", outcome[2].2);
    assert_eq!(outcome[3].1, Outcome::Ok);
    assert!(matches!(history[2].parts.last(), Some(Part::Image { .. })));
}

#[tokio::test]
async fn a_provider_failure_ends_the_turn() {
    let failed = Reply {
        events: vec![Event::Stop {
            reason: StopReason::Error(ProviderError {
                kind: ErrorKind::Fatal,
                message: "HTTP 401: bad key".into(),
            }),
        }],
        ..Reply::default()
    };
    let w = world(vec![failed], 8);
    let mut history = input("hi");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    assert_eq!(ended.reason, Reason::Error("HTTP 401: bad key".into()));
    assert_eq!(history.len(), 1, "nothing was said");
}

#[tokio::test]
async fn a_window_the_model_refused_ends_the_turn_as_full() {
    let refused = Reply {
        events: vec![Event::Stop {
            reason: StopReason::Error(ProviderError {
                kind: ErrorKind::Overflow,
                message: "HTTP 400: prompt is too long".into(),
            }),
        }],
        ..Reply::default()
    };
    let w = world(vec![refused], 8);
    let mut history = input("hi");
    let (ended, _) = run(&w.agent, &mut history, quiet()).await;
    let full = Reason::Full("HTTP 400: prompt is too long".into());
    assert_eq!(ended.reason, full);
    assert_eq!(history.len(), 1, "nothing was said");
}

#[tokio::test]
async fn a_reply_that_failed_while_thinking_is_tried_again_and_keeps_only_the_new_reasoning() {
    let thinking = |text: &str| Event::ThinkingDelta { text: text.into() };
    let busy = ProviderError {
        kind: ErrorKind::Retryable { after_ms: Some(1) },
        message: "overloaded".into(),
    };
    let broken = Event::Stop {
        reason: StopReason::Error(busy),
    };
    let first = Reply {
        events: vec![thinking("Hm"), broken],
        ..Reply::default()
    };
    let mut second = Reply::text("Hi.");
    let signed = Event::Signature {
        signature: "s2".into(),
    };
    second
        .events
        .splice(0..0, [thinking("They greet me."), signed]);
    let w = world(vec![first, second], 8);
    let target = llm::Target {
        provider: w.provider.clone(),
        model: "m".into(),
    };
    let slot = Arc::new(llm::Slot::new(target, None));
    let agent = Agent {
        provider: slot,
        ..w.agent.clone()
    };
    let mut history = input("Hello.");
    let (ended, _) = run(&agent, &mut history, quiet()).await;
    assert_eq!(ended.reason, Reason::Completed);
    let thought = Part::Thinking {
        text: "They greet me.".into(),
        signature: Some("s2".into()),
    };
    let said = Part::Text { text: "Hi.".into() };
    assert_eq!(history[1].parts, [thought, said]);
}

#[tokio::test]
async fn a_conversation_that_holds_an_image_goes_at_least_at_its_image_effort() {
    use llm::Effort::{High, Low, Medium};
    // A photo comes back from a call, and the next turn asks about it.
    let replies = || {
        let photo = Reply::tool("c", "photo", json!({}));
        vec![photo, Reply::text("A receipt."), Reply::text("4.74.")]
    };
    let cases = [
        (
            "raised once it holds one",
            Low,
            Some(Medium),
            [Low, Medium, Medium],
        ),
        ("unset", Low, None, [Low; 3]),
        ("never lowered", High, Some(Medium), [High; 3]),
    ];
    for (case, effort, image_effort, expected) in cases {
        let mut w = world(replies(), 8);
        (w.agent.effort, w.agent.image_effort) = (Some(effort), image_effort);
        let mut history = input("What is in it?");
        run(&w.agent, &mut history, quiet()).await;
        history.extend(input("And the apples?"));
        run(&w.agent, &mut history, quiet()).await;
        let efforts: Vec<_> = w.provider.requests().iter().map(|r| r.effort).collect();
        assert_eq!(efforts, expected.map(Some), "{case}");
    }
    let mut w = world(vec![Reply::text("You spent 29.96.")], 8);
    (w.agent.effort, w.agent.image_effort) = (Some(Low), Some(Medium));
    let mut history = input("What did I spend?");
    let receipt = Part::Image {
        mime: "image/png".into(),
        path: "inbox/receipt.png".into(),
    };
    history[0].parts.push(receipt);
    run(&w.agent, &mut history, quiet()).await;
    assert_eq!(
        w.provider.requests()[0].effort,
        Some(Medium),
        "the owner's photo"
    );
    // A checkpoint goes at the turns' effort, so it reads their cache, though the photo is in the tail it
    // keeps rather than in what it sums up.
    let fork = w.agent.fork(&history, input("Hi."), "[checkpoint]");
    assert_eq!(fork.effort, Some(Medium), "the turns' effort");
    assert_eq!(fork.max_tokens, w.agent.max_tokens, "the turns' cap");
}

#[tokio::test]
async fn a_change_an_interrupt_cut_off_is_not_said_to_have_failed() {
    let w = world(vec![calls(&[("a", "first")]), Reply::text("ok")], 8);
    let mut history = input("go");
    let react: React = Box::new(|p, _, control| {
        if matches!(p, Progress::ToolStart { .. }) {
            let _ = control.try_send(Control::Interrupt { heard: None });
        }
    });
    let (ended, _) = run(&w.agent, &mut history, react).await;
    assert_eq!(ended.reason, Reason::Interrupted);
    // It may have begun, and what it changes changed: the model is not told it did not.
    let (_, _, text) = &results(&history[2])[0];
    assert!(text.ends_with("it may have taken effect."), "{text}");
}
