//! `note` on a scratch home: the line it appends, its numbering, and what it refuses.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agent::{Effect, Output, Tool};
use llm::Outcome;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tools::{Cite, Note, Turn};

/// A scratch home, and the turn the tool sees: its id, or why it may not write.
struct Scratch {
    home: PathBuf,
    turn: Arc<Mutex<Result<u64, String>>>,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let home = std::env::temp_dir().join(format!("bot-note-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("mind")).unwrap();
        let turn = Arc::new(Mutex::new(Ok(7)));
        Scratch { home, turn }
    }

    fn tool(&self) -> Note {
        let turn = self.turn.clone();
        let cite: Turn = Arc::new(move || {
            let turn = turn.lock().unwrap().clone()?;
            Ok(Cite {
                turn,
                event: turn + 2,
                to: "telegram:dm".into(),
            })
        });
        Note::new(&self.home, cite)
    }

    fn notebook(&self) -> String {
        std::fs::read_to_string(self.home.join("mind/notebook.md")).unwrap_or_default()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

async fn call(tool: &Note, args: Value) -> Output {
    tool.call(args, CancellationToken::new()).await
}

#[tokio::test]
async fn a_note_is_one_line_that_cites_its_event_and_route_and_a_pin_says_so() {
    let scratch = Scratch::new("line");
    let tool = scratch.tool();
    assert_eq!(tool.effect(), Effect::Change);
    let out = call(
        &tool,
        json!({"text": "Owner: prefers\nANA   when there is a choice."}),
    )
    .await;
    assert_eq!(
        (out.outcome, out.text.as_str(), out.settled),
        (Outcome::Ok, "n1", true)
    );
    let out = call(
        &tool,
        json!({"text": "Owner: sister is Mei, not May.", "pin": true}),
    )
    .await;
    assert_eq!(out.text, "n2");
    let lines: Vec<String> = scratch.notebook().lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let when = |line: &str| line.split(" · ").nth(1).unwrap().to_owned();
    assert_eq!(
        lines[0],
        format!(
            "- n1 · {} · #9 · telegram:dm · Owner: prefers ANA when there is a choice.",
            when(&lines[0])
        )
    );
    assert_eq!(
        lines[1],
        format!(
            "- n2 · {} · #9 · telegram:dm · pin · Owner: sister is Mei, not May.",
            when(&lines[1])
        )
    );
    assert!(jiff::civil::DateTime::strptime("%Y-%m-%d %H:%M", when(&lines[0])).is_ok());
    let mode = std::fs::metadata(scratch.home.join("mind/notebook.md"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[tokio::test]
async fn a_note_takes_the_number_after_the_highest_even_after_a_hand_edit() {
    let scratch = Scratch::new("number");
    let path = scratch.home.join("mind/notebook.md");
    std::fs::write(
        &path,
        "# Notebook\n- n3 · x · #1 · cli · a\n- n12 · x · #2 · cli · b\nprose\n",
    )
    .unwrap();
    let out = call(&scratch.tool(), json!({"text": "Owner: c."})).await;
    assert_eq!(out.text, "n13");
    let notes = tools::notes(&path).unwrap();
    let ids: Vec<u64> = notes.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [3, 12, 13]);
    assert!(
        tools::notes(&scratch.home.join("mind/none.md"))
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_note_takes_a_number_past_the_dreams_after_the_newest_were_deleted_by_hand() {
    let scratch = Scratch::new("cursor");
    // The dream got to n5, then the owner deleted n4 and n5: a new n4 would sit behind it, never dreamt or listed.
    std::fs::write(
        scratch.home.join("mind/notebook.md"),
        "- n3 · x · #1 · cli · a\n",
    )
    .unwrap();
    let cursor = json!({"note": 5, "seq": 40, "fails": 0}).to_string();
    std::fs::write(scratch.home.join("mind/dream.cursor"), cursor).unwrap();
    let out = call(&scratch.tool(), json!({"text": "Owner: c."})).await;
    assert_eq!(out.text, "n6");
}

#[tokio::test]
async fn a_note_goes_on_a_line_of_its_own_after_a_last_line_left_without_its_end() {
    let scratch = Scratch::new("end");
    let path = scratch.home.join("mind/notebook.md");
    std::fs::write(&path, "- n12 · x · #2 · cli · b").unwrap();
    let out = call(&scratch.tool(), json!({"text": "Owner: c."})).await;
    assert_eq!(out.text, "n13");
    let notes = tools::notes(&path).unwrap();
    let ids: Vec<u64> = notes.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [12, 13], "{}", scratch.notebook());
}

#[tokio::test]
async fn a_notebook_whose_last_character_a_crash_cut_in_two_still_reads() {
    let scratch = Scratch::new("torn");
    let path = scratch.home.join("mind/notebook.md");
    let mut torn = "- n1 · x · #1 · cli · a\n- n2 · x · #2 · cli · 東"
        .as_bytes()
        .to_vec();
    torn.pop();
    std::fs::write(&path, &torn).unwrap();
    let out = call(&scratch.tool(), json!({"text": "Owner: c."})).await;
    assert_eq!(out.text, "n3");
    let notes = tools::notes(&path).unwrap();
    let ids: Vec<u64> = notes.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, [1, 2, 3]);
    assert!(notes[1].1.ends_with("cli · �"), "{}", notes[1].1);
}

#[tokio::test]
async fn a_note_is_refused_when_the_turn_says_no_when_empty_or_long_and_past_four_a_turn() {
    let scratch = Scratch::new("refused");
    let tool = scratch.tool();
    *scratch.turn.lock().unwrap() = Err("This turn may not write.".into());
    let out = call(&tool, json!({"text": "Owner: a."})).await;
    assert_eq!(
        (out.outcome, out.text.as_str()),
        (Outcome::Error, "This turn may not write.")
    );
    *scratch.turn.lock().unwrap() = Ok(7);
    let out = call(&tool, json!({"text": " \n "})).await;
    assert_eq!(out.text, "A note needs text.");
    let out = call(&tool, json!({"text": "é".repeat(501)})).await;
    assert_eq!(
        out.text,
        "A note is at most 500 characters, and this one has 501: keep what was said."
    );
    assert!(call(&tool, json!({"text": "é".repeat(500)})).await.outcome == Outcome::Ok);
    for n in 2..=4 {
        assert_eq!(
            call(&tool, json!({"text": format!("Owner: {n}.")}))
                .await
                .text,
            format!("n{n}")
        );
    }
    let out = call(&tool, json!({"text": "Owner: five."})).await;
    assert_eq!(
        (out.outcome, out.text.as_str()),
        (Outcome::Error, "A turn writes at most 4 notes.")
    );
    *scratch.turn.lock().unwrap() = Ok(8);
    assert_eq!(
        call(&tool, json!({"text": "Owner: five."})).await.text,
        "n5",
        "a new turn"
    );
    let out = call(&tool, json!({"text": "Owner: x.", "when": "now"})).await;
    assert_eq!(out.outcome, Outcome::Error, "unknown arguments");
    assert_eq!(scratch.notebook().lines().count(), 5);
}
