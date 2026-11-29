//! Lists the WebUI's build, `webui/dist`, for the hub to embed when the feature `webui` is on:
//! each file's path, media type and bytes, as a table in `$OUT_DIR/webui.rs`.

use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    // Asked as the script runs: cargo may keep the script's own build across a move or a copy of the tree.
    let here = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let dist = Path::new(&here).join("../../webui/dist");
    println!("cargo::rerun-if-changed={}", dist.display());
    if std::env::var_os("CARGO_FEATURE_WEBUI").is_none() {
        return;
    }
    let mut files = Vec::new();
    walk(&dist, &mut files);
    files.sort();
    let mut table = String::from("&[\n");
    for file in &files {
        let name = file.strip_prefix(&dist).expect("a file under dist");
        let name = name.to_str().expect("a UTF-8 name").replace('\\', "/");
        table += &format!(
            "    ({name:?}, {:?}, include_bytes!({file:?})),\n",
            kind(&name)
        );
    }
    assert!(
        table.contains("(\"index.html\","),
        "webui/dist has no index.html: run scripts/web.sh first, or build without the WebUI \
         (--no-default-features)"
    );
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    fs::write(Path::new(&out).join("webui.rs"), table + "]\n").expect("OUT_DIR can be written");
}

/// Every file under `dir`; none if it is not there.
fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, files);
        } else {
            files.push(path);
        }
    }
}

/// A file's media type, from its name.
fn kind(name: &str) -> &'static str {
    match name.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        Some("json" | "map") => "application/json",
        _ => "application/octet-stream",
    }
}
