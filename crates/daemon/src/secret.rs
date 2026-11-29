//! Secrets in the config are references, never values: `env:NAME` or `file:PATH`.

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

/// Every secret this process has read, but for ones so short they could be any word, longest first, so none
/// is struck in part. None is shown to a model or sent in a frame.
static KNOWN: Mutex<BTreeSet<(Reverse<usize>, String)>> = Mutex::new(BTreeSet::new());

/// Strikes every secret this process has read out of `text`.
pub fn conceal(text: &mut String) {
    for (_, secret) in crate::lock(&KNOWN).iter() {
        if text.contains(secret.as_str()) {
            *text = text.replace(secret.as_str(), "[secret]");
        }
    }
}

/// Where to find a secret. Resolved when it is used, so a home loads before its keys are set.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum Secret {
    /// An environment variable.
    Env(String),
    /// A file, relative to the home unless absolute. It must not be readable by group or others.
    File(PathBuf),
}

impl TryFrom<String> for Secret {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if let Some(name) = value.strip_prefix("env:").filter(|name| !name.is_empty()) {
            Ok(Secret::Env(name.to_owned()))
        } else if let Some(path) = value.strip_prefix("file:").filter(|path| !path.is_empty()) {
            Ok(Secret::File(PathBuf::from(path)))
        } else {
            Err("a secret must be `env:NAME` or `file:PATH`, never the value itself".to_owned())
        }
    }
}

impl Secret {
    /// Reads the secret's value, and remembers it as one never to show.
    pub fn resolve(&self, home: &Path) -> Result<String> {
        let value = self.read(home)?;
        // Whole, never a line alone, which other text may hold too: as read, and as an agent's quoted words hold
        // it, from its first line on; and each as a frame holds it, in JSON, which escapes a quote, a backslash
        // or a line break.
        let quoted = value.lines().collect::<Vec<_>>().join("\n> ");
        let forms = [value.clone(), quoted];
        let json = |form: &String| serde_json::Value::from(form.as_str()).to_string();
        let inner = |json: String| json[1..json.len() - 1].to_owned();
        let escaped: Vec<String> = forms.iter().map(json).map(inner).collect();
        let forms = forms.into_iter().chain(escaped).filter(|f| f.len() >= 8);
        crate::lock(&KNOWN).extend(forms.map(|form| (Reverse(form.len()), form)));
        Ok(value)
    }

    fn read(&self, home: &Path) -> Result<String> {
        match self {
            Secret::Env(name) => std::env::var(name).with_context(|| format!("${name} is not set")),
            Secret::File(path) => {
                let path = home.join(path);
                let shown = path.display();
                let unread = || format!("cannot read {shown}");
                let meta = std::fs::metadata(&path).with_context(unread)?;
                if meta.permissions().mode() & 0o077 != 0 {
                    bail!("{shown} is readable by others; run chmod 600 on it");
                }
                let value = std::fs::read_to_string(&path).with_context(unread)?;
                Ok(value.trim().to_owned())
            }
        }
    }
}

/// A config value that may name a secret: `env:` and `file:` values are resolved, others are taken as written.
pub fn value(raw: &str, home: &Path) -> Result<String> {
    if raw.starts_with("env:") || raw.starts_with("file:") {
        let secret = Secret::try_from(raw.to_owned()).map_err(anyhow::Error::msg)?;
        secret.resolve(home)
    } else {
        Ok(raw.to_owned())
    }
}
