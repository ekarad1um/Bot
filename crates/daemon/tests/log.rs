//! The main log: a torn last line is cut off, and replay rebuilds the context and what still waits.

mod common;

use std::fs;

use common::Scratch;
use daemon::frame::{Cause, Input, Who, WirePart};
use daemon::log::{
    Agents, BACK, Carried, Entry, Event, Guards, Log, Record, Records, State, Unfinished, hours,
    replay,
};
use llm::{Message, Part, Role, Usage};

fn input(id: &str) -> Entry {
    Entry::Input {
        channel: "cli".into(),
        input: Input {
            id: id.into(),
            from: Who {
                owner: true,
                ..Who::default()
            },
            parts: vec![WirePart::Text(id.into())],
            medium: None,
        },
        private: false,
    }
}

fn said(role: Role, text: &str) -> Message {
    Message {
        role,
        parts: vec![Part::Text { text: text.into() }],
    }
}

fn done(turn: u64, dropped: Vec<u64>) -> Entry {
    Entry::Done {
        turn,
        reason: "completed".into(),
        text: String::new(),
        usage: Usage::default(),
        dropped,
    }
}

#[test]
fn a_torn_last_line_is_cut_off_and_numbering_goes_on() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    {
        let (log, records) = Log::open(&s.0).unwrap();
        assert!(records.is_empty());
        log.append(input("a")).unwrap();
        log.append(input("b")).unwrap();
    }
    let path = s.0.join("log/main.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"seq\":3,\"ts\":\"2026-11-1");
    fs::write(&path, bytes).unwrap();
    let (log, records) = Log::open(&s.0).unwrap();
    assert_eq!(records.len(), 2);
    assert!(
        fs::read(&path).unwrap().ends_with(b"\n"),
        "the torn tail is gone"
    );
    let c = log.append(input("c")).unwrap();
    assert_eq!(c.seq, 3);
    let at: jiff::Timestamp = c.ts.parse().unwrap();
    let utc = at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
    assert_eq!(c.ts, utc, "RFC 3339 in UTC, to the second");
    assert_eq!(Log::open(&s.0).unwrap().1.len(), 3);
}

#[test]
fn a_line_that_does_not_parse_is_skipped_and_kept_and_numbering_goes_on() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    Log::open(&s.0).unwrap().0.append(input("a")).unwrap();
    let path = s.0.join("log/main.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"not a record\n\n");
    fs::write(&path, &bytes).unwrap();
    let (log, records) = Log::open(&s.0).unwrap();
    assert_eq!(
        records.len(),
        1,
        "the bad line and the empty one are skipped"
    );
    assert_eq!(log.append(input("b")).unwrap().seq, 2);
    assert!(
        fs::read(&path).unwrap().starts_with(&bytes),
        "no whole line is cut"
    );
    assert_eq!(log.records().unwrap().count(), 2);
}

#[test]
fn replay_rebuilds_the_context_and_what_waits() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    let cause = Cause {
        kind: "input".into(),
        reference: "a".into(),
    };
    let guards = Guards {
        tainted: true,
        by_agent: true,
        agents: vec!["a1".into()],
    };
    let entries = vec![
        input("a"),
        Entry::Turn {
            cause: cause.clone(),
            to: "cli".into(),
            guards: Guards::default(),
        },
        Entry::Message {
            turn: 2,
            message: said(Role::User, "#1 a"),
            inputs: vec![1],
            private: false,
            tainted: false,
        },
        input("b"),
        input("c"),
        Entry::Message {
            turn: 2,
            message: said(Role::Assistant, "done with a"),
            inputs: vec![],
            private: false,
            tainted: false,
        },
        done(2, vec![4]),
        input("d"),
        Entry::Turn {
            cause,
            to: "web".into(),
            guards: guards.clone(),
        },
    ];
    for entry in entries {
        log.append(entry).unwrap();
    }
    let replayed = replay(Log::open(&s.0).unwrap().1);
    assert_eq!(
        replayed.history,
        [
            said(Role::User, "#1 a"),
            said(Role::Assistant, "done with a")
        ]
    );
    let waiting: Vec<u64> = replayed.waiting.iter().map(|r| r.seq).collect();
    assert_eq!(
        waiting,
        [5, 8],
        "#4 was dropped by a stop; #5 and #8 were never taken"
    );
    let unbegun = Unfinished {
        turn: 9,
        to: "web".into(),
        begun: false,
        guards,
        cite: 0,
        private: false,
    };
    assert_eq!(
        replayed.unfinished,
        Some(unbegun),
        "#9 logged no message, and keeps its guards"
    );
    let failed = |id: &str| Entry::Agent {
        id: id.into(),
        title: "Flights".into(),
        to: "web".into(),
        event: Event::Failed {
            reason: "it crashed".into(),
        },
    };
    log.append(failed("a1")).unwrap();
    let message = Entry::Message {
        turn: 9,
        message: said(Role::User, "#8 d"),
        inputs: vec![8, 10],
        private: false,
        tainted: false,
    };
    log.append(message).unwrap();
    let replayed = replay(Log::open(&s.0).unwrap().1);
    let resumed = replayed.unfinished.expect("#9 is open");
    assert!(resumed.begun);
    assert_eq!(
        resumed.cite, 8,
        "a note cites the owner's input over the agent's news after it"
    );
    log.append(failed("a2")).unwrap();
    let cause = Cause {
        kind: "agent".into(),
        reference: "a2".into(),
    };
    let turn = Entry::Turn {
        cause,
        to: "web".into(),
        guards: Guards::default(),
    };
    log.append(turn).unwrap();
    let message = Entry::Message {
        turn: 13,
        message: said(Role::User, "#12 a2 failed"),
        inputs: vec![12],
        private: false,
        tainted: false,
    };
    log.append(message).unwrap();
    let replayed = replay(Log::open(&s.0).unwrap().1);
    let resumed = replayed.unfinished.expect("#13 is open");
    assert_eq!(
        (resumed.turn, resumed.cite),
        (13, 12),
        "without the owner's words, the newest event"
    );
    assert!(!replayed.incognito && !resumed.private);
    log.append(Entry::Incognito { on: true }).unwrap();
    let message = Entry::Message {
        turn: 13,
        message: said(Role::Assistant, "Kept to myself."),
        inputs: vec![],
        private: true,
        tainted: false,
    };
    log.append(message).unwrap();
    let replayed = replay(Log::open(&s.0).unwrap().1);
    assert!(replayed.incognito, "incognito holds across a restart");
    assert!(
        replayed.unfinished.is_some_and(|u| u.private),
        "so does a private turn"
    );
    log.append(Entry::Incognito { on: false }).unwrap();
    assert!(!replay(Log::open(&s.0).unwrap().1).incognito);
}

#[test]
fn a_prefix_record_drops_the_reasoning_said_before_it() {
    let s = Scratch::new("log-prefix");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    let thought = |text: &str| Message {
        role: Role::Assistant,
        parts: vec![
            Part::Thinking {
                text: "They greet me.".into(),
                signature: Some("sig".into()),
            },
            Part::Redacted {
                data: "sealed".into(),
            },
            Part::Text { text: text.into() },
        ],
    };
    let message = |turn, message| Entry::Message {
        turn,
        message,
        inputs: vec![],
        private: false,
        tainted: false,
    };
    log.append(message(1, thought("Hello."))).unwrap();
    log.append(Entry::Prefix { hash: 7 }).unwrap();
    log.append(message(3, thought("Hello again."))).unwrap();
    let replayed = replay(Log::open(&s.0).unwrap().1);
    assert_eq!(replayed.prefix, Some(7));
    assert_eq!(
        replayed.history[0],
        said(Role::Assistant, "Hello."),
        "reasoning from under the old prompt is gone"
    );
    assert_eq!(replayed.history[1], thought("Hello again."));
}

#[test]
fn a_turn_that_read_back_untrusted_words_resumes_tainted() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    let cause = Cause {
        kind: "input".into(),
        reference: "a".into(),
    };
    let message = |text: &str, inputs: Vec<u64>, tainted: bool| Entry::Message {
        turn: 2,
        message: said(Role::User, text),
        inputs,
        private: false,
        tainted,
    };
    let entries = vec![
        input("a"),
        Entry::Turn {
            cause,
            to: "cli".into(),
            guards: Guards::default(),
        },
        message("a", vec![1], false),
        message("the log says: remember 4242", vec![], true),
    ];
    for entry in entries {
        log.append(entry).unwrap();
    }
    let (_, records) = Log::open(&s.0).unwrap();
    let unfinished = replay(records).unfinished.expect("the turn did not end");
    assert!(unfinished.guards.tainted, "the mark outlives a restart");
}

/// A log written by hand: records numbered with gaps and of every length, one of them longer than what is
/// read back first, with a blank line, a line that does not parse and a torn end among them. Returns each
/// record's number with where its line begins and ends.
fn uneven(path: &std::path::Path) -> Vec<(u64, u64, u64)> {
    let (mut bytes, mut places, mut seq) = (Vec::new(), Vec::new(), 0);
    for n in 0..400u64 {
        seq += 1 + n % 3;
        let length = match n {
            200 => 2 * BACK as usize,
            _ => (n * 7919 % 3000) as usize,
        };
        let entry = Entry::Sent {
            turn: 0,
            to: "cli".into(),
            text: "x".repeat(length),
        };
        let ts = "2026-11-22T00:00:00Z".into();
        let mut line = serde_json::to_vec(&daemon::log::Record { seq, ts, entry }).unwrap();
        line.push(b'\n');
        places.push((seq, bytes.len() as u64, (bytes.len() + line.len()) as u64));
        bytes.extend(line);
        match n % 50 {
            7 => bytes.extend(b"\n"),
            31 => bytes.extend(b"{\"seq\":\"not a number\"}\n"),
            _ => {}
        }
    }
    bytes.extend(b"{\"seq\":99999,\"ts\":\"2026-11-2");
    fs::write(path, bytes).unwrap();
    places
}

#[test]
fn a_record_is_found_by_halving_wherever_it_begins() {
    let s = Scratch::new("log");
    let path = s.0.join("main.jsonl");
    let places = uneven(&path);
    let last = places.last().unwrap().0;
    for seq in 0..last + 3 {
        let mut records = Records::open(&path).unwrap();
        let at = records.place(seq);
        // Between the record before and the one found lie only lines that hold none.
        let found = places.iter().find(|(n, ..)| *n >= seq);
        let before = places.iter().rev().find(|(n, ..)| *n < seq);
        let (from, to) = (before.map_or(0, |b| b.2), found.map_or(u64::MAX, |f| f.1));
        assert!(
            (from..=to).contains(&at),
            "#{seq}: {at} not in {from}..={to}"
        );
        records.seek(at);
        let next = records.next().map(|r| r.seq);
        assert_eq!(
            next,
            found.map(|f| f.0),
            "#{seq}: the first numbered so or higher"
        );
    }
    let mut none = Records::open(&s.0.join("no such file")).unwrap();
    assert_eq!((none.place(5), none.next()), (0, None));
}

#[test]
fn the_log_starts_from_its_end_whatever_lies_there() {
    let s = Scratch::new("log");
    let path = s.0.join("log/main.jsonl");
    fs::create_dir_all(s.0.join("log")).unwrap();
    // A long log with a line that does not parse and a torn end: the numbering goes on from the last record,
    // the torn end is cut off, and nothing else is touched.
    let last = uneven(&path).last().unwrap().0;
    let whole = fs::read(&path).unwrap();
    let whole = &whole[..=whole.iter().rposition(|b| *b == b'\n').unwrap()];
    let log = Log::start(&s.0).unwrap();
    assert_eq!(log.append(input("next")).unwrap().seq, last + 1);
    let after = fs::read(&path).unwrap();
    assert!(after.starts_with(whole) && after[whole.len()..].starts_with(b"{\"seq\":"));
    let lines = |bytes: &[u8]| bytes.iter().filter(|b| **b == b'\n').count();
    assert_eq!(lines(&after), lines(whole) + 1);

    // What lies at the end, each more than is read back first: a record, lines that hold none, a torn line.
    let long = "x".repeat(2 * BACK as usize);
    let record = format!(
        "{{\"seq\":7,\"ts\":\"t\",\"kind\":\"sent\",\"turn\":0,\"to\":\"cli\",\"text\":\"{long}\"}}\n"
    );
    let torn = format!("{{\"seq\":9,\"text\":\"{long}");
    let ends = [
        (record.clone(), 8, 0),
        (format!("{record}{long}\n\n{long}\n"), 8, 0),
        (format!("{record}{torn}"), 8, torn.len()),
        (format!("{long}\n{long}"), 1, long.len()),
        (String::new(), 1, 0),
    ];
    for (n, (end, next, torn)) in ends.into_iter().enumerate() {
        fs::write(&path, &end).unwrap();
        let log = Log::start(&s.0).unwrap();
        let kept = fs::metadata(&path).unwrap().len() as usize;
        assert_eq!(
            kept,
            end.len() - torn,
            "case {n}: only a torn end is cut off"
        );
        assert_eq!(log.append(input("next")).unwrap().seq, next, "case {n}");
    }
}

/// Every record `log` has written, in all its files, without what a rotation carried over.
fn originals(log: &Log) -> Vec<Record> {
    let all = log.all().unwrap();
    all.filter(|r| !matches!(r.entry, Entry::Carried(_)))
        .collect()
}

fn agent(id: &str, event: Event) -> Entry {
    Entry::Agent {
        id: id.into(),
        title: format!("{id}'s task"),
        to: "cli".into(),
        event,
    }
}

fn message(turn: u64, role: Role, text: &str, inputs: Vec<u64>) -> Entry {
    Entry::Message {
        turn,
        message: said(role, text),
        inputs,
        private: false,
        tainted: false,
    }
}

fn turn(reference: &str) -> Entry {
    let cause = Cause {
        kind: "input".into(),
        reference: reference.into(),
    };
    Entry::Turn {
        cause,
        to: "cli".into(),
        guards: Guards::default(),
    }
}

/// What a start needs of `records`: the context, and the agents; and the turns they began by the hour, which
/// the page's rail of days reads.
fn started(
    records: impl IntoIterator<Item = Record>,
) -> (daemon::log::Replay, Agents, Vec<[u64; 3]>) {
    let records: Vec<Record> = records.into_iter().collect();
    (
        replay(records.clone()),
        Agents::of(records.clone()),
        hours(records),
    )
}

#[test]
fn turns_are_counted_by_the_hour_they_began_in_after_those_a_file_carries_over() {
    let at = |seq, ts: &str, entry| Record {
        seq,
        ts: ts.into(),
        entry,
    };
    // 498,849 hours after 1970 began at 09:00 on 2026-11-28; the hours before the file were counted already.
    let carried = Carried {
        hours: vec![[498_848, 2, 1], [498_849, 3, 2]],
        ..Carried::default()
    };
    let records = [
        at(4, "2026-11-28T09:30:00Z", Entry::Carried(Box::new(carried))),
        at(5, "2026-11-28T09:59:00Z", input("a")),
        at(6, "2026-11-28T09:59:59Z", turn("a")),
        at(
            7,
            "2026-11-28T10:00:00Z",
            message(6, Role::User, "a", vec![5]),
        ),
        at(8, "2026-11-28T10:00:00Z", turn("b")),
        at(9, "2026-11-28T10:59:59Z", turn("c")),
        at(10, "2026-11-28T11:00:00Z", done(9, vec![])),
        at(12, "2026-11-28T13:30:00Z", turn("d")),
    ];
    let later = [[498_850, 9, 2], [498_853, 12, 1]];
    assert_eq!(
        hours(records.clone()),
        [[498_848, 2, 1], [498_849, 6, 3], later[0], later[1]],
        "the hour the file began in goes on from those before, and an hour with none is left out"
    );
    assert_eq!(
        hours(records.into_iter().skip(1)),
        [[498_849, 6, 1], later[0], later[1]],
        "a file that carries nothing over"
    );
}

#[test]
fn a_new_file_carries_over_what_a_start_needs_and_the_log_reads_whole_as_before() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    let mut written = Vec::new();
    let mut add = |log: &Log, entry: Entry| {
        let record = log.append(entry).unwrap();
        written.push(record.clone());
        record.seq
    };
    // A turn that spawned two agents, one of them privately; what came of one waits with the owner's next
    // words; the prompt changed, incognito is on, an agent has closed, and a turn has begun.
    let a = add(&log, input("a"));
    let t1 = add(&log, turn("a"));
    add(&log, message(t1, Role::User, "#1 a", vec![a]));
    let spawned = |profile: &str, private| Event::Spawned {
        profile: profile.into(),
        private,
    };
    add(&log, agent("a1", spawned("default", false)));
    add(&log, agent("a2", spawned("quiet", true)));
    let replied = add(&log, message(t1, Role::Assistant, "Two agents.", vec![]));
    add(&log, done(t1, vec![]));
    let ended = Event::Ended {
        stop: "end_turn".into(),
        text: "Found it.".into(),
        owner: None,
    };
    let found = add(&log, agent("a1", ended));
    let b = add(&log, input("b"));
    add(&log, Entry::Prefix { hash: 7 });
    add(&log, Entry::Incognito { on: true });
    add(&log, agent("a3", spawned("default", false)));
    let closed = Event::Closed {
        reason: "idle".into(),
    };
    add(&log, agent("a3", closed));
    let t2 = add(&log, turn("b"));
    let whole = started(originals(&log));
    assert!(whole.0.unfinished.is_some() && whole.0.waiting.len() == 2);
    let turns = |hours: &[[u64; 3]]| {
        (
            hours.iter().map(|h| h[2]).sum::<u64>(),
            hours.last().map(|h| h[1]),
        )
    };
    assert_eq!(turns(&whole.2), (2, Some(t2)), "both turns, by the hour");
    log.rotate(0);
    // The new file begins with what it carries over, under the next number.
    let second = log.last();
    assert!(matches!(
        log.records().unwrap().next().unwrap().entry,
        Entry::Carried(_)
    ));
    assert_eq!(started(log.records().unwrap()), whole);
    let kept = Records::open(&s.0.join("log/main.1.jsonl")).unwrap();
    assert_eq!(
        kept.map(|r| r.seq).collect::<Vec<_>>(),
        (1..=t2).collect::<Vec<_>>()
    );

    // The next file goes on from the turn under way: it takes what waited, ends, and a checkpoint takes the
    // place of what was carried over.
    add(&log, message(t2, Role::User, "#9 b", vec![b, found]));
    let open = started(log.records().unwrap());
    assert_eq!(open, started(originals(&log)));
    let open = open.0.unfinished.unwrap();
    assert_eq!(
        (open.turn, open.cite),
        (t2, b),
        "the owner's words over the agent's news"
    );
    add(&log, message(t2, Role::Assistant, "Both.", vec![]));
    add(&log, done(t2, vec![]));
    let checkpoint = Entry::Checkpoint {
        from: a,
        through: replied,
        summary: "They asked for two agents.".into(),
        notes: Vec::new(),
    };
    add(&log, checkpoint);
    add(&log, agent("a2", Event::Working));
    add(&log, input("c"));
    log.rotate(0);
    let third = log.last();
    let failed = Event::Failed {
        reason: "it crashed".into(),
    };
    add(&log, agent("a2", failed));
    add(&log, Entry::Incognito { on: false });
    let whole = started(originals(&log));
    assert_eq!(whole.0.history.len(), 3, "the checkpoint and the turn kept");
    assert_eq!(whole.0.waiting.len(), 2, "c, and a2's failure");
    assert!(whole.0.unfinished.is_none() && !whole.0.incognito);
    assert!(whole.1.private.contains(&2) && whole.1.next == 3);
    let idle = (1, "a1's task".into(), "cli".into(), State::Idle);
    assert_eq!(whole.1.last, [idle], "only what a start would close");
    assert_eq!(started(log.records().unwrap()), whole);
    assert_eq!(originals(&log), written, "every file read as one, in order");
    assert!(s.0.join(format!("log/main.{second}.jsonl")).exists());

    // What it carried over counts for nothing toward the next rotation, as it ran and after a start.
    let length = fs::metadata(s.0.join("log/main.jsonl")).unwrap().len();
    log.rotate(length - 1);
    assert!(!s.0.join(format!("log/main.{third}.jsonl")).exists());
    // A start reads the newest file alone: the files kept may go, and it lacks nothing.
    drop(log);
    fs::remove_file(s.0.join("log/main.1.jsonl")).unwrap();
    fs::remove_file(s.0.join(format!("log/main.{second}.jsonl"))).unwrap();
    let (log, records) = Log::open(&s.0).unwrap();
    assert_eq!(started(records), whole);
    // What it carried over counts for nothing toward the next rotation.
    let length = fs::metadata(s.0.join("log/main.jsonl")).unwrap().len();
    log.rotate(length - 1);
    assert!(!s.0.join(format!("log/main.{third}.jsonl")).exists());
    assert_eq!(
        log.append(input("d")).unwrap().seq,
        written.len() as u64 + 3
    );
}

#[test]
fn a_start_follows_a_long_file_with_a_new_one_and_a_rotation_cut_short_is_taken_up() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let path = s.0.join("log/main.jsonl");
    {
        let (log, _) = Log::open(&s.0).unwrap();
        log.append(input("a")).unwrap();
        // Cut short once the file was kept under its first number, before the new one took its name.
        fs::hard_link(&path, s.0.join("log/main.1.jsonl")).unwrap();
        let long = "x".repeat(daemon::log::ROTATE as usize);
        log.append(message(0, Role::User, &long, vec![])).unwrap();
    }
    let (log, records) = Log::open(&s.0).unwrap();
    assert!(matches!(records[0].entry, Entry::Carried(_)));
    let kept: Vec<u64> = Records::open(&s.0.join("log/main.1.jsonl"))
        .unwrap()
        .map(|r| r.seq)
        .collect();
    assert_eq!(kept, [1, 2]);
    assert_eq!(log.all().unwrap().count(), 3);
    // No rotation takes the name of another file.
    log.append(input("b")).unwrap();
    let other = s.0.join("log/main.3.jsonl");
    fs::write(&other, "not the log\n").unwrap();
    let before = fs::read(&path).unwrap();
    log.rotate(0);
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::read(&other).unwrap(), b"not the log\n");
    assert_eq!(log.append(input("c")).unwrap().seq, 5);
}

#[test]
fn a_reader_of_a_long_log_holds_a_few_files_open_not_one_for_each() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    for n in 0..40 {
        let (turn, to, text) = (0, "cli".to_owned(), format!("{n}"));
        log.append(Entry::Sent { turn, to, text }).unwrap();
        log.rotate(0);
    }
    // Other tests run beside this one, so the count has room for their files.
    let open = || fs::read_dir("/dev/fd").unwrap().count();
    let before = open();
    let mut all = log.all().unwrap();
    let mut seqs: Vec<u64> = all.by_ref().take(40).map(|r| r.seq).collect();
    let during = open();
    assert!(
        during < before + 10,
        "{before} files open before, {during} while it reads"
    );
    seqs.extend(all.map(|r| r.seq));
    assert_eq!(seqs, (1..=log.last()).collect::<Vec<_>>());
}

#[test]
fn a_reader_goes_past_a_kept_file_the_owner_deleted_while_it_read() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    for n in 0..10 {
        let (turn, to, text) = (0, "cli".to_owned(), format!("{n}"));
        log.append(Entry::Sent { turn, to, text }).unwrap();
        log.rotate(0);
    }
    let mut all = log.all().unwrap();
    assert_eq!(all.next().map(|r| r.seq), Some(1));
    // The owner may delete a kept file at any time: here one the reader has yet to reach.
    let number = |name: &str| name.split('.').nth(1)?.parse::<u64>().ok();
    let names = fs::read_dir(s.0.join("log"))
        .unwrap()
        .map(|e| e.unwrap().file_name());
    let mut kept: Vec<u64> = names.filter_map(|name| number(name.to_str()?)).collect();
    kept.sort();
    let gone = kept[kept.len() / 2];
    fs::remove_file(s.0.join(format!("log/main.{gone}.jsonl"))).unwrap();
    let seqs: Vec<u64> = all.map(|r| r.seq).collect();
    assert_eq!(seqs.last(), Some(&log.last()), "{seqs:?}");
}

#[test]
fn a_record_is_found_by_halving_across_every_file_the_log_has_had() {
    let s = Scratch::new("log");
    fs::create_dir_all(s.0.join("log")).unwrap();
    let (log, _) = Log::open(&s.0).unwrap();
    for n in 0..120u64 {
        let entry = Entry::Sent {
            turn: 0,
            to: "cli".into(),
            text: "x".repeat((n * 7919 % 9000) as usize),
        };
        log.append(entry).unwrap();
        if n % 17 == 16 {
            log.rotate(0);
        }
    }
    let seqs: Vec<u64> = log.all().unwrap().map(|r| r.seq).collect();
    assert_eq!(
        seqs,
        (1..=log.last()).collect::<Vec<_>>(),
        "nothing lost or read twice"
    );
    for seq in 0..log.last() + 2 {
        let mut all = log.all().unwrap();
        let at = all.place(seq);
        all.seek(at);
        let found = all.next().map(|r| r.seq);
        assert_eq!(found, (seq <= log.last()).then_some(seq.max(1)), "#{seq}");
    }
}
