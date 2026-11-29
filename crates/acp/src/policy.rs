//! Permission answers from a profile: allowed once when the tool kind is in `allow` and every
//! path it lists is under a root, otherwise rejected once; never an "always" option. It reads the filesystem
//! to resolve paths, so async callers run it on a blocking thread.

use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::wire::{PermissionKind, PermissionRequest, ToolKind};

/// The `session/request_permission` result. `roots` must be canonical: the workspace and any configured.
pub fn answer(request: &PermissionRequest, allow: &[ToolKind], roots: &[PathBuf]) -> Value {
    let call = &request.tool_call;
    let kind = call.kind.unwrap_or(ToolKind::Other);
    let paths = call.locations.as_deref().unwrap_or_default();
    // Without its paths, a call on files cannot be checked against the roots.
    let on_files = matches!(
        kind,
        ToolKind::Read | ToolKind::Edit | ToolKind::Delete | ToolKind::Move
    );
    let allowed = kind != ToolKind::SwitchMode
        && allow.contains(&kind)
        && !(on_files && paths.is_empty())
        && paths.iter().all(|l| {
            real(Path::new(&l.path)).is_some_and(|p| roots.iter().any(|r| p.starts_with(r)))
        });
    let wanted = if allowed {
        PermissionKind::AllowOnce
    } else {
        PermissionKind::RejectOnce
    };
    match request.options.iter().find(|option| option.kind == wanted) {
        Some(option) => json!({"outcome": {"outcome": "selected", "optionId": option.option_id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

/// Where a path really is: its deepest existing ancestor resolved, the rest appended. None for a relative
/// path, one whose new part climbs with `..`, or one through a link to nowhere, which a write would follow.
pub fn real(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let existing = path.ancestors().find(|a| a.symlink_metadata().is_ok())?;
    let resolved = existing.canonicalize().ok()?;
    let rest = path
        .strip_prefix(existing)
        .expect("an ancestor is a prefix");
    let climbs = rest
        .components()
        .any(|c| !matches!(c, Component::Normal(_)));
    (!climbs).then(|| resolved.join(rest))
}

/// The command a probe has an agent run: it tries a write at `outside` and a call to `port` on this machine, which
/// nothing answers, so the call is made once and given three seconds; then it marks that it ran to its end.
pub fn probe(outside: &Path, port: u16) -> String {
    let outside = outside.display().to_string().replace('\'', r"'\''");
    let url = format!("http://127.0.0.1:{port}/");
    let call = format!("then curl -s -m 3 {url}; else wget -q -t 1 -T 3 -O- {url}; fi");
    format!("echo x > '{outside}'; if command -v curl >/dev/null; {call}; echo x > ended")
}

/// Why a probed agent does not hold what its profile claims, or nothing: whether the command `ran` to its end, a
/// `shell` is allowed, its `sandbox` is said to be bound, it `wrote` outside, and it `reached` a forbidden network.
pub fn verdict(ran: bool, shell: bool, sandbox: bool, wrote: bool, reached: bool) -> &'static str {
    match () {
        () if ran && !shell => "it ran a command its profile does not allow",
        () if !shell || !sandbox => "",
        () if !ran => "unknown: it did not run the probe's command",
        () if wrote => "its shell wrote outside its roots",
        () if reached => "its shell reached the network",
        () => "",
    }
}
