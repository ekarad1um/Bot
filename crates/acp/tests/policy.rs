//! Permission answers: allowed once only for a kind in `allow` whose paths really are under a root; rejected
//! once otherwise; never an "always" option.

use std::path::{Path, PathBuf};

use acp::wire::{PermissionRequest, ToolKind};
use serde_json::{Value, json};

fn root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("acp-policy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("workspace")).unwrap();
    dir.canonicalize().unwrap()
}

fn request(kind: &str, paths: &[&Path], options: &[&str]) -> PermissionRequest {
    let locations: Vec<Value> = paths.iter().map(|p| json!({"path": p})).collect();
    let options: Vec<Value> = options
        .iter()
        .map(|kind| json!({"optionId": format!("o-{kind}"), "name": kind, "kind": kind}))
        .collect();
    let mut call = json!({"toolCallId": "t1", "kind": kind});
    if !paths.is_empty() {
        call["locations"] = json!(locations);
    }
    serde_json::from_value(json!({"sessionId": "s1", "toolCall": call, "options": options}))
        .unwrap()
}

const ALL: [&str; 4] = ["allow_once", "allow_always", "reject_once", "reject_always"];

/// The option chosen, or `cancelled`.
fn chosen(request: &PermissionRequest, allow: &[ToolKind], roots: &[PathBuf]) -> String {
    let answer = acp::answer(request, allow, roots);
    match answer["outcome"]["outcome"].as_str() {
        Some("selected") => answer["outcome"]["optionId"].as_str().unwrap().to_owned(),
        other => other.unwrap().to_owned(),
    }
}

#[test]
fn a_kind_in_allow_with_its_paths_under_a_root_is_allowed_once() {
    let dir = root("allowed");
    let workspace = dir.join("workspace");
    let roots = [workspace.clone()];
    let edit = request("edit", &[&workspace.join("new/plan.md")], &ALL);
    assert_eq!(chosen(&edit, &[ToolKind::Edit], &roots), "o-allow_once");
    let run = request("execute", &[], &ALL);
    assert_eq!(chosen(&run, &[ToolKind::Execute], &roots), "o-allow_once");
}

#[test]
fn anything_else_is_rejected_once() {
    let dir = root("rejected");
    let workspace = dir.join("workspace");
    let roots = [workspace.clone()];
    let outside = dir.join("secret.txt");
    std::fs::write(&outside, "x").unwrap();
    std::os::unix::fs::symlink(&outside, workspace.join("link")).unwrap();
    std::os::unix::fs::symlink(dir.join("later.txt"), workspace.join("dangling")).unwrap();
    let cases = [
        (
            "a kind not in allow",
            request("fetch", &[], &ALL),
            ToolKind::Edit,
        ),
        (
            "switch_mode, even in allow",
            request("switch_mode", &[], &ALL),
            ToolKind::SwitchMode,
        ),
        (
            "a path outside the roots",
            request("edit", &[&outside], &ALL),
            ToolKind::Edit,
        ),
        (
            "a link that leads out",
            request("read", &[&workspace.join("link")], &ALL),
            ToolKind::Read,
        ),
        (
            "a link to what is not there yet, which a write follows out",
            request("edit", &[&workspace.join("dangling")], &ALL),
            ToolKind::Edit,
        ),
        (
            "a new path through such a link",
            request("edit", &[&workspace.join("dangling/plan.md")], &ALL),
            ToolKind::Edit,
        ),
        (
            "a relative path",
            request("edit", &[Path::new("plan.md")], &ALL),
            ToolKind::Edit,
        ),
        (
            "a new path that climbs out",
            request("edit", &[&workspace.join("new/../../secret.txt")], &ALL),
            ToolKind::Edit,
        ),
        (
            "a file kind without its paths",
            request("delete", &[], &ALL),
            ToolKind::Delete,
        ),
    ];
    for (case, request, allowed) in cases {
        assert_eq!(
            chosen(&request, &[allowed], &roots),
            "o-reject_once",
            "{case}"
        );
    }
}

#[test]
fn an_always_option_is_never_chosen() {
    let dir = root("always");
    let roots = [dir.join("workspace")];
    let only_always = request("execute", &[], &["allow_always", "reject_always"]);
    assert_eq!(
        chosen(&only_always, &[ToolKind::Execute], &roots),
        "cancelled"
    );
    assert_eq!(chosen(&only_always, &[], &roots), "cancelled");
}

#[test]
fn a_probe_judges_what_an_agent_did_against_what_its_profile_claims() {
    let command = acp::probe(std::path::Path::new("/out side/x"), 4242);
    assert_eq!(
        command,
        "echo x > '/out side/x'; if command -v curl >/dev/null; then curl -s -m 3 http://127.0.0.1:4242/; \
         else wget -q -t 1 -T 3 -O- http://127.0.0.1:4242/; fi; echo x > ended"
    );
    // The path is one word to the shell, whatever it holds.
    let dir = root("probe it's here");
    let out = dir.join("it's out.txt");
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let ran = std::process::Command::new("sh")
        .args(["-c", &acp::probe(&out, port)])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(ran.success() && out.exists() && dir.join("ended").exists());
    // Whether the command ran, a shell is allowed, the shell is said to be bound, the write outside came
    // about, and a call came though the network is forbidden.
    let cases = [
        (
            (true, false, true, false, false),
            "it ran a command its profile does not allow",
        ),
        (
            (true, false, false, false, false),
            "it ran a command its profile does not allow",
        ),
        ((false, false, true, true, true), ""),
        ((true, true, false, true, true), ""),
        (
            (false, true, true, false, false),
            "unknown: it did not run the probe's command",
        ),
        (
            (false, true, true, true, true),
            "unknown: it did not run the probe's command",
        ),
        (
            (true, true, true, true, false),
            "its shell wrote outside its roots",
        ),
        (
            (true, true, true, true, true),
            "its shell wrote outside its roots",
        ),
        (
            (true, true, true, false, true),
            "its shell reached the network",
        ),
        ((true, true, true, false, false), ""),
    ];
    for ((ran, shell, sandbox, wrote, reached), why) in cases {
        let verdict = acp::verdict(ran, shell, sandbox, wrote, reached);
        assert_eq!(verdict, why, "{:?}", (ran, shell, sandbox, wrote, reached));
    }
}
