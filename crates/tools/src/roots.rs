//! Where the main agent may look: `$BOT_HOME` without `secrets/` and the dream's record of what it removed,
//! plus configured roots.

use std::ffi::OsStr;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::{fs, io};

/// What the daemon keeps beside the memory and the owner's files: a walk from above passes over them, so
/// only a path into one searches it. The agents' own records are kept so within the log.
const KEPT: &str = "config.toml jobs.toml skills log log/agents inbox workspace run";
/// What the checks find by its place in the home: hidden, sealed, veiled, untrusted or the memory.
const LINKLESS: &str = "secrets mind log workspace inbox";

/// The directories a path must resolve into, after symlinks.
#[derive(Clone, Debug)]
pub struct Roots {
    /// `$BOT_HOME`, as its real path.
    pub home: PathBuf,
    user: Option<PathBuf>,
    roots: Vec<PathBuf>,
    /// The secrets, and the dream's `changes.jsonl`, which keeps the lines a forget took out.
    hidden: [PathBuf; 2],
}

impl Roots {
    /// `home` is `$BOT_HOME`; `extra` are the configured roots, which must exist.
    pub fn new(home: &Path, extra: &[PathBuf]) -> io::Result<Self> {
        let home = home.canonicalize()?;
        // The checks below know these by their place in the home, which a link would move out of their sight.
        if let Some(dir) = LINKLESS.split(' ').find(|dir| home.join(dir).is_symlink()) {
            let error = format!("$BOT_HOME/{dir} is a symlink, which its checks would not follow");
            return Err(io::Error::other(error + ": move it in, or mount it there"));
        }
        let user = std::env::var_os("HOME").map(PathBuf::from);
        let mut roots = vec![home.clone()];
        for root in extra {
            let root = expand(root.to_str().unwrap_or_default(), &home, user.as_deref());
            roots.push(root.canonicalize()?);
        }
        Ok(Roots {
            hidden: [home.join("secrets"), home.join("mind/changes.jsonl")],
            home,
            user,
            roots,
        })
    }

    /// The real path the model means, if it may look there. Relative paths start at `$BOT_HOME`, and
    /// `~/` is the owner's home.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let wanted = expand(path, &self.home, self.user.as_deref());
        let unopened = |e| format!("Cannot open {path}: {}.", reason(&e));
        let real = wanted.canonicalize().map_err(unopened)?;
        if !self.allows(&real) {
            let roots = self.describe();
            return Err(format!("{path} is outside what you can read: {roots}."));
        }
        Ok(real)
    }

    /// Opens a real path a check let through, if the file opened is the one /proc names by that path: a link
    /// swapped in since the check would have led elsewhere. Without /proc, as on macOS, any is.
    pub fn open(real: &Path) -> io::Result<fs::File> {
        let file = fs::File::open(real)?;
        match fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
            Ok(opened) if opened != real => Err(io::Error::other("it changed as it was opened")),
            _ => Ok(file),
        }
    }

    /// Where a walk goes: the path given, or with none the home, which `passes_over` keeps to the memory and
    /// the owner's files, and the configured roots.
    pub fn from(&self, path: Option<PathBuf>) -> Vec<PathBuf> {
        path.map_or_else(|| self.roots.clone(), |path| vec![path])
    }

    /// Whether a walk from `from` leaves `real` out: what may not be read, and what the daemon keeps, unless the
    /// walk began inside it.
    pub fn passes_over(&self, real: &Path, from: &Path) -> bool {
        let kept = |name| real == self.home.join(name) && !from.starts_with(real);
        !self.allows(real) || KEPT.split(' ').any(kept)
    }

    /// `path` beneath the one of `from` that holds it, which is what a glob matches.
    pub fn beneath<'a>(path: &'a Path, from: &[PathBuf]) -> &'a Path {
        let inside = from.iter().find_map(|top| path.strip_prefix(top).ok());
        inside.unwrap_or(path)
    }

    /// A walk of these paths, without what is hidden and what the daemon keeps above the first; the log's
    /// files come newest first.
    pub fn walk(&self, from: &[PathBuf]) -> ignore::Walk {
        let mut walk = ignore::WalkBuilder::new(&from[0]);
        from[1..].iter().for_each(|path| _ = walk.add(path));
        let (roots, start) = (self.clone(), from[0].clone());
        let open = move |entry: &ignore::DirEntry| !roots.passes_over(entry.path(), &start);
        let newest = |a: &OsStr, b: &OsStr| newer(b).cmp(&newer(a));
        walk.filter_entry(open).sort_by_file_name(newest).build()
    }

    /// Where a walk of `from` searched, as a miss names it: for a search with no path, all it covered.
    pub fn under(&self, from: &[PathBuf]) -> String {
        if from != self.roots {
            return self.display(&from[0]);
        }
        let entries = fs::read_dir(&self.home).into_iter().flatten().flatten();
        let mut places: Vec<String> = (entries.map(|entry| entry.path()))
            .filter(|path| !self.passes_over(path, &self.home))
            .map(|path| self.display(&path) + if path.is_dir() { "/" } else { "" })
            .filter(|name| !name.starts_with('.'))
            .collect();
        places.sort();
        places.extend(self.roots[1..].iter().map(|root| self.display(root)));
        places.join(", ")
    }

    /// Whether a real path lies under a root and outside what is hidden.
    pub fn allows(&self, real: &Path) -> bool {
        let hidden = self.hidden.iter().any(|path| real.starts_with(path)) || self.sealed(real);
        !hidden && self.roots.iter().any(|root| real.starts_with(root))
    }

    /// Whether a real path is a quarantined agent's: its files in `log/agents/` or its working directory.
    /// The supervisor marks such an agent with a file beside its transcript.
    fn sealed(&self, real: &Path) -> bool {
        let id = ["log/agents", "workspace"].iter().find_map(|dir| {
            let inside = real.strip_prefix(self.home.join(dir)).ok()?;
            inside.iter().next()?.to_str()?.split('.').next()
        });
        let mark = id.map(|id| self.home.join(format!("log/agents/{id}.quarantine")));
        mark.is_some_and(|mark| mark.exists())
    }

    /// Whether a line of a log holds what a quarantined agent said, which went to the owner and is not the
    /// main agent's to read: such a record keeps it under `owner`.
    pub fn veiled(&self, real: &Path, line: &str) -> bool {
        real.parent() == Some(&self.home.join("log")) && line.contains("\"owner\":\"")
    }

    /// Whether a real path holds what agents and others wrote: the logs, the agents' workspaces, and what
    /// channels were sent.
    pub fn untrusted(&self, real: &Path) -> bool {
        let under = |dir| real.starts_with(self.home.join(dir));
        ["log", "workspace", "inbox"].iter().any(under)
    }

    /// The shortest form of a real path that `resolve` reads back: relative to `$BOT_HOME`, or from `~/`.
    pub fn display(&self, real: &Path) -> String {
        if let Ok(inside) = real.strip_prefix(&self.home) {
            return inside.display().to_string();
        }
        match self.user.as_deref().map(|user| real.strip_prefix(user)) {
            Some(Ok(inside)) => format!("~/{}", inside.display()),
            _ => real.display().to_string(),
        }
    }

    fn describe(&self) -> String {
        let roots: Vec<String> = self.roots[1..].iter().map(|r| self.display(r)).collect();
        if roots.is_empty() {
            return "$BOT_HOME, except secrets/ and mind/changes.jsonl".into();
        }
        let roots = roots.join(", ");
        format!("$BOT_HOME except secrets/ and mind/changes.jsonl, and {roots}")
    }
}

/// Where a file of the log stands in time, the newest highest: `main.jsonl`, then each file it kept, by the
/// number of its first record. Any other name stands nowhere.
fn newer(name: &OsStr) -> u64 {
    let kept = || name.to_str()?.strip_prefix("main.")?.strip_suffix("jsonl");
    kept().map_or(0, |n| n.trim_end_matches('.').parse().unwrap_or(u64::MAX))
}

fn expand(path: &str, home: &Path, user: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/"), user) {
        (Some(rest), Some(user)) => user.join(rest),
        _ if path == "~" => user.map_or_else(|| home.to_path_buf(), Path::to_path_buf),
        _ => home.join(path),
    }
}

fn reason(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "no such file or directory".into(),
        io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => error.to_string(),
    }
}
