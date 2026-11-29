//! Hooks: what a program outside the daemon can follow from the hub's frames.

mod common;

use std::path::Path;

use common::{Client, header, home, serve, text_of};
use evals::faux_provider::Reply;
use llm::Event;
use serde_json::{Value, json};

/// Declares the mood as a held mark in the home's config.
fn mood(home: &Path) {
    mood_by(home, "");
}

/// Declares the mood, which these channels may also set, as `"webui"`.
fn mood_by(home: &Path, by: &str) {
    let mark = format!(
        "\n[[mark]]\nname = \"mood\"\nvalues = [\"calm\", \"cheerful\", \"tired\", \"tense\", \"sad\"]\n\
         by = [{by}]\nrule = \"Start a reply with one when your mood changes.\"\n"
    );
    let config = home.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap() + &mark;
    std::fs::write(config, text).unwrap();
}

/// What each `state` frame among these says is held.
fn held(frames: &[Value]) -> Vec<Value> {
    let states = frames.iter().filter(|f| f["type"] == "state");
    states.map(|f| f["held"].clone()).collect()
}

/// The words the `delta` frames among these streamed.
fn streamed(frames: &[Value]) -> String {
    let deltas = frames.iter().filter(|f| f["type"] == "delta");
    deltas.map(|f| f["text"].as_str().unwrap()).collect()
}

/// What each `state` frame among these says the main agent is doing, and in which turn.
fn doing(frames: &[Value]) -> Vec<(Option<u64>, &str)> {
    let states = frames.iter().filter(|f| f["type"] == "state");
    states
        .map(|f| (f["turn"].as_u64(), f["now"].as_str().unwrap()))
        .collect()
}

/// What runs beside any turn, by each `state` frame among these.
fn beside(frames: &[Value]) -> Vec<Value> {
    let states = frames.iter().filter(|f| f["type"] == "state");
    states.map(|f| f["background"].clone()).collect()
}

#[tokio::test]
async fn every_channel_is_told_what_the_main_agent_is_doing_as_a_turn_goes() {
    let home = home("state-turn", &json!({"turns": [["hang"]]}));
    let mut look = Reply::tool("c1", "ps", json!({}));
    look.events.splice(
        0..0,
        [
            Event::ThinkingDelta {
                text: "They ask what runs.".into(),
            },
            Event::TextDelta {
                text: "Let me look.".into(),
            },
        ],
    );
    let (addr, _) = serve(&home.0, vec![look, Reply::text("Nothing runs.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    let now = cli.next().await;
    assert_eq!(doing(&[now]), [(None, "idle")], "a channel is told at once");
    cli.say("i1", "What runs?").await;
    let frames = cli
        .until(1, |f| f["type"] == "state" && f["now"] == "idle")
        .await;
    let turn = frames.iter().find(|f| f["type"] == "turn").unwrap()["turn"].as_u64();
    let phases = [
        "waiting", "thinking", "replying", "acting", "waiting", "replying",
    ];
    let mut told: Vec<(Option<u64>, &str)> = phases.into_iter().map(|now| (turn, now)).collect();
    told.push((None, "idle"));
    assert_eq!(doing(&frames), told);
    let done = frames.iter().position(|f| f["type"] == "done").unwrap();
    assert_eq!(frames.len(), done + 2, "it is idle once the turn is done");
}

#[tokio::test]
async fn a_checkpoint_and_the_dream_are_told_as_work_beside_the_turns() {
    let home = home("state-work", &json!({"turns": [["hang"]]}));
    let summary = "- (owner #1, 2026-11-26) The owner said hello.";
    let (addr, _) = serve(&home.0, vec![Reply::text("Hi."), Reply::text(summary)]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    assert_eq!(doing(&[cli.next().await]), [(None, "idle")]);
    cli.say("i1", "Hello.").await;
    cli.until(1, |f| f["type"] == "state" && f["now"] == "idle")
        .await;
    cli.say("c1", "/new").await;
    let frames = cli.until(2, |f| f["type"] == "state").await;
    assert_eq!(
        beside(&frames),
        [json!(["checkpoint"]), Value::Null],
        "{frames:#?}"
    );
    assert_eq!(
        doing(&frames),
        [(None, "idle"); 2],
        "no turn runs meanwhile"
    );
    cli.say("c2", "/dream").await;
    let frames = cli.until(2, |f| f["type"] == "state").await;
    assert_eq!(beside(&frames), [json!(["dream"]), Value::Null]);
}

#[tokio::test]
async fn a_mood_mark_is_taken_out_of_the_words_and_held_in_state_and_the_headers() {
    let home = home("mood-held", &json!({"turns": [["hang"]]}));
    mood(&home.0);
    // The mark comes in two deltas, and words that only look like marks stay.
    let mut sad = Reply::text("red> Oh no, a < b and <b>poor</b> Biscuit.");
    let start = Event::TextDelta {
        text: "<mood:ti".into(),
    };
    sad.events.insert(0, start);
    // A reply that ends in what might have become a mark lets it out at its end.
    let (addr, provider) = serve(&home.0, vec![sad, Reply::text("Good. <mood")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    assert_eq!(
        held(&[cli.next().await]),
        [json!({"mood": "calm"})],
        "it starts at the first"
    );
    cli.say("i1", "Biscuit is limping.").await;
    let frames = cli.until(1, |f| f["type"] == "done").await;
    let words = "Oh no, a < b and <b>poor</b> Biscuit.";
    assert_eq!(streamed(&frames), words);
    assert_eq!(frames.last().unwrap()["text"], words);
    let step = frames.iter().find(|f| f["type"] == "step").unwrap();
    assert_eq!(step["parts"][0]["text"], words, "{step}");
    let tired = |f: &Value| f["held"] == json!({"mood": "tired"});
    let told = frames.iter().position(tired).expect("the mood is told");
    let spoken = frames.iter().position(|f| f["type"] == "delta").unwrap();
    assert!(told < spoken, "before the words after it: {frames:#?}");
    cli.say("i2", "The vet says she is fine.").await;
    let frames = cli.until(1, |f| f["type"] == "done").await;
    assert_eq!(streamed(&frames), "Good. <mood");
    assert!(
        header(&provider, 0).ends_with(" · mood calm]"),
        "{}",
        header(&provider, 0)
    );
    assert!(
        header(&provider, 1).ends_with(" · mood tired]"),
        "{}",
        header(&provider, 1)
    );
    let request = &provider.requests()[1];
    let told = "- `mood`: calm, cheerful, tired, tense or sad. Start a reply with one when your mood changes. \
                It holds until you write another, and each header ends with it, as `· mood calm`.";
    assert!(request.system.contains(told), "{}", request.system);
    // The log keeps the reply as written, so the model sees its own mark.
    let said = text_of(&request.messages[request.messages.len() - 2]);
    assert!(said.starts_with("<mood:tired> Oh no"), "{said}");
}

#[tokio::test]
async fn a_mood_holds_only_from_a_turn_neither_tainted_nor_private() {
    let home = home("mood-clean", &json!({"turns": [["hang"]]}));
    mood(&home.0);
    let replies = vec![
        Reply::tool("c1", "read", json!({"path": "log/main.jsonl"})),
        Reply::text("<mood:sad> The log says so."),
        Reply::text("<mood:sad> Kept to us."),
        Reply::text("<mood:concerned> Hm."),
        Reply::tool(
            "c2",
            "message",
            json!({"to": "cli", "text": "<mood:tired> Sent."}),
        ),
        Reply::text("Done."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    let mut frames = vec![cli.next().await];
    cli.say("i1", "What does the log say?").await;
    frames.extend(cli.until(1, |f| f["type"] == "done").await);
    assert_eq!(
        frames.last().unwrap()["text"],
        "The log says so.",
        "read back, so tainted"
    );
    cli.command("/incognito").await;
    cli.say("i2", "Something private.").await;
    frames.extend(cli.until(1, |f| f["type"] == "done").await);
    assert_eq!(frames.last().unwrap()["text"], "Kept to us.");
    cli.command("/incognito off").await;
    cli.say("i3", "And now?").await;
    frames.extend(cli.until(1, |f| f["type"] == "done").await);
    assert_eq!(
        frames.last().unwrap()["text"],
        "Hm.",
        "a value not declared is taken out too"
    );
    cli.say("i4", "Pass it on.").await;
    frames.extend(cli.until(1, |f| f["type"] == "done").await);
    let sent = frames
        .iter()
        .find(|f| f["type"] == "message" && f["turn"].is_u64());
    assert_eq!(
        sent.unwrap()["parts"][0]["text"],
        "Sent.",
        "a message's words hold no mark, nor hold one"
    );
    let steps: Vec<String> = frames
        .iter()
        .filter(|f| f["type"] == "step")
        .map(Value::to_string)
        .collect();
    assert!(
        steps.iter().all(|s| !s.contains("<mood:")),
        "nor does a call's brief: {steps:#?}"
    );
    let calm = json!({"mood": "calm"});
    assert!(held(&frames).iter().all(|h| *h == calm), "{frames:#?}");
    assert!(
        header(&provider, 3).ends_with(" · mood calm]"),
        "{}",
        header(&provider, 3)
    );
}

#[tokio::test]
async fn a_reminder_the_model_set_carries_no_mark_when_it_fires() {
    let home = home("mood-say", &json!({"turns": []}));
    mood(&home.0);
    let at = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(2);
    let say = "<mood:cheerful> Bring milk.";
    let set = json!({"name": "milk", "when": format!("at {at}"), "say": say});
    let replies = vec![
        Reply::tool("c1", "schedule", set),
        Reply::text("I will remind you."),
    ];
    let (addr, _) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Remind me in two seconds to bring milk.")
        .await;
    cli.until(1, |f| f["type"] == "done").await;
    let said = cli.until(1, |f| f["type"] == "message").await;
    assert_eq!(said.last().unwrap()["parts"][0]["text"], "Bring milk.");
}

#[tokio::test]
async fn an_agent_is_told_what_was_said_without_its_marks() {
    let say = json!({"update": {"sessionUpdate": "agent_message_chunk",
                     "content": {"type": "text", "text": "Ok."}}});
    let home = home("mood-context", &json!({"turns": [[say]]}));
    mood(&home.0);
    let replies = vec![
        Reply::text("<mood:tense> Which date?"),
        Reply::tool(
            "c1",
            "spawn",
            json!({"task": "Book it.", "title": "Booking"}),
        ),
        Reply::text("Booking."),
        Reply::text("It is booked."),
    ];
    let (addr, _) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Book a table.").await;
    cli.until(1, |f| f["type"] == "done").await;
    cli.say("i2", "Friday.").await;
    cli.until(2, |f| f["type"] == "done").await;
    let sent = std::fs::read_to_string(home.0.join("workspace/a1/record.jsonl")).unwrap();
    assert!(
        sent.contains(r"assistant: Which date?\nowner: Friday."),
        "{sent}"
    );
}

#[tokio::test]
async fn a_program_the_mark_names_sets_the_mood_and_no_one_else_does() {
    let home = home("mood-set", &json!({"turns": [["hang"]]}));
    mood_by(&home.0, "\"webui\"");
    let (addr, provider) = serve(&home.0, vec![Reply::text("Hi.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    let mut engine = Client::connect_as(addr, &home.0, "webui", None).await;
    assert_eq!(
        held(&[cli.next().await, engine.next().await]),
        vec![json!({"mood": "calm"}); 2]
    );
    let hold = |value: &str| json!({"type": "hold", "mark": "mood", "value": value});
    engine.send(hold("tired")).await;
    assert_eq!(
        held(&[cli.next().await]),
        [json!({"mood": "tired"})],
        "every channel is told"
    );
    assert_eq!(held(&[engine.next().await]), [json!({"mood": "tired"})]);
    cli.send(hold("sad")).await;
    assert_eq!(
        cli.next().await["code"],
        "refused",
        "a channel the mark does not name"
    );
    engine.send(hold("concerned")).await;
    assert_eq!(
        engine.next().await["code"],
        "refused",
        "a value not declared"
    );
    cli.command("/incognito").await;
    engine.send(hold("sad")).await;
    let refused = engine.until(1, |f| f["type"] == "error").await;
    assert_eq!(
        refused.last().unwrap()["code"],
        "refused",
        "while incognito is on"
    );
    cli.command("/incognito off").await;
    cli.say("i1", "Hello.").await;
    let frames = cli.until(1, |f| f["type"] == "done").await;
    assert!(
        held(&frames).iter().all(|h| *h == json!({"mood": "tired"})),
        "{frames:#?}"
    );
    assert!(
        header(&provider, 0).ends_with(" · mood tired]"),
        "{}",
        header(&provider, 0)
    );
}

#[tokio::test]
async fn a_turn_that_only_marked_its_mood_still_says_why_it_stopped() {
    let home = home("mood-stopped", &json!({"turns": []}));
    mood(&home.0);
    let read = |n: usize| Reply::tool(&format!("c{n}"), "read", json!({"path": "notes.txt"}));
    let mut replies: Vec<Reply> = (0..8).map(read).collect();
    let tense = Event::TextDelta {
        text: "<mood:tense>".into(),
    };
    replies[0].events.insert(0, tense.clone());
    let cut = Reply {
        events: vec![
            tense,
            Event::Stop {
                reason: llm::StopReason::Length,
            },
        ],
        ..Reply::default()
    };
    replies.push(cut);
    let (addr, _) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Keep reading.").await;
    let done = cli.until(1, |f| f["type"] == "done").await.pop().unwrap();
    assert_eq!(done["reason"], "limit");
    let limit = done["text"].as_str().unwrap();
    assert!(limit.starts_with("I stopped at my step limit"), "{done}");
    cli.say("i2", "Tell me everything.").await;
    let done = cli.until(1, |f| f["type"] == "done").await.pop().unwrap();
    assert_eq!(
        done["text"],
        "I was cut off at my length limit; ask me to go on for the rest."
    );
}

#[tokio::test]
async fn a_resuming_channel_is_told_the_state_after_what_it_missed() {
    let home = home("state-resumed", &json!({"turns": []}));
    let (addr, _) = serve(&home.0, vec![Reply::text("Hello.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Hi.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let mut again = Client::resume(addr, &home.0, 0).await;
    let frames = again.until(1, |f| f["type"] == "state").await;
    // The state carries the last record's number: ahead of what is replayed, a resume from it skips them.
    let kinds: Vec<&str> = frames.iter().map(|f| f["type"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"done"), "{kinds:?}");
}

#[tokio::test]
async fn a_decimal_mark_holds_as_a_word_does() {
    let home = home("mark-decimal", &json!({"turns": []}));
    let energy = "\n[[mark]]\nname = \"energy\"\nvalues = [\"0.0\", \"0.5\", \"1.0\"]\n\
                  rule = \"Write one when your energy changes.\"\n";
    let config = home.0.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap() + energy;
    std::fs::write(config, text).unwrap();
    let replies = vec![Reply::text("<energy:0.5> Halfway."), Reply::text("Still.")];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    assert_eq!(held(&[cli.next().await]), [json!({"energy": "0.0"})]);
    cli.say("i1", "How are you?").await;
    let frames = cli.until(1, |f| f["type"] == "done").await;
    assert_eq!(frames.last().unwrap()["text"], "Halfway.");
    assert!(
        held(&frames).contains(&json!({"energy": "0.5"})),
        "{frames:#?}"
    );
    cli.say("i2", "And now?").await;
    cli.until(1, |f| f["type"] == "done").await;
    let system = &provider.requests()[1].system;
    assert!(system.contains("- `energy`: 0.0, 0.5 or 1.0."), "{system}");
    let last = header(&provider, 1);
    assert!(last.ends_with(" · energy 0.5]"), "{last}");
}
