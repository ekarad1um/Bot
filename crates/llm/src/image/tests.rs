use std::path::PathBuf;

use super::*;
use crate::Role;

/// A file of `n` bytes, which is `4 * n / 3` in base64. Tests run at once, so each names its own files.
fn file(name: &str, n: usize) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("llm-image-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Images are told apart by their real paths, and a temporary directory may be reached by a link.
    let path = dir.canonicalize().unwrap().join(name);
    std::fs::write(&path, vec![7u8; n]).unwrap();
    path
}

fn said(paths: &[&PathBuf]) -> Vec<Message> {
    let image = |path: &&PathBuf| Message {
        role: Role::User,
        parts: vec![Part::Image {
            mime: "image/png".into(),
            path: (*path).clone(),
        }],
    };
    paths.iter().map(image).collect()
}

#[test]
fn the_newest_images_go_while_they_fit_and_the_older_are_named() {
    let (old, mid, new) = (file("old", 300), file("mid", 300), file("new", 300));
    let messages = said(&[&old, &mid, &new]);
    let shown = inline(&messages, 800);
    assert_eq!(shown.len(), 2, "two of 400 fit in 800");
    assert!(shown.contains_key(new.as_path()) && shown.contains_key(mid.as_path()));
    assert_eq!(shown[new.as_path()].as_deref().map(str::len), Some(400));
    let tiny = file("tiny", 3);
    let messages = said(&[&tiny, &old, &mid, &new]);
    assert!(
        !inline(&messages, 804).contains_key(tiny.as_path()),
        "once one does not fit, none older goes, so old images change only when the budget is full"
    );
}

#[test]
fn a_gone_image_is_named_and_one_sent_twice_counts_once() {
    let (kept, again) = (file("kept", 300), file("again", 300));
    let gone = kept.with_file_name("gone");
    let messages = said(&[&kept, &gone, &again, &again]);
    let mut shown = inline(&messages, 800);
    assert_eq!(shown.len(), 2);
    assert!(!shown.contains_key(gone.as_path()));
    let line = show(&mut shown, &gone, |data| {
        panic!("a gone image was sent: {data}")
    });
    let named = format!(
        "[image {} not sent with this request; `read` it to see it again]",
        gone.display()
    );
    assert_eq!(line, json!({"type": "text", "text": named}));
}

#[test]
fn an_image_goes_once_where_it_first_appears() {
    let (photo, old) = (file("photo", 3), file("earlier", 300));
    let messages = said(&[&old, &photo, &photo]);
    let mut shown = inline(&messages, 4);
    assert_eq!(show(&mut shown, &photo, Value::String), "BwcH");
    let mut line = |path| show(&mut shown, path, |data| panic!("sent again: {data}"));
    let text = |text: String| json!({"type": "text", "text": text});
    let again = format!("[image {}: the same as above]", photo.display());
    assert_eq!(line(&photo), text(again));
    let named = format!(
        "[image {} not sent with this request; `read` it to see it again]",
        old.display()
    );
    assert_eq!(line(&old), text(named));
}

#[test]
fn an_image_named_two_ways_goes_once() {
    let photo = file("linked", 3);
    // The same file through a link to its directory, as a home reached by a link names a photo.
    let link = photo.parent().unwrap().with_extension("link");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(photo.parent().unwrap(), &link).unwrap();
    let other = link.join("linked");
    let messages = said(&[&other, &photo]);
    let mut shown = inline(&messages, 8);
    assert_eq!(show(&mut shown, &other, Value::String), "BwcH");
    let again = format!("[image {}: the same as above]", photo.display());
    let line = show(&mut shown, &photo, |data| panic!("sent again: {data}"));
    assert_eq!(line, json!({"type": "text", "text": again}));
}
