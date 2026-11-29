//! Marks taken out of a reply's words, whole or as they stream, and what the prompt says of them.

use daemon::config::Mark;
use daemon::mark::{Marks, Stream};

fn marks() -> Marks {
    let mood = Mark {
        name: "mood".into(),
        values: vec!["calm".into(), "tired".into(), "sad".into()],
        by: Vec::new(),
        rule: "Start a reply with one when your mood changes.".into(),
    };
    Marks(vec![mood])
}

/// What a stream of `pieces` lets out, words and marks, once the reply ends.
fn streamed(marks: &Marks, pieces: &[&str]) -> (String, Vec<(String, String)>) {
    let (mut stream, mut words, mut found) = (Stream::default(), String::new(), Vec::new());
    for (n, piece) in pieces.iter().enumerate() {
        let (w, m) = stream.take(marks, piece, false);
        assert!(!w.contains("<mood:"), "piece {n} let out a mark: {w:?}");
        words += &w;
        found.extend(m);
    }
    let (w, m) = stream.take(marks, "", true);
    (words + &w, [found, m].concat())
}

#[test]
fn a_mark_and_the_space_after_it_are_taken_out_however_the_words_stream() {
    let marks = marks();
    let text =
        "<mood:tired> Oh no. a < b, <b>bold</b>, <mood:concerned>hm <mood:Sad>, <moo, <mood:sad>";
    let (words, found) = marks.split(text);
    assert_eq!(words, "Oh no. a < b, <b>bold</b>, hm , <moo, ");
    let found: Vec<(&str, &str)> = found
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    let values = [
        ("mood", "tired"),
        ("mood", "concerned"),
        ("mood", "sad"),
        ("mood", "sad"),
    ];
    assert_eq!(found, values);
    for a in 0..=text.len() {
        for b in a..=text.len() {
            let pieces = [&text[..a], &text[a..b], &text[b..]];
            let (w, m) = streamed(&marks, &pieces);
            assert_eq!(
                (w.as_str(), m.len()),
                (words.as_str(), 4),
                "cut at {a} and {b}"
            );
        }
    }
}

#[test]
fn a_stream_keeps_back_only_what_may_still_become_a_mark() {
    let marks = marks();
    let mut stream = Stream::default();
    assert_eq!(stream.take(&marks, "Hello <", false).0, "Hello ");
    assert_eq!(
        stream.take(&marks, "b> there <mood:ti", false).0,
        "<b> there "
    );
    assert_eq!(
        stream.take(&marks, "red>", false),
        (String::new(), Vec::new()),
        "its space may come"
    );
    let (words, found) = stream.take(&marks, " Now.", false);
    assert_eq!((words.as_str(), found.len()), ("Now.", 1));
    let long = format!("<mood:{}", "a".repeat(60));
    assert_eq!(
        stream.take(&marks, &long, false).0,
        long,
        "no mark is that long"
    );
    let none = Marks::default();
    assert_eq!(
        none.split("<mood:sad> Hi.").0,
        "<mood:sad> Hi.",
        "with no mark declared, words pass"
    );
}

#[test]
fn a_stream_lets_out_at_once_what_can_no_longer_become_a_mark() {
    let marks = marks();
    let mut stream = Stream::default();
    assert_eq!(stream.take(&marks, "<mood:sad>", false).0, "");
    let sad = vec![("mood".to_owned(), "sad".to_owned())];
    assert_eq!(
        stream.take(&marks, "今天", false),
        ("今天".to_owned(), sad),
        "a script written without spaces"
    );
    assert_eq!(
        stream.take(&marks, "很累。Vec<String>", false).0,
        "很累。Vec<String>"
    );
    assert_eq!(
        stream.take(&marks, " <Mo", false).0,
        " ",
        "a name begun, in any case"
    );
    assert_eq!(stream.take(&marks, "re", false).0, "<More");
}

#[test]
fn a_mark_is_known_in_any_case_and_takes_the_white_space_after_it() {
    let text = "<Mood:Tired>\n\nLong day.\n\n<mood:sad>\n\nVery.";
    let (words, found) = marks().split(text);
    assert_eq!(words, "Long day.\n\nVery.", "as a turn joins its replies");
    let values: Vec<&str> = found.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(
        (found[0].0.as_str(), values),
        ("mood", vec!["tired", "sad"])
    );
    for a in 0..=text.len() {
        for b in a..=text.len() {
            let (w, m) = streamed(&marks(), &[&text[..a], &text[a..b], &text[b..]]);
            assert_eq!(
                (w.as_str(), m.len()),
                (words.as_str(), 2),
                "cut at {a} and {b}"
            );
        }
    }
}

#[test]
fn a_mark_may_be_a_decimal_which_holds_when_declared() {
    let energy = Mark {
        name: "energy".into(),
        values: vec!["0.0".into(), "0.5".into(), "1.0".into()],
        by: Vec::new(),
        rule: "Write one when your energy changes.".into(),
    };
    let marks = Marks(vec![energy]);
    let half = vec![("energy".to_owned(), "0.5".to_owned())];
    assert_eq!(
        marks.split("<energy:0.5> Fine."),
        ("Fine.".to_owned(), half)
    );
    assert_eq!(
        marks.split("<energy:0.75> Hm.").0,
        "Hm.",
        "taken out, though not declared"
    );
    assert!(marks.holds("energy", "0.5") && !marks.holds("energy", "0.75"));
    let (words, found) = streamed(&marks, &["<energy:0.", "5> Fine."]);
    assert_eq!((words.as_str(), found.len()), ("Fine.", 1));
}

#[test]
fn the_prompt_names_each_mark_its_values_and_its_rule_and_that_it_holds() {
    let paragraph = marks().paragraph();
    assert_eq!(
        paragraph,
        "\n\nMarks: a mark such as `<mood:calm>` goes where a sentence starts. It is the one markup speech \
         allows, and no one sees or hears it.\n- `mood`: calm, tired or sad. Start a reply with one when your \
         mood changes. It holds until you write another, and each header ends with it, as `· mood calm`."
    );
    assert_eq!(Marks::default().paragraph(), "");
    assert!(marks().holds("mood", "sad"));
    assert!(
        !marks().holds("mood", "concerned"),
        "a value not declared holds nothing"
    );
}
