//! Jobs end to end, on the faux provider: what `schedule` sets fires on time, a `say` as it is
//! and a `wake` as a turn; `ps` lists jobs and `kill` deletes one; what is not set says why; a one-off missed
//! while the daemon was down fires at start, late, and a recurring one waits for its next time.

use std::path::Path;
use std::time::Duration;

use daemon::jobs::Job;
use daemon::log::{Entry, Event, Log};
use evals::faux_provider::{FauxProvider, Reply};
use jiff::{SignedDuration, Timestamp};
use llm::StopReason;
use serde_json::{Value, json};

mod common;

use common::*;

/// A reply that makes these calls, in one batch.
fn calls(list: &[(&str, Value)]) -> Reply {
    let mut events: Vec<llm::Event> = (list.iter().enumerate())
        .map(|(n, (name, args))| llm::Event::ToolCall(call(&format!("c{n}"), name, args.clone())))
        .collect();
    events.push(llm::Event::Stop {
        reason: StopReason::ToolUse,
    });
    Reply {
        events,
        ..Reply::default()
    }
}

/// A reply that says what it is doing, then makes these calls: one whose calls the owner need not hear of
/// ends the turn, and a job's time is one they must.
fn said_then(text: &str, list: &[(&str, Value)]) -> Reply {
    let mut reply = calls(list);
    let said = llm::Event::TextDelta { text: text.into() };
    reply.events.insert(0, said);
    reply
}

/// A time a few seconds ahead, as `at` takes it.
fn soon(seconds: i64) -> String {
    let at = Timestamp::now() + SignedDuration::from_secs(seconds);
    format!("at {at}")
}

fn jobs(home: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(home.join("jobs.toml")).unwrap_or_default();
    let names = text.lines().filter_map(|line| line.strip_prefix("name = "));
    names
        .map(|name| name.trim_matches('"').to_owned())
        .collect()
}

#[tokio::test]
async fn a_say_set_for_a_moment_ahead_reaches_its_route_as_written_and_is_gone_once_sent() {
    let home = home("jobs-say", &json!({"turns": []}));
    let set = json!({"name": "milk", "when": soon(2), "say": "Bring milk."});
    let replies = vec![
        said_then("Setting it…", &[("schedule", set)]),
        Reply::text("I will remind you."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Remind me in two seconds to bring milk.")
        .await;
    cli.until(1, |f| f["type"] == "done").await;
    let result = &results(&provider, 1)[0];
    assert!(
        result.starts_with("Set: milk · once · next ")
            && result.ends_with("says \"Bring milk.\" to cli."),
        "{result}"
    );
    assert_eq!(jobs(&home.0), ["milk"]);
    let said = cli.until(1, |f| f["type"] == "message").await;
    let said = said.last().unwrap();
    assert_eq!(
        (&said["to"], &said["parts"][0]["text"]),
        (&json!("cli"), &json!("Bring milk."))
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        jobs(&home.0).is_empty(),
        "a one-off is gone once it has fired"
    );
    let (_, records) = Log::open(&home.0).unwrap();
    let fired = records
        .iter()
        .filter(|r| matches!(&r.entry, Entry::Job { name, wake: false, .. } if name == "milk"));
    assert_eq!(fired.count(), 1);
}

#[tokio::test]
async fn a_wake_starts_a_turn_on_its_route_whose_cause_is_the_job() {
    let home = home("jobs-wake", &json!({"turns": []}));
    let set = json!({"name": "weather", "when": "in 2s", "wake": "Check the weather and tell the owner."});
    let replies = vec![
        Reply::tool("c1", "schedule", set),
        Reply::text("Set for two seconds from now."),
        Reply::text("It will rain."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "In two seconds, tell me the weather.").await;
    let frames = cli.until(2, |f| f["type"] == "done").await;
    let turns: Vec<&Value> = frames.iter().filter(|f| f["type"] == "turn").collect();
    assert_eq!(turns[1]["cause"], json!({"kind": "job", "ref": "weather"}));
    assert_eq!(turns[1]["to"], "cli");
    let event = text_of(provider.requests()[2].messages.last().unwrap());
    assert!(
        event.starts_with("[#")
            && event.ends_with(
                " · job \"weather\" is due · for cli · chat]\nCheck the weather and tell the owner."
            ),
        "{event}"
    );
}

#[tokio::test]
async fn what_is_not_set_says_why_and_what_is_set_says_when_it_fires() {
    let home = home("jobs-refused", &json!({"turns": []}));
    let set = |name: &str, when: &str, more: Value| {
        let mut args = json!({"name": name, "when": when, "say": "Stretch."});
        args.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        ("schedule", args)
    };
    let batch = calls(&[
        set("past", "at 2020-01-01 08:00", json!({})),
        set("often", "every 1m", json!({})),
        set("cron", "cron \"* * * * *\"", json!({})),
        set("vague", "sometime soon", json!({})),
        set("both", "every 1h", json!({"wake": "Stretch."})),
        set(
            "everywhere",
            "every 1h",
            json!({"say": null, "wake": "Look.", "to": "*"}),
        ),
        set("nowhere", "every 1h", json!({"to": "nowhere"})),
        set("weekdays", "cron \"0 8 * * 1-5\" Asia/Tokyo", json!({})),
    ]);
    let (addr, provider) = serve(&home.0, vec![batch, Reply::text("Done.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Set my reminders.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let results = results(&provider, 1);
    let expected = [
        "That time has passed",
        "A job fires at most once in 5 minutes.",
        "A job fires at most once in 5 minutes.",
        "`when` is `at 2026-11-23 08:00`",
        "A job has one of `say` and `wake`.",
        "A `wake` starts a turn on one route, not on `*`.",
        "There is no route `nowhere`",
        "Set: weekdays · cron \"0 8 * * 1-5\" Asia/Tokyo · next ",
    ];
    for (result, expected) in results.iter().zip(expected) {
        assert!(result.contains(expected), "{result:?} lacks {expected:?}");
    }
    assert_eq!(jobs(&home.0), ["weekdays"]);
}

#[tokio::test]
async fn ps_lists_the_jobs_with_their_next_fire_and_kill_deletes_one_by_name() {
    let home = home("jobs-ps", &json!({"turns": []}));
    let replies = vec![
        calls(&[
            (
                "schedule",
                json!({"name": "water", "when": "every 2h", "say": "Drink water."}),
            ),
            (
                "schedule",
                json!({"name": "bed", "when": "cron \"30 22 * * *\"", "say": "Bed."}),
            ),
        ]),
        Reply::text("Both set."),
        calls(&[("ps", json!({})), ("ps", json!({"id": "bed"}))]),
        calls(&[("kill", json!({"id": "water"}))]),
        Reply::text("Water is off."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say(
        "i1",
        "Remind me to drink water every two hours, and to go to bed at 22:30.",
    )
    .await;
    cli.until(1, |f| f["type"] == "done").await;
    // `every` counts from when it was set, which the file keeps; a cron needs no such time.
    let file = std::fs::read_to_string(home.0.join("jobs.toml")).unwrap();
    assert_eq!(file.matches("since = \"20").count(), 1, "{file}");
    cli.say("i2", "What is set? Then drop the water one.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let listed = results(&provider, 3);
    assert!(
        listed[0].contains("Jobs:\nwater · every 2h · next "),
        "{}",
        listed[0]
    );
    assert!(
        listed[0].contains("\nbed · cron \"30 22 * * *\" · next "),
        "{}",
        listed[0]
    );
    assert!(
        listed[1].starts_with("Jobs:\nbed · cron") && !listed[1].contains("water"),
        "{}",
        listed[1]
    );
    assert_eq!(results(&provider, 4), ["Deleted the job `water`."]);
    assert_eq!(jobs(&home.0), ["bed"]);
}

#[tokio::test]
async fn a_turn_that_read_the_log_back_cannot_schedule_or_delete_a_job() {
    let home = home("jobs-tainted", &json!({"turns": []}));
    let pills = "[[job]]\nname = \"pills\"\nwhen = \"every 1h\"\nsay = \"Take the pills.\"\nto = \"cli\"\n\
                 since = \"2026-11-23T08:00:00Z\"\n";
    std::fs::write(home.0.join("jobs.toml"), pills).unwrap();
    let replies = vec![
        Reply::tool("c1", "grep", json!({"pattern": "remind", "path": "log"})),
        Reply::tool(
            "c2",
            "schedule",
            json!({"name": "x", "when": "every 1h", "say": "x"}),
        ),
        Reply::tool("c3", "kill", json!({"id": "pills"})),
        Reply::text("I cannot."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Set what I asked to be reminded of.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let result = &results(&provider, 2)[0];
    assert!(result.contains("so it cannot schedule."), "{result}");
    let result = &results(&provider, 3)[0];
    assert!(result.contains("so it cannot delete a job."), "{result}");
    assert_eq!(jobs(&home.0), ["pills"]);
}

#[tokio::test]
async fn a_turn_said_while_incognito_sets_no_job() {
    let home = home("jobs-incognito", &json!({"turns": []}));
    let wake = json!({"name": "results", "when": "every 1h", "wake": "Check my test results."});
    let say = json!({"name": "results", "when": "every 1h", "say": "Check your test results."});
    let replies = vec![
        Reply::tool("c1", "schedule", wake),
        Reply::tool("c2", "schedule", say),
        Reply::text("I cannot."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.command("/incognito").await;
    cli.say("i1", "Every hour, check my test results.").await;
    cli.until(1, |f| f["type"] == "done").await;
    // A `wake` would bring its words back in a turn that is not private, and `ps` would list either.
    for n in [1, 2] {
        let result = &results(&provider, n)[0];
        assert!(
            result.contains("a job would keep them after it"),
            "{result}"
        );
    }
    assert!(jobs(&home.0).is_empty());
}

#[tokio::test]
async fn a_turn_an_agents_news_started_sets_no_wake() {
    let ask = json!({"ask": {"message": "Shall I book it?",
                     "requestedSchema": {"type": "object", "properties": {"book": {"type": "boolean"}}}}});
    let home = home("jobs-by-agent", &json!({"turns": [[ask]]}));
    let wake = json!({"name": "book", "when": "in 1h", "wake": "Tell a1 to book it."});
    let say =
        json!({"name": "decide", "when": "in 1h", "say": "a1 asks whether to book the hotel."});
    let replies = vec![
        Reply::tool("c1", "spawn", json!({"task": "Find a hotel in Kyoto."})),
        Reply::text("Looking."),
        Reply::tool("c2", "schedule", wake),
        Reply::tool("c3", "schedule", say),
        Reply::text("It asks whether to book; I will remind you in an hour."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Find me a hotel in Kyoto.").await;
    cli.until(2, |f| f["type"] == "done").await;
    // The turn a wake starts holds no agent's news, so it could answer the agent for the owner.
    let refused = &results(&provider, 3)[0];
    assert!(refused.contains("a `wake` would start"), "{refused}");
    assert_eq!(
        jobs(&home.0),
        ["decide"],
        "a reminder said to the owner is theirs"
    );
}

#[tokio::test]
async fn a_jobs_file_that_cannot_be_read_is_not_written_over() {
    let home = home("jobs-unreadable", &json!({"turns": []}));
    // Saved by an editor in Latin-1: not UTF-8, so not read, and then not to be replaced by an empty list.
    let latin1 = b"# caf\xe9\n[[job]]\nname = \"pills\"\nwhen = \"every 1h\"\nsay = \"Pills.\"\nto = \"cli\"\n";
    std::fs::write(home.0.join("jobs.toml"), latin1).unwrap();
    let set = json!({"name": "milk", "when": "every 1h", "say": "Bring milk."});
    let replies = vec![
        Reply::tool("c1", "schedule", set),
        Reply::text("I could not."),
    ];
    let (addr, provider) = serve(&home.0, replies).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Remind me every hour to bring milk.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let result = &results(&provider, 1)[0];
    assert!(result.starts_with("jobs.toml cannot be read"), "{result}");
    assert_eq!(std::fs::read(home.0.join("jobs.toml")).unwrap(), latin1);
}

#[tokio::test]
async fn a_recurring_job_fires_at_its_time_and_stays() {
    let home = home("jobs-every", &json!({"turns": []}));
    // Set by hand a little under five minutes ago, so its first fire is two seconds away.
    let since = Timestamp::now() - SignedDuration::from_secs(298);
    let file = format!(
        "[[job]]\nname = \"stretch\"\nwhen = \"every 5m\"\nsay = \"Stretch.\"\nto = \"cli\"\nsince = \"{since}\"\n"
    );
    std::fs::write(home.0.join("jobs.toml"), file).unwrap();
    let (addr, _) = serve(&home.0, Vec::new()).await;
    let mut cli = Client::connect(addr, &home.0).await;
    let said = cli.until(1, |f| f["type"] == "message").await;
    assert_eq!(said.last().unwrap()["parts"][0]["text"], "Stretch.");
    assert_eq!(jobs(&home.0), ["stretch"]);
}

#[tokio::test]
async fn there_are_at_most_thirty_two_jobs() {
    let home = home("jobs-most", &json!({"turns": []}));
    let set = |n: usize| {
        (
            "schedule",
            json!({"name": format!("j{n}"), "when": "every 1h", "say": "x"}),
        )
    };
    let batch: Vec<(&str, Value)> = (0..33).map(set).collect();
    let (addr, provider) = serve(&home.0, vec![calls(&batch), Reply::text("Done.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say("i1", "Set them all.").await;
    cli.until(1, |f| f["type"] == "done").await;
    let results = results(&provider, 1);
    assert!(results[31].starts_with("Set: j31"), "{}", results[31]);
    assert_eq!(results[32], "There are 32 jobs already: `kill` one first.");
    assert_eq!(jobs(&home.0).len(), 32);
}

#[tokio::test]
async fn a_one_off_missed_while_the_daemon_was_down_fires_at_start_saying_when_it_was_due() {
    let home = home("jobs-missed", &json!({"turns": []}));
    let (hour_ago, earlier) = (
        Timestamp::now() - SignedDuration::from_hours(1),
        Timestamp::now() - SignedDuration::from_mins(90),
    );
    let file = format!(
        "[[job]]\nname = \"late\"\nwhen = \"at {hour_ago}\"\nsay = \"Call mum.\"\nto = \"cli\"\n\n\
         [[job]]\nname = \"hourly\"\nwhen = \"every 1h\"\nsay = \"Stretch.\"\nto = \"cli\"\nsince = \"{earlier}\"\n"
    );
    std::fs::write(home.0.join("jobs.toml"), file).unwrap();
    let (addr, _) = serve(&home.0, Vec::new()).await;
    let mut cli = Client::resume(addr, &home.0, 0).await;
    let said = cli.until(1, |f| f["type"] == "message").await;
    let text = said.last().unwrap()["parts"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        text.starts_with("Call mum. (due ") && text.ends_with(')'),
        "{text}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, records) = Log::open(&home.0).unwrap();
    let fired: Vec<&str> = records
        .iter()
        .filter_map(|r| match &r.entry {
            Entry::Job { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(fired, ["late"], "the hourly one waits for its next time");
    assert_eq!(jobs(&home.0), ["hourly"]);
}

#[tokio::test]
async fn a_say_reaches_a_channel_that_sees_only_its_own_live_and_when_it_comes_back() {
    let home = home("jobs-chat", &json!({"turns": []}));
    let config = home.0.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let channel = "\n[[channel]]\nname = \"chat\"\ntoken = \"file:secrets/chat.token\"\n";
    std::fs::write(&config, text + channel).unwrap();
    let mut options = std::fs::OpenOptions::new();
    std::os::unix::fs::OpenOptionsExt::mode(options.write(true).create_new(true), 0o600);
    let token = options.open(home.0.join("secrets/chat.token"));
    std::io::Write::write_all(&mut token.unwrap(), b"tok-chat-0f7e2d").unwrap();
    let set = json!({"name": "dinner", "when": "in 2s", "say": "Dinner at eight.", "to": "chat"});
    let replies = vec![Reply::tool("c1", "schedule", set), Reply::text("Set.")];
    let (addr, _) = serve(&home.0, replies).await;
    let mut chat = Client::connect_as(addr, &home.0, "chat", None).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.say(
        "i1",
        "In two seconds, tell the chat that dinner is at eight.",
    )
    .await;
    cli.until(1, |f| f["type"] == "done").await;
    let said = chat.until(1, |f| f["type"] == "message").await;
    assert_eq!(said.last().unwrap()["parts"][0]["text"], "Dinner at eight.");
    // Gone when it fired, the channel gets it on its return.
    drop(chat);
    let mut back = Client::connect_as(addr, &home.0, "chat", Some(0)).await;
    let said = back.until(1, |f| f["type"] == "message").await;
    assert_eq!(said.last().unwrap()["parts"][0]["text"], "Dinner at eight.");
}

#[tokio::test]
async fn a_say_a_restart_came_between_reaches_its_channel_on_its_return() {
    let home = home("jobs-chat-back", &json!({"turns": []}));
    let config = home.0.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    let channel = "\n[[channel]]\nname = \"chat\"\ntoken = \"file:secrets/chat.token\"\n";
    std::fs::write(&config, text + channel).unwrap();
    let mut options = std::fs::OpenOptions::new();
    std::os::unix::fs::OpenOptionsExt::mode(options.write(true).create_new(true), 0o600);
    let token = options.open(home.0.join("secrets/chat.token"));
    std::io::Write::write_all(&mut token.unwrap(), b"tok-chat-0f7e2d").unwrap();
    {
        let (log, _) = Log::open(&home.0).unwrap();
        let (name, to, text) = ("dinner".into(), "chat".into(), "Dinner at eight.".into());
        log.append(Entry::Job {
            name,
            to,
            text,
            wake: false,
        })
        .unwrap();
    }
    // What the last run sent is read back from the log, for the channel it went to.
    let (addr, _) = serve(&home.0, Vec::new()).await;
    let mut back = Client::connect_as(addr, &home.0, "chat", Some(0)).await;
    let said = back.until(1, |f| f["type"] == "message").await;
    assert_eq!(said.last().unwrap()["parts"][0]["text"], "Dinner at eight.");
}

#[tokio::test]
async fn a_job_waits_behind_an_agents_news_that_came_after_it() {
    let home = home("jobs-order", &json!({"turns": []}));
    {
        let (log, _) = Log::open(&home.0).unwrap();
        let (name, to, text) = ("tea".into(), "cli".into(), "Say the tea is ready.".into());
        log.append(Entry::Job {
            name,
            to,
            text,
            wake: true,
        })
        .unwrap();
        let agent = |event| Entry::Agent {
            id: "a1".into(),
            title: "Search".into(),
            to: "cli".into(),
            event,
        };
        let spawned = Event::Spawned {
            profile: "default".into(),
            private: false,
        };
        log.append(agent(spawned)).unwrap();
        let (stop, text) = ("end_turn".to_owned(), "> Found it.".to_owned());
        log.append(agent(Event::Ended {
            stop,
            text,
            owner: None,
        }))
        .unwrap();
    }
    let (_addr, provider) = serve(
        &home.0,
        vec![Reply::text("It found it, and your tea is ready.")],
    )
    .await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    // Both wait for the same route, so they share a turn: the agent's news leads it.
    loop {
        let (_, records) = Log::open(&home.0).unwrap();
        let cause = records.iter().find_map(|r| match &r.entry {
            Entry::Turn { cause, .. } => Some(cause.clone()),
            _ => None,
        });
        if let Some(cause) = cause {
            assert_eq!(
                (cause.kind.as_str(), cause.reference.as_str()),
                ("agent", "a1")
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no turn: {records:#?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let request = provider.requests()[0].messages.clone();
    let read = request.iter().map(text_of).collect::<Vec<_>>().join("\n");
    assert!(
        read.contains("job \"tea\" is due · for cli · chat]\nSay the tea is ready."),
        "{read}"
    );
}

#[tokio::test]
async fn a_wake_a_restart_left_waiting_still_gets_its_turn() {
    let home = home("jobs-waiting", &json!({"turns": []}));
    {
        let (log, _) = Log::open(&home.0).unwrap();
        let (name, to, text) = (
            "tea".into(),
            "cli".into(),
            "Tell the owner the tea is ready.".into(),
        );
        log.append(Entry::Job {
            name,
            to,
            text,
            wake: true,
        })
        .unwrap();
    }
    let (_addr, provider) = serve(&home.0, vec![Reply::text("Your tea is ready.")]).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (_, records) = Log::open(&home.0).unwrap();
        let cause = records.iter().find_map(|r| match &r.entry {
            Entry::Turn { cause, .. } => Some(cause.clone()),
            _ => None,
        });
        let done = records
            .iter()
            .any(|r| matches!(r.entry, Entry::Done { .. }));
        if let (true, Some(cause)) = (done, cause) {
            assert_eq!(
                (cause.kind.as_str(), cause.reference.as_str()),
                ("job", "tea")
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no turn: {records:#?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let event = text_of(provider.requests()[0].messages.last().unwrap());
    assert!(
        event.ends_with("job \"tea\" is due · for cli · chat]\nTell the owner the tea is ready."),
        "{event}"
    );
}

/// `wake`s written by hand, every two seconds from a second away: `schedule` refuses so short a time, and a
/// test cannot wait five minutes.
fn every_two_seconds(home: &Path, jobs: &[(&str, &str)]) {
    let since = Timestamp::now() - SignedDuration::from_secs(1);
    let job = |(name, wake): &(&str, &str)| {
        format!(
            "[[job]]\nname = \"{name}\"\nwhen = \"every 2s\"\nwake = \"{wake}\"\nto = \"cli\"\nsince = \"{since}\"\n"
        )
    };
    std::fs::write(
        home.join("jobs.toml"),
        jobs.iter().map(job).collect::<String>(),
    )
    .unwrap();
}

/// What the second turn joined, as the model read it: past the first turn's one call and its reply.
fn second_turn(provider: &FauxProvider) -> Vec<String> {
    let requests = provider.requests();
    let before = requests[0].messages.len() + 1;
    requests[1].messages[before..].iter().map(text_of).collect()
}

#[tokio::test]
async fn fires_a_turn_kept_waiting_join_the_next_as_one_saying_how_many_came() {
    let home = home("jobs-waiting-fires", &json!({"turns": []}));
    every_two_seconds(&home.0, &[("look", "Look at the camera.")]);
    // The first fire's turn takes five seconds, while two more fall due and wait.
    let slow = Reply {
        delay_ms: 2500,
        ..Reply::text("Nothing yet.")
    };
    let (addr, provider) = serve(&home.0, vec![slow, Reply::text("Still nothing.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.until(2, |f| f["type"] == "done").await;
    let joined = second_turn(&provider);
    assert_eq!(joined.len(), 1, "{joined:#?}");
    // Every fire it stands for is an input of the message, so a restart brings none back.
    let (_, records) = Log::open(&home.0).unwrap();
    let fires: Vec<u64> = (records.iter())
        .filter(|r| matches!(r.entry, Entry::Job { .. }))
        .map(|r| r.seq)
        .collect();
    let inputs = (records.iter())
        .find_map(|r| match &r.entry {
            Entry::Message {
                message, inputs, ..
            } if text_of(message).contains("job \"look\" is due") && inputs.len() > 1 => {
                Some(inputs.clone())
            }
            _ => None,
        })
        .expect("a message for the fires that waited");
    assert!(
        inputs.iter().all(|seq| fires.contains(seq)),
        "{inputs:?} of {fires:?}"
    );
    let said = format!("Look at the camera. (due {} times)", inputs.len());
    assert!(joined[0].ends_with(&said), "{joined:#?}");
}

#[tokio::test]
async fn fires_of_other_jobs_join_apart_even_in_the_same_words() {
    let home = home("jobs-fires-apart", &json!({"turns": []}));
    let same = "Look at the camera.";
    every_two_seconds(&home.0, &[("look", same), ("peek", same)]);
    let slow = Reply {
        delay_ms: 2500,
        ..Reply::text("Nothing yet.")
    };
    let (addr, provider) = serve(&home.0, vec![slow, Reply::text("Still nothing.")]).await;
    let mut cli = Client::connect(addr, &home.0).await;
    cli.until(2, |f| f["type"] == "done").await;
    let joined = second_turn(&provider);
    for name in ["look", "peek"] {
        let due = format!("job \"{name}\" is due");
        let count = joined.iter().filter(|text| text.contains(&due)).count();
        assert_eq!(count, 1, "{joined:#?}");
    }
    assert!(
        joined.iter().all(|text| text.ends_with(" times)")),
        "{joined:#?}"
    );
}

/// A job on its own, for the times it names.
fn job(when: &str, since: Option<&str>) -> Job {
    Job {
        name: "j".into(),
        when: when.into(),
        say: Some("x".into()),
        to: "cli".into(),
        since: since.map(str::to_owned),
        ..Job::default()
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

#[test]
fn the_next_fire_of_each_kind_of_when() {
    // Monday 2026-11-23 is a weekday; 08:00 in Tokyo is 23:00 UTC the day before.
    let weekdays = job("cron \"0 8 * * 1-5\" Asia/Tokyo", None);
    assert_eq!(
        weekdays.next(at("2026-11-21T12:00:00Z")),
        Some(at("2026-11-22T23:00:00Z"))
    );
    assert_eq!(
        weekdays.next(at("2026-11-22T23:00:00Z")),
        Some(at("2026-11-23T23:00:00Z"))
    );
    // After Friday's, at 2026-11-26 23:00 UTC, the next is Monday's.
    assert_eq!(
        weekdays.next(at("2026-11-26T23:00:00Z")),
        Some(at("2026-11-29T23:00:00Z"))
    );
    // With both day fields given, either will do: the 13th, or a Friday.
    let either = job("cron \"0 0 13 * 5\" UTC", None);
    assert_eq!(
        either.next(at("2026-11-21T00:00:00Z")),
        Some(at("2026-11-27T00:00:00Z"))
    );
    assert_eq!(
        either.next(at("2026-12-11T00:00:00Z")),
        Some(at("2026-12-13T00:00:00Z"))
    );
    // Steps, lists and ranges; Sunday as 7.
    let steps = job("cron \"*/20 9-10 * * 7\" UTC", None);
    assert_eq!(
        steps.next(at("2026-11-22T10:41:00Z")),
        Some(at("2026-11-29T09:00:00Z"))
    );
    assert_eq!(
        steps.next(at("2026-11-22T09:59:00Z")),
        Some(at("2026-11-22T10:00:00Z"))
    );
    let list = job("cron \"5,35 6 1 1,7 *\" UTC", None);
    assert_eq!(
        list.next(at("2026-01-01T06:05:00Z")),
        Some(at("2026-01-01T06:35:00Z"))
    );
    assert_eq!(
        list.next(at("2026-01-01T06:35:00Z")),
        Some(at("2026-07-01T06:05:00Z"))
    );
    // `every` counts from when it was set; `at` fires once.
    let every = job("every 90m", Some("2026-11-22T10:00:00Z"));
    assert_eq!(
        every.next(at("2026-11-22T10:00:00Z")),
        Some(at("2026-11-22T11:30:00Z"))
    );
    assert_eq!(
        every.next(at("2026-11-22T13:00:00Z")),
        Some(at("2026-11-22T14:30:00Z"))
    );
    let once = job("at 2026-11-23T08:00:00Z", None);
    assert_eq!(
        once.next(at("2026-11-23T07:59:00Z")),
        Some(at("2026-11-23T08:00:00Z"))
    );
    assert_eq!(once.next(at("2026-11-23T08:00:00Z")), None);
    // What is due at a look: a one-off missed while the daemon was down at its first, and after that each
    // fire once, so a one-off the file could not be rid of does not fire again.
    let (eight, ten) = (at("2026-11-23T08:00:00Z"), at("2026-11-23T10:00:00Z"));
    assert_eq!(once.due(None, ten), Some(eight));
    assert_eq!(
        once.due(Some(at("2026-11-23T07:59:59Z")), eight),
        Some(eight)
    );
    assert_eq!(once.due(Some(eight), ten), None);
    assert_eq!(
        once.due(Some(at("2026-11-23T07:59:00Z")), at("2026-11-23T07:59:30Z")),
        None
    );
    // A recurring one: from the last look, a minute ago at most, or from now at the first, so none missed
    // while down fires.
    assert_eq!(every.due(None, ten), None);
    assert_eq!(
        every.due(Some(at("2026-11-22T14:29:30Z")), at("2026-11-22T14:30:30Z")),
        Some(at("2026-11-22T14:30:00Z"))
    );
    for broken in [
        "cron \"60 * * * *\"",
        "cron \"0 8 * *\"",
        "cron \"0 8 * * 1-5\" Nowhere/City",
        "soon",
    ] {
        assert_eq!(
            job(broken, None).next(at("2026-11-23T08:00:00Z")),
            None,
            "{broken}"
        );
    }
}

#[test]
fn an_every_the_owner_wrote_counts_from_local_midnight_and_fires_there() {
    let midnight = jiff::ZonedDateTime::now()
        .start_of_day()
        .unwrap()
        .timestamp();
    let half = SignedDuration::from_secs(30);
    let (before, after) = (midnight - half, midnight + half);
    for step in ["1h", "2h", "5h", "24h"] {
        let every = job(&format!("every {step}"), None);
        // The look just before midnight and the one just after it both find midnight next.
        assert_eq!(every.next(before), Some(midnight), "every {step}");
        assert_eq!(
            every.due(Some(before), after),
            Some(midnight),
            "every {step}"
        );
    }
}

#[test]
fn a_clock_set_forward_fires_no_recurring_job_it_passed_over() {
    // A board without a clock starts at the time it stopped, until the network sets it: hours pass at once.
    let daily = job("cron \"0 8 * * *\" UTC", None);
    let (booted, set) = (at("2026-11-23T07:00:40Z"), at("2026-11-23T12:01:00Z"));
    assert_eq!(daily.due(Some(booted), set), None);
    // A one-off missed meanwhile still fires, as one missed while the daemon was down does.
    let once = job("at 2026-11-23T08:00:00Z", None);
    assert_eq!(
        once.due(Some(booted), set),
        Some(at("2026-11-23T08:00:00Z"))
    );
}

#[test]
fn a_time_in_a_named_zone_is_kept_in_it() {
    // 08:00 in Tokyo is 23:00 UTC the day before, whatever zone the daemon runs in.
    let tokyo = job("at 2026-11-24T08:00[Asia/Tokyo]", None);
    assert_eq!(
        tokyo.next(at("2026-11-20T00:00:00Z")),
        Some(at("2026-11-23T23:00:00Z"))
    );
}
