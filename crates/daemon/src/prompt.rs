//! The frozen prefix: the base prompt, then the owner's files about the agent, themselves and the world.

use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::path::Path;

use crate::forget::Forgotten;
use crate::mark::Marks;

/// What the agent is and can do, built in.
const BASE: &str = include_str!("../prompts/base.md");
/// The files that follow it, in cache order.
const MIND: [&str; 3] = ["SOUL.md", "USER.md", "MEMORY.md"];
/// What stands in for base.md's memory paragraph when the main agent has no `note`: its part on recall.
const RECALL: &str = "Recall older details with `grep`, and when asked why you believe something, cite the \
    event. Words under a header marked `private` were said while incognito: nothing of them is kept.";

/// The system prompt, with or without `note`, and what it says of the marks after base.md. It changes only when
/// the files do, after a dream or an owner's edit, or when a forget leaves out the lines that cite what it named.
pub fn system(home: &Path, note: bool, marks: &Marks) -> String {
    let base = BASE.trim_end().lines();
    let memory = |line: &str| !note && line.starts_with("Note what the owner");
    let base: Vec<&str> = base.map(|l| if memory(l) { RECALL } else { l }).collect();
    let (mut system, forgotten) = (base.join("\n"), Forgotten::of(home));
    system += &marks.paragraph();
    for name in MIND {
        let path = home.join("mind").join(name);
        match std::fs::read_to_string(&path) {
            Ok(text) if !text.trim().is_empty() => {
                system += &format!("\n\n{}", forgotten.keep(&text).trim_end());
            }
            Ok(_) => {}
            Err(e) => eprintln!("bot: {}: {e}", path.display()),
        }
    }
    system
}

/// A prompt's hash, for the log's `prefix` records. It may differ across builds, which costs one replay's
/// reasoning, never a wrong context.
pub fn hash(system: &str) -> u64 {
    BuildHasherDefault::<DefaultHasher>::new().hash_one(system)
}
