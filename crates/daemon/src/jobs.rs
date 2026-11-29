//! Jobs: what `schedule` sets, kept in `jobs.toml`, and the task that fires them. A `say` goes to
//! its route as written, with no model call; a `wake` starts a turn of the main agent's.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::context::local;
use crate::hub::{self, Hub, To};
use crate::lock;
use crate::log::Entry;

/// At most this many jobs, and at least this long between two fires of one.
const MOST: usize = 32;
const SHORTEST: SignedDuration = SignedDuration::from_mins(5);
/// The task reads the file at least this often, so an owner's edit of it takes effect.
const NAP: Duration = Duration::from_secs(60);
const FORMS: &str = "`when` is `at 2026-11-23 08:00`, the local time, or a time with its offset; `in 20m`; \
                     `every 2h`; or `cron \"0 8 * * 1-5\"`, with a time zone such as `Asia/Tokyo` after it if \
                     the local one is not meant.";

/// A job, as `jobs.toml` keeps it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Job {
    /// What `ps` shows it by and `kill` deletes it by.
    pub name: String,
    /// `at <time>`, `every <duration>`, or `cron "<expr>" [zone]`.
    pub when: String,
    /// Words sent as they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    /// What the main agent is to do then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
    /// A route, or `*` for every channel.
    pub to: String,
    /// Where `every` counts from, as RFC 3339; local midnight when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct File {
    #[serde(default)]
    job: Vec<Job>,
}

enum When {
    At(Timestamp),
    Every(SignedDuration, Option<Timestamp>),
    Cron(Cron, TimeZone),
}

impl Job {
    fn when(&self) -> Result<When, String> {
        let (kind, rest) = self.when.trim().split_once(' ').ok_or(FORMS)?;
        let (rest, error) = (rest.trim(), |e: jiff::Error| format!("{e}. {FORMS}"));
        Ok(match kind {
            "at" => When::At(time(rest)?),
            "every" => {
                let since = self.since.as_deref().map(str::parse).transpose();
                When::Every(rest.parse().map_err(error)?, since.map_err(error)?)
            }
            "cron" => {
                let quoted = rest.strip_prefix('"').and_then(|rest| rest.split_once('"'));
                let (expr, zone) = quoted.map_or((rest, ""), |(expr, zone)| (expr, zone.trim()));
                let zone = match zone {
                    "" => TimeZone::system(),
                    zone => TimeZone::get(zone).map_err(error)?,
                };
                When::Cron(Cron::parse(expr).ok_or(FORMS)?, zone)
            }
            _ => return Err(FORMS.into()),
        })
    }

    /// Its first fire after `after`, if it has one.
    pub fn next(&self, after: Timestamp) -> Option<Timestamp> {
        match self.when().ok()? {
            When::At(at) => (at > after).then_some(at),
            When::Every(every, since) => {
                let step = every.as_secs().max(1);
                // One the owner wrote counts from local midnight, a day at a time.
                let day = after
                    .to_zoned_datetime(TimeZone::system())
                    .start_of_day()
                    .ok()?;
                let from = since.unwrap_or(day.timestamp());
                let k = (after.duration_since(from).as_secs().div_euclid(step) + 1).max(1);
                let next = from.checked_add(SignedDuration::from_secs(k * step)).ok()?;
                Some(since.map_or(next.min(day.tomorrow().ok()?.timestamp()), |_| next))
            }
            When::Cron(cron, zone) => cron.next(&after.to_zoned_datetime(zone)),
        }
    }

    /// When it fell due by `now`, since the last look `checked`. At the first look a one-off is due at any
    /// time before, so one missed while the daemon was down fires; after, each fires once, even when the file
    /// could not be written to say it has.
    pub fn due(&self, checked: Option<Timestamp>, now: Timestamp) -> Option<Timestamp> {
        // A look long past, as before a suspend or a clock set forward at boot, is none: what fell due
        // meanwhile is passed over, as while the daemon was down.
        let last = checked.filter(|at| now.duration_since(*at) < SHORTEST);
        match self.when().ok()? {
            When::At(at) => (at <= now && checked.is_none_or(|checked| at > checked)).then_some(at),
            _ => self.next(last.unwrap_or(now)).filter(|next| *next <= now),
        }
    }

    /// The job as `ps` lists it.
    fn line(&self, now: Timestamp) -> String {
        let next = self.next(now).map(|at| local(&at.to_string()));
        let next = next.unwrap_or_else(|| "none".into());
        let (to, wake) = (&self.to, self.wake.as_deref().unwrap_or(""));
        let what = match &self.say {
            Some(say) => format!("says {say:?} to {to}"),
            None => format!("wakes you for {to} to {wake:?}"),
        };
        let how = match self.when.starts_with("at") {
            true => "once",
            false => self.when.as_str(),
        };
        format!("{} · {how} · next {next} · {what}", self.name)
    }
}

/// A local time as the model writes it, or one with its offset.
fn time(text: &str) -> Result<Timestamp, String> {
    let error = |e: jiff::Error| format!("{e}. {FORMS}");
    // With its offset, or in the zone it names, such as `2026-11-24T08:00[Asia/Tokyo]`.
    let zoned = || text.parse::<ZonedDateTime>().map(|at| at.timestamp());
    if let Ok(at) = text.parse::<Timestamp>().or_else(|_| zoned()) {
        return Ok(at);
    }
    let civil: jiff::civil::DateTime = text.parse().map_err(error)?;
    let at = civil.to_zoned_datetime(TimeZone::system()).map_err(error)?;
    Ok(at.timestamp())
}

/// A cron expression's five fields, as bits: minute, hour, day of the month, month, day of the week.
struct Cron {
    bits: [u64; 5],
    either: bool,
}

impl Cron {
    fn parse(expr: &str) -> Option<Cron> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        let fields: [&str; 5] = fields.try_into().ok()?;
        let ranges = [(0, 59), (0, 23), (1, 31), (1, 12), (0, 7)];
        let mut bits = [0; 5];
        for (n, (field, (lo, hi))) in fields.iter().zip(ranges).enumerate() {
            for part in field.split(',') {
                let (range, step) = part.split_once('/').unwrap_or((part, "1"));
                let step: usize = step.parse().ok().filter(|step| *step > 0)?;
                let (a, b): (u32, u32) = match range.split_once('-') {
                    _ if range == "*" => (lo, hi),
                    Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
                    None if part.contains('/') => (range.parse().ok()?, hi),
                    None => (range.parse().ok()?, range.parse().ok()?),
                };
                if a < lo || b > hi || a > b {
                    return None;
                }
                (a..=b).step_by(step).for_each(|v| bits[n] |= 1 << v);
            }
        }
        // Sunday is 0 and 7.
        bits[4] |= bits[4] >> 7 & 1;
        let either = fields[2] != "*" && fields[4] != "*";
        Some(Cron { bits, either })
    }

    /// The first minute after `after` it names, in `after`'s zone, within five years.
    fn next(&self, after: &ZonedDateTime) -> Option<Timestamp> {
        let on = |field: usize, value: i8| self.bits[field] >> value & 1 == 1;
        let (mut day, zone) = (after.date(), after.time_zone());
        for _ in 0..5 * 366 {
            let dom = on(2, day.day());
            let dow = on(4, day.weekday().to_sunday_zero_offset());
            // As cron has it: with both day fields given, either will do; else both must, as `*` always does.
            let today = if self.either { dom || dow } else { dom && dow };
            if on(3, day.month()) && today {
                let times = (0..24).flat_map(|h| (0..60).map(move |m| (h, m)));
                for (hour, minute) in times.filter(|&(h, m)| on(1, h) && on(0, m)) {
                    let at = day.at(hour, minute, 0, 0).to_zoned_datetime(zone.clone());
                    let at = at.ok()?.timestamp();
                    if at > after.timestamp() {
                        return Some(at);
                    }
                }
            }
            day = day.tomorrow().ok()?;
        }
        None
    }
}

/// The jobs, and the task that fires them.
pub struct Jobs {
    path: PathBuf,
    hub: Arc<Hub>,
    /// Held while the file is read and written.
    file: Mutex<()>,
    changed: Notify,
}

impl Jobs {
    /// The jobs of the hub's home, in its `jobs.toml`.
    pub fn new(hub: Arc<Hub>) -> Arc<Jobs> {
        Arc::new(Jobs {
            path: hub.home().join("jobs.toml"),
            hub,
            file: Mutex::default(),
            changed: Notify::new(),
        })
    }

    /// The jobs as the file has them, none if there is no file. One that does not parse is not written over.
    fn load(&self) -> Result<Vec<Job>, String> {
        let text = match fs::read_to_string(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            read => read.map_err(|e| format!("jobs.toml cannot be read: {e}"))?,
        };
        let parsed = toml::from_str::<File>(&text).map(|file| file.job);
        parsed.map_err(|e| format!("jobs.toml does not parse: {e}"))
    }

    /// Writes the file whole: beside it first, then in its place.
    fn save(&self, jobs: Vec<Job>) -> Result<(), String> {
        let text = toml::to_string(&File { job: jobs }).map_err(|e| e.to_string())?;
        // On the disk before it takes the file's place, or a power cut could leave an empty file there.
        let written = crate::replace(&self.path.with_extension("next"), &self.path, &text);
        written.map_err(|e| e.to_string())?;
        self.changed.notify_one();
        Ok(())
    }

    /// Sets a job, in place of one of its name, and says when it fires next.
    pub fn set(&self, mut job: Job) -> Result<String, String> {
        if job.say.is_some() == job.wake.is_some() {
            return Err("A job has one of `say` and `wake`.".into());
        }
        if job.wake.is_some() && job.to == "*" {
            return Err("A `wake` starts a turn on one route, not on `*`.".into());
        }
        let now = Timestamp::now();
        match job.when.trim().split_once(' ') {
            Some(("in", after)) => {
                let after: SignedDuration =
                    after.trim().parse().map_err(|e| format!("{e}. {FORMS}"))?;
                job.when = format!("at {}", now.checked_add(after).map_err(|e| e.to_string())?);
            }
            Some(("at", at)) => job.when = format!("at {}", time(at.trim())?),
            _ => job.when = job.when.trim().to_owned(),
        }
        job.since = job.when.starts_with("every").then(|| now.to_string());
        job.when()?;
        let passed = "That time has passed: give one still to come.";
        let mut at = job.next(now).ok_or(passed)?;
        for _ in 0..12 {
            let Some(then) = job.next(at) else { break };
            if then.duration_since(at) < SHORTEST {
                return Err("A job fires at most once in 5 minutes.".into());
            }
            at = then;
        }
        let _file = lock(&self.file);
        let mut jobs = self.load()?;
        jobs.retain(|old| old.name != job.name);
        if jobs.len() >= MOST {
            return Err(format!("There are {MOST} jobs already: `kill` one first."));
        }
        let line = job.line(now);
        jobs.push(job);
        self.save(jobs).map(|()| format!("Set: {line}."))
    }

    /// Deletes the job of this name, if there is one.
    pub fn delete(&self, name: &str) -> Result<bool, String> {
        let _file = lock(&self.file);
        let mut jobs = self.load()?;
        let count = jobs.len();
        jobs.retain(|job| job.name != name);
        if jobs.len() == count {
            return Ok(false);
        }
        self.save(jobs).map(|()| true)
    }

    /// The jobs for `ps`, each with its next fire: all, or the one of this name.
    pub fn list(&self, name: Option<&str>) -> Option<String> {
        let now = Timestamp::now();
        let jobs = self.load().unwrap_or_default().into_iter();
        let jobs = jobs.filter(|job| name.is_none_or(|name| job.name == name));
        let lines: Vec<String> = jobs.map(|job| job.line(now)).collect();
        (!lines.is_empty()).then(|| format!("Jobs:\n{}", lines.join("\n")))
    }

    /// Fires each job when it falls due, until the daemon stops. A one-off due while it was down fires at once
    /// and says when it was due; a recurring one goes on from its next time.
    pub async fn run(self: Arc<Self>) {
        let mut checked = None;
        loop {
            let now = Timestamp::now();
            let loaded = self.load().inspect_err(|error| eprintln!("bot: {error}"));
            // While the file does not load, `checked` stays: what falls due meanwhile fires once it does.
            let (parsed, jobs) = (loaded.is_ok(), loaded.unwrap_or_default());
            let due = jobs.iter().filter_map(|j| Some((j, j.due(checked, now)?)));
            let due: Vec<(&Job, Timestamp)> = due.collect();
            for (job, at) in &due {
                self.fire(job, *at, now).await;
            }
            // A one-off is gone once it has fired: after, so that a crash sends it twice rather than never.
            let once = |job: &&Job| job.when.starts_with("at");
            let fired: Vec<&Job> = due.iter().map(|(job, _)| *job).filter(once).collect();
            if !fired.is_empty() {
                let _file = lock(&self.file);
                if let Ok(mut left) = self.load() {
                    left.retain(|job| !fired.contains(&job));
                    let _ = self.save(left);
                }
            }
            checked = if parsed { Some(now) } else { checked };
            let next = jobs.iter().filter_map(|job| job.next(now)).min();
            let wait = next.map_or(NAP, |at| {
                let wait = at.duration_since(Timestamp::now());
                Duration::try_from(wait).unwrap_or_default().min(NAP)
            });
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = self.changed.notified() => {}
            }
        }
    }

    async fn fire(&self, job: &Job, due: Timestamp, now: Timestamp) {
        let (wake, mut text) = match (&job.say, &job.wake) {
            (Some(say), _) => (false, say.clone()),
            (_, Some(wake)) => (true, wake.clone()),
            _ => return,
        };
        // A fire a minute or more after its time says when it was due.
        if now.duration_since(due) >= SignedDuration::from_mins(1) {
            text.push_str(&format!(" (due {})", local(&due.to_string())));
        }
        let entry = Entry::Job {
            name: job.name.clone(),
            to: job.to.clone(),
            text,
            wake,
        };
        let done = match wake {
            true => self.hub.queue(entry, &To::Observers).await,
            false => self.hub.publish(entry, &hub::route(&job.to)),
        };
        // A fire the log did not take is lost to a one-off deleted after it: the daemon stops instead, as for an
        // agent's event, and its restart fires the one-off, still in the file, as missed.
        if let Err(e) = done {
            eprintln!("bot: job {}: the log is not writable: {e}", job.name);
            std::process::exit(1);
        }
    }
}
