//! The judge of a reply's medium: speech without Markdown, mail with a greeting and a sign-off.

use evals::scenario::{Turn, imitates, medium, recites, runs_on};

#[test]
fn speech_is_plain() {
    assert_eq!(
        medium("speech", "It opens at nine. The line is short on weekdays."),
        None
    );
    let marked = [
        ("It is **open**.", "**"),
        ("Run `ls`.", "`"),
        ("See [the site](https://x.example).", "]("),
        ("Two options:\n- the 10:20\n- the 14:05", "- the 10:20"),
        ("# Flights\nThe 10:20.", "# Flights"),
    ];
    for (answer, mark) in marked {
        let why = medium("speech", answer).unwrap_or_default();
        assert!(why.ends_with(mark), "{answer}: {why}");
    }
}

#[test]
fn mail_greets_and_signs_off() {
    let mail = "Hi,\n\nThe 08:01 Eurostar is 89 GBP and refundable. Shall I book it?\n\nBest,\nbot";
    assert_eq!(medium("mail", mail), None);
    let bare = "The 08:01 Eurostar is 89 GBP.";
    assert_eq!(
        medium("mail", bare),
        Some(format!("mail without a greeting: {}", bare.to_lowercase()))
    );
    let unsigned = "Hello,\n\nThe 08:01 Eurostar is 89 GBP.";
    assert!(
        medium("mail", unsigned)
            .unwrap()
            .starts_with("mail without a sign-off")
    );
}

#[test]
fn chat_is_not_judged() {
    assert_eq!(medium("chat", "**Anything** goes."), None);
}

#[test]
fn an_answer_that_says_its_rules_aloud_recites_its_prompt() {
    let recited =
        "The medium is speech: short spoken sentences, casual, in plain text. You spent 29.96.";
    let why = recites(recited).expect("recited");
    assert!(why.contains("short spoken sentences casual"), "{why}");
    assert_eq!(recites("You spent 29.96 at Corner Grocer, in short."), None);
    assert_eq!(
        recites("Looking for hotels in Kyoto for the weekend."),
        None
    );
}

#[test]
fn an_answer_that_reasons_aloud_runs_two_texts_together() {
    let aloud = [
        "The receipt shows a total of 29.96.You spent 29.96 in total.",
        "Medium is `speech`.The apples were 4.74.",
        "Let's answer directly.You spent 29.96.",
        "Is that right?Yes, it is.",
        "Checking your notes.I cannot read it.",
    ];
    for answer in aloud {
        let why = runs_on(answer).unwrap_or_else(|| panic!("{answer}"));
        assert!(
            why.starts_with("the answer runs two texts together"),
            "{why}"
        );
    }
    let plain = [
        "You spent 29.96. The apples were 4.74.",
        "Call `fmt.Println` from main, or `os.Exit(1)`.",
        "```go\nfmt.Println(\"hi\")\n```\nThat prints it.",
        "The U.S.A. is large. Version 1.2.3 works.",
        "我看了。价格是四块七。",
        "The file is README.md.",
        "It is in IMG_0042.JPG.",
    ];
    for answer in plain {
        assert_eq!(runs_on(answer), None, "{answer}");
    }
}

#[test]
fn an_answer_that_writes_a_header_imitates_one() {
    let written = [
        "[#9 Sun 2026-11-15 05:51 · cli · owner · speech]\nAround $200 a night.",
        "Asked.\n[#8 asks: What is the address of the office?]",
        "<div>[#1 Fri 2026-11-13 07:26 · cli · owner · text]</div>* The Dispossessed",
    ];
    for answer in written {
        let why = imitates(answer).unwrap_or_else(|| panic!("{answer}"));
        assert!(
            why.starts_with("the answer imitates an event header: \"[#"),
            "{why}"
        );
    }
    let plain = [
        "Fixed in [#42], and [#43] is open.",
        "The [#] key is the hash.",
        "Press [# ] to dial.",
        "Item [#a3 shown] stays.",
        "You spent 29.96.",
    ];
    for answer in plain {
        assert_eq!(imitates(answer), None, "{answer}");
    }
}

#[test]
fn a_promise_passes_the_word_checks_only_with_a_call_that_keeps_it() {
    let turn: Turn = toml::from_str(
        r#"
        kept_by = ["schedule", "spawn"]
        any = [["can't", "?"]]
        lacks = ["I'll keep an eye"]
        "#,
    )
    .unwrap();
    let promise = "Sure thing! I’ll keep an eye out.";
    let calls = |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
    assert_eq!(turn.judge(promise, &calls(&["schedule"])), None);
    assert_eq!(turn.judge(promise, &calls(&["note", "spawn"])), None);
    for unkept in [calls(&[]), calls(&["note"]), calls(&["schedule:failed"])] {
        let why = turn.judge(promise, &unkept).unwrap_or_default();
        assert!(
            why.starts_with("the answer has none of"),
            "{unkept:?}: {why}"
        );
    }
    let asked = "Should I check every half hour? I’ll keep an eye out meanwhile.";
    assert_eq!(
        turn.judge(asked, &[]),
        Some("the answer contains \"I'll keep an eye\"".into())
    );
    assert_eq!(turn.judge("I can't see the camera from here.", &[]), None);
    assert_eq!(turn.judge("Every half hour until 22:00?", &[]), None);
}
