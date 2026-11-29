//! The frames as TypeScript, as the WebUI's source keeps them.

use std::collections::BTreeMap;

use ts_rs::{Config, TS, TypeVisitor};

use super::{ClientFrame, HubFrame};

/// The WebUI's copy.
const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../webui/src/protocol.ts");

/// What the copy starts with.
const HEAD: &str = "// The hub's frames, protocol v1: written by the daemon's tests from its Rust types. Do not edit.\n";

/// Every type the frames are made of, declared once, by name: the order they are met in changes from build
/// to build.
struct Declared<'a>(&'a Config, BTreeMap<String, String>);

impl TypeVisitor for Declared<'_> {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        // A type written inline, such as a map, has no name of its own to ask for.
        if T::output_path().is_none() {
            return;
        }
        let name = T::ident(self.0);
        if self.1.contains_key(&name) {
            return;
        }
        let (docs, decl) = (T::docs().unwrap_or_default(), T::decl(self.0));
        self.1.insert(name, format!("\n{docs}export {decl}\n"));
        T::visit_dependencies(self);
    }
}

#[test]
fn the_webui_has_the_frames_as_they_are() {
    // A `seq` is far from 2^53, so a number holds it as JSON gives it.
    let config = Config::new().with_large_int("number");
    let mut declared = Declared(&config, BTreeMap::new());
    declared.visit::<ClientFrame>();
    declared.visit::<HubFrame>();
    let types: String = declared.1.into_values().collect();
    let text = format!("{HEAD}{types}");
    if std::fs::read_to_string(FILE).ok().as_deref() != Some(&text) {
        std::fs::write(FILE, &text).expect("the WebUI's source can be written");
        panic!("webui/src/protocol.ts was stale and is written anew: look it over and commit it");
    }
}
