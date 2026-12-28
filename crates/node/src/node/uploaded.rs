//! What the program that copies the backup directory to a bucket says of itself, in its state file
//! ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#pieces)).

use std::collections::HashMap;
use std::io::Read as _;
use std::path::Path;

use serde::Deserialize;

const FORMAT: u32 = 1;
/// The largest state file that is read: one of 200,000 files is about half of it.
const MAX_STATE_BYTES: u64 = 64 << 20;
/// How long ago the bucket may have answered it last, in seconds.
const ACTIVE_WITHIN: u64 = 7 * 24 * 60 * 60;

/// The state file. A field it does not name is ignored.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Uploaded {
    format: u32,
    url: String,
    /// When the bucket last answered, Unix seconds.
    #[serde(default)]
    pub answered_at: Option<u64>,
    #[serde(default)]
    pub parts: Option<Parts>,
    /// By path in the backup directory: size, modification time in ns, when it was confirmed.
    #[serde(default)]
    pub done: HashMap<String, Vec<u64>>,
}

/// Unix seconds.
#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Parts {
    pub kept_before: u64,
    pub at: u64,
}

/// What the file at `path` says of the copies to `url`; `None` counts as no such program.
#[must_use]
pub fn read(path: &Path, url: &str) -> Option<Uploaded> {
    let mut text = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    let read = file.take(MAX_STATE_BYTES + 1).read_to_end(&mut text).ok()?;
    if read as u64 > MAX_STATE_BYTES {
        return None;
    }
    let state: Uploaded = serde_json::from_slice(&text).ok()?;
    (state.format == FORMAT && state.url == url).then_some(state)
}

impl Uploaded {
    /// Whether the bucket answered it lately. Never by the file's age: it is also written while
    /// nothing answers.
    #[must_use]
    pub fn active_lately(&self, now: u64) -> bool {
        let ago = self.answered_at.and_then(|at| now.checked_sub(at));
        ago.is_some_and(|ago| ago <= ACTIVE_WITHIN)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;

    const URL: &str = "https://bucket.test/a";

    fn read_text(text: &[u8]) -> Option<Uploaded> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, text).unwrap();
        read(&path, URL)
    }

    fn with(field: &str, value: Value) -> Option<Uploaded> {
        let mut state = json!({
            "format": 1, "url": URL, "answeredAt": 1_000_000, "later": {"x": []},
            "parts": {"keptBefore": 5, "at": 6, "later": 1},
            "done": {"pieces/1.1.aa.pack": [10, 1_700_000_000_000_000_000_u64, 7]},
        });
        state[field] = value;
        read_text(state.to_string().as_bytes())
    }

    #[test]
    fn a_state_file_says_when_the_bucket_answered_and_what_it_has() {
        let state = with("more", json!(1)).unwrap();
        assert_eq!(state.answered_at, Some(1_000_000));
        assert_eq!(
            state.parts,
            Some(Parts {
                kept_before: 5,
                at: 6
            })
        );
        let done = &state.done["pieces/1.1.aa.pack"];
        assert_eq!(done, &[10, 1_700_000_000_000_000_000, 7]);
        let least = json!({ "format": 1, "url": URL }).to_string();
        let least = read_text(least.as_bytes()).unwrap();
        assert!(!least.active_lately(0) && least.done.is_empty());
    }

    #[test]
    fn what_is_not_this_programs_state_counts_as_none() {
        assert_eq!(with("format", json!(2)), None);
        assert_eq!(with("url", json!("https://bucket.test/b")), None);
        assert_eq!(read_text(b"{"), None);
        assert_eq!(read(Path::new("/nowhere/state.json"), URL), None);
        let mut long = json!({ "format": 1, "url": URL }).to_string().into_bytes();
        long.resize(usize::try_from(MAX_STATE_BYTES).unwrap(), b' ');
        assert!(read_text(&long).is_some());
        long.push(b' ');
        assert_eq!(read_text(&long), None);
    }

    #[test]
    fn it_was_active_lately_for_seven_days_after_an_answer() {
        let state = with("format", json!(1)).unwrap();
        let week = 7 * 24 * 60 * 60;
        let at = [999_999, 1_000_000, 1_000_000 + week, 1_000_001 + week];
        assert_eq!(
            at.map(|t| state.active_lately(t)),
            [false, true, true, false]
        );
        assert!(!with("answeredAt", Value::Null)
            .unwrap()
            .active_lately(1_000_000));
    }
}
