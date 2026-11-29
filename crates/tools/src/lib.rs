//! The main agent's tools on files: `read`, `ls` and `grep`, scoped to its read roots, and `note`;
//! and the dream's `edit`.

mod edit;
mod fmt;
mod grep;
mod ls;
mod media;
mod note;
mod read;
mod roots;

use std::sync::Arc;

use agent::Tool;

pub use edit::{Edit, Evidence, MIND, Staged};
pub use grep::Grep;
pub use ls::Ls;
pub use media::{Jpeg, fit, image, keep};
pub use note::{CHARS, Cite, NOTEBOOK, Note, Turn, append_line, notes};
pub use read::Read;
pub use roots::Roots;

/// `read`, `ls` and `grep`, in the order the model sees them.
pub fn looking(roots: &Arc<Roots>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(Read::new(roots.clone())),
        Arc::new(Ls::new(roots.clone())),
        Arc::new(Grep::new(roots.clone())),
    ]
}
