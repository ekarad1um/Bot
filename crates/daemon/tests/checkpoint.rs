//! Where a checkpoint cuts, as properties over random contexts: whole turns go, so no tool call is parted
//! from its result; a turn that has not ended stays; what stays fits; no private turn reaches the fork.

use std::collections::BTreeSet;

use daemon::checkpoint::cut;
use daemon::log::Meta;
use llm::{Message, Outcome, Part, Role, ToolCall};
use serde_json::json;

/// A small deterministic generator, so a failure replays from its seed.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn said(role: Role, bytes: usize) -> Message {
    let text = "x".repeat(bytes);
    Message {
        role,
        parts: vec![Part::Text { text }],
    }
}

/// A random context: maybe a checkpoint first, then turns, some private from some message on, as a steer said
/// while incognito makes them, the newest maybe not ended. With it, each turn's size in tokens as the cut counts it.
struct Context {
    history: Vec<Message>,
    meta: Vec<Meta>,
    tokens: Vec<(u64, usize)>,
    open: Option<u64>,
}

fn context(rng: &mut Rng) -> Context {
    let (mut history, mut meta, mut tokens) = (Vec::new(), Vec::new(), Vec::new());
    if rng.below(2) == 0 {
        history.push(said(Role::User, 400));
        let (seq, turn, private) = (0, 0, false);
        meta.push(Meta { seq, turn, private });
    }
    let (turns, mut seq) = (1 + rng.below(8), 1);
    for n in 1..=turns {
        let turn = 100 + n;
        let private_from = match rng.below(4) {
            0 => rng.below(4),
            _ => u64::MAX,
        };
        let (mut size, mut at) = (0, 0);
        let mut push = |message: Message, bytes: usize| {
            size += bytes / 4;
            history.push(message);
            let private = at >= private_from;
            meta.push(Meta { seq, turn, private });
            (seq, at) = (seq + 1, at + 1);
        };
        let bytes = 40 * (1 + rng.below(400)) as usize;
        push(said(Role::User, bytes), bytes);
        for call in 0..rng.below(3) {
            let id = format!("t{turn}c{call}");
            let args = json!({"path": "x"});
            let call = ToolCall {
                id: id.clone(),
                name: "read".into(),
                args,
                signature: None,
            };
            let bytes = call.args.to_string().len();
            let calling = Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall(call)],
            };
            push(calling, bytes);
            let bytes = 40 * (1 + rng.below(400)) as usize;
            let result = Message {
                role: Role::User,
                parts: vec![Part::ToolResult {
                    call_id: id,
                    text: "y".repeat(bytes),
                    outcome: Outcome::Ok,
                }],
            };
            push(result, bytes);
        }
        let bytes = 40 * (1 + rng.below(50)) as usize;
        push(said(Role::Assistant, bytes), bytes);
        tokens.push((turn, size));
    }
    let open = (rng.below(3) == 0).then_some(100 + turns);
    Context {
        history,
        meta,
        tokens,
        open,
    }
}

/// The ids of the calls in some messages, and of the results.
fn calls_and_results(messages: &[Message]) -> (Vec<String>, Vec<String>) {
    let (mut calls, mut results) = (Vec::new(), Vec::new());
    for part in messages.iter().flat_map(|m| &m.parts) {
        match part {
            Part::ToolCall(call) => calls.push(call.id.clone()),
            Part::ToolResult { call_id, .. } => results.push(call_id.clone()),
            _ => {}
        }
    }
    (calls, results)
}

#[test]
fn a_cut_takes_whole_ended_turns_keeps_what_fits_and_sends_no_private_turn() {
    for seed in 1..=3000u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let c = context(&mut rng);
        let keep = [0, 500, 2000, 8000][rng.below(4) as usize];
        let size = |turn: u64| c.tokens.iter().find(|(t, _)| *t == turn).unwrap().1;
        let total: usize = c.tokens.iter().map(|(_, s)| s).sum();
        let Some(cut) = cut(&c.history, &c.meta, keep, c.open) else {
            let only_open = c.tokens.len() == 1 && c.open.is_some();
            assert!(
                total <= keep || only_open,
                "seed {seed}: nothing went, though {total} > {keep}"
            );
            continue;
        };
        let replaced = cut.replaced;
        assert!(replaced > 0, "seed {seed}");
        if replaced < c.history.len() {
            let (last, next) = (c.meta[replaced - 1].turn, c.meta[replaced].turn);
            assert_ne!(last, next, "seed {seed}: the cut parts a turn");
        }
        assert!(
            c.meta[..replaced].iter().all(|m| Some(m.turn) != c.open),
            "seed {seed}: an open turn went"
        );
        let first = c.meta.iter().find(|m| m.turn != 0).unwrap().seq;
        assert_eq!(
            (cut.from, cut.through),
            (first, c.meta[replaced - 1].seq),
            "seed {seed}"
        );
        for side in [&c.history[..replaced], &c.history[replaced..]] {
            let (calls, results) = calls_and_results(side);
            assert_eq!(calls, results, "seed {seed}: a call parted from its result");
        }
        let stays: BTreeSet<u64> = c.meta[replaced..].iter().map(|m| m.turn).collect();
        let kept: usize = stays.iter().map(|&t| size(t)).sum();
        let only_open = stays.iter().all(|&t| Some(t) == c.open);
        assert!(
            kept <= keep || only_open,
            "seed {seed}: {kept} stays, over {keep}"
        );
        let newest_gone = c.meta[replaced - 1].turn;
        assert!(
            kept + size(newest_gone) > keep,
            "seed {seed}: a turn that fit went"
        );
        let private: BTreeSet<u64> = c
            .meta
            .iter()
            .filter(|m| m.private)
            .map(|m| m.turn)
            .collect();
        let sent: Vec<&Message> = c.history[..replaced]
            .iter()
            .zip(&c.meta)
            .filter(|(_, m)| !private.contains(&m.turn))
            .map(|(message, _)| message)
            .collect();
        assert_eq!(
            cut.messages.iter().collect::<Vec<_>>(),
            sent,
            "seed {seed}: private turns stay out"
        );
        let (calls, results) = calls_and_results(&cut.messages);
        assert_eq!(
            calls, results,
            "seed {seed}: the fork sends a call without its result"
        );
    }
}

#[test]
fn reasoning_and_its_signatures_count_toward_what_a_cut_keeps() {
    // Gemini sends every reply's reasoning back as a signature, which it counts as input: signatures can
    // outweigh the words several times over.
    let call = |signature: Option<String>| {
        let args = json!({"path": "x"});
        let (id, name) = ("c1".to_owned(), "read".to_owned());
        Part::ToolCall(ToolCall {
            id,
            name,
            args,
            signature,
        })
    };
    let big = "s".repeat(40_000);
    let reasoned = [
        Part::Thinking {
            text: String::new(),
            signature: Some(big.clone()),
        },
        Part::Thinking {
            text: big.clone(),
            signature: None,
        },
        Part::Redacted { data: big.clone() },
        call(Some(big.clone())),
    ];
    for part in reasoned {
        let reply = Message {
            role: Role::Assistant,
            parts: vec![part.clone(), Part::Text { text: "ok".into() }],
        };
        let history = vec![
            said(Role::User, 40),
            reply,
            said(Role::User, 40),
            said(Role::Assistant, 40),
        ];
        let meta = [(1, 101), (2, 101), (3, 102), (4, 102)];
        let meta: Vec<Meta> = meta
            .iter()
            .map(|&(seq, turn)| Meta {
                seq,
                turn,
                private: false,
            })
            .collect();
        let cut = cut(&history, &meta, 8000, None);
        assert_eq!(cut.map(|c| c.replaced), Some(2), "{part:?}");
    }
}
