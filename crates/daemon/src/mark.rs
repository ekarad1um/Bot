//! Marks the model writes in its replies, as `<mood:tired>`: taken out of every frame's words, with what a
//! held one holds.

use std::collections::BTreeMap;

use crate::config::Mark;

/// The longest a mark's name or value may be, which bounds what a delta keeps back while a mark may come.
const WORD: usize = 24;

/// The marks a text held, in order, each as its name and value.
pub type Found = Vec<(String, String)>;

/// The marks the config declares.
#[derive(Debug, Default)]
pub struct Marks(pub Vec<Mark>);

/// Whether `text` may be a mark's name or value: a lowercase word of letters, digits, `_`, `-` or `.`, so a
/// value may be a decimal, as `0.5`.
pub fn word(text: &str) -> bool {
    let letter = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-.".contains(&b);
    (1..=WORD).contains(&text.len()) && text.bytes().all(letter)
}

impl Marks {
    /// What the prompt says of them, as a paragraph after base.md; nothing with none.
    pub fn paragraph(&self) -> String {
        let Some(first) = self.0.first() else {
            return String::new();
        };
        let mut text = format!(
            "\n\nMarks: a mark such as `<{}:{}>` goes where a sentence starts. It is the one markup speech allows, \
             and no one sees or hears it.",
            first.name, first.values[0]
        );
        for mark in &self.0 {
            let (name, start, all) = (&mark.name, &mark.values[0], mark.values.join(", "));
            let all = all
                .rsplit_once(", ")
                .map_or(all.clone(), |(a, b)| format!("{a} or {b}"));
            text += &format!(
                "\n- `{name}`: {all}. {} It holds until you write another, and each header ends with it, as \
                 `· {name} {start}`.",
                mark.rule
            );
        }
        text
    }

    /// `text` with its marks taken out, each with the white space after it, as between a turn's replies,
    /// and the marks in order, as a name and a value. A value not declared makes a mark too, which holds
    /// nothing.
    pub fn split(&self, text: &str) -> (String, Found) {
        let (mut words, mut marks, mut from, mut at) = (String::new(), Vec::new(), 0, 0);
        while let Some(i) = text[at..].find('<') {
            at += i + 1;
            if let Some((mark, len)) = self.at(&text[at - 1..]) {
                words += &text[from..at - 1];
                marks.push(mark);
                at = text.len() - text[at + len - 1..].trim_start().len();
                from = at;
            }
        }
        (words + &text[from..], marks)
    }

    /// The mark `text` starts with, in any case, and its length.
    fn at(&self, text: &str) -> Option<((String, String), usize)> {
        let end = text.bytes().take(2 * WORD + 3).position(|b| b == b'>')?;
        let lower = text[1..end].to_lowercase();
        let (name, value) = lower.split_once(':')?;
        let named = self.0.iter().any(|m| m.name == name);
        (named && word(value)).then(|| ((name.to_owned(), value.to_owned()), end + 1))
    }

    /// Whether `tail`, from a `<`, may still become a mark, or is one that only white space has followed.
    fn open(&self, tail: &str) -> bool {
        let (lower, mark) = (tail.to_lowercase(), self.split(tail).0.is_empty());
        mark || self.0.iter().any(|m| {
            let head = format!("<{}:", m.name);
            head.starts_with(&lower) || lower.strip_prefix(&head).is_some_and(word)
        })
    }

    /// Whether `value` is one of what `name` may hold.
    pub fn holds(&self, name: &str, value: &str) -> bool {
        let mark = self.0.iter().find(|m| m.name == name);
        mark.is_some_and(|m| m.values.iter().any(|v| v == value))
    }

    /// Whether `channel` may set what the mark `name` holds.
    pub fn by(&self, name: &str, channel: &str) -> bool {
        let mark = self.0.iter().find(|m| m.name == name);
        mark.is_some_and(|m| m.by.iter().any(|c| c == channel))
    }

    /// Each held mark at its first value, where it starts.
    pub fn first(&self) -> BTreeMap<String, String> {
        let first = |m: &Mark| (m.name.clone(), m.values[0].clone());
        self.0.iter().map(first).collect()
    }
}

/// A reply's words as they stream, with its marks taken out. From its last `<`, what may still become a mark,
/// or one that only white space has followed, waits for the next delta; anything else goes at once.
#[derive(Debug, Default)]
pub struct Stream {
    kept: String,
    /// The segment of the reply whose words are kept.
    pub seg: u32,
}

impl Stream {
    /// What came, after what was kept, as the words that may go out now and the marks they held; at the
    /// reply's `end`, all of it.
    pub fn take(&mut self, marks: &Marks, delta: &str, end: bool) -> (String, Found) {
        self.kept += delta;
        let tail = self.kept.rfind('<').map_or("", |at| &self.kept[at..]);
        let keep = usize::from(!end && marks.open(tail)) * tail.len();
        let kept = self.kept.split_off(self.kept.len() - keep);
        marks.split(&std::mem::replace(&mut self.kept, kept))
    }
}
