//! Uploaded backups that another program brought back into the backup directory, for a build of a
//! minute the files beside them no longer give. `merod` only reads them.
//!
//! Spec: [Backups brought back](https://calimero-network.github.io/core/protocol/operator/#backups-brought-back)

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use calimero_log::NodeId;
use rustix::fs::{openat, Mode, OFlags};
use serde::Deserialize;

use super::{names, read_at_most};

/// Where they lie in a backup directory, each request's in a folder named by its id.
pub(crate) const BROUGHT_BACK: &str = ".brought-back";
/// Written into such a folder last, once all that a build needs is there.
const READY: &str = "state.json";
const MAX_READY_BYTES: u64 = 64 * 1024;
const MAX_ID_LEN: usize = 64;

#[derive(Deserialize)]
struct Ready {
    id: String,
    app: String,
    minute: u64,
    what: String,
}

pub(crate) fn is_id(id: &str) -> bool {
    let of_id = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    (1..=MAX_ID_LEN).contains(&id.len()) && id.bytes().all(of_id)
}

/// The folder of the request `id` in `dir`, once it says that it holds all for `app` at `minute`.
pub(crate) fn ready(dir: &Path, id: &str, app: &str, minute: u64) -> Option<PathBuf> {
    let folder = dir.join(BROUGHT_BACK).join(id);
    let said = read_at_most(&folder.join(READY), MAX_READY_BYTES).ok()??;
    let said: Ready = serde_json::from_slice(&said).ok()?;
    let is_it = said.id == id && said.app == app && said.minute == minute && said.what == "state";
    is_it.then_some(folder)
}

/// The directories that hold the apps' directories of `dir`: itself, or in the folder of a request
/// one for each node, as two nodes may have uploaded a file of one name, of which one is false.
pub(super) fn copy_dirs(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    if dir.parent().and_then(Path::file_name) != Some(OsStr::new(BROUGHT_BACK)) {
        return Ok(vec![dir.to_owned()]);
    }
    let is_node = |name: &String| name.parse::<NodeId>().is_ok_and(|n| n.to_string() == *name);
    let nodes: BTreeSet<_> = names(dir)?.into_iter().filter(is_node).collect();
    Ok(nodes.into_iter().map(|node| dir.join(node)).collect())
}

/// `app`'s directories in each such folder of `dir`.
pub(crate) fn app_dirs(dir: &Path, app: &str) -> Vec<PathBuf> {
    let at = dir.join(BROUGHT_BACK);
    let ids = names(&at).unwrap_or_default().into_iter();
    ids.filter(|id| is_id(id))
        .flat_map(|id| copy_dirs(&at.join(id)).unwrap_or_default())
        .map(|dir| dir.join(app))
        .collect()
}

/// Opens `path` without following a link from [`BROUGHT_BACK`] on, where others than `merod` write;
/// `None`: it does not lead through there.
pub(super) fn open(path: &Path) -> Option<std::io::Result<OwnedFd>> {
    let root: PathBuf = (path.components())
        .take_while(|c| c.as_os_str() != OsStr::new(BROUGHT_BACK))
        .collect();
    let below = path.strip_prefix(&root).ok()?;
    if below.as_os_str().is_empty() {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let opened = std::fs::File::open(&root).and_then(|root| {
        below.iter().try_fold(OwnedFd::from(root), |at, name| {
            Ok(openat(&at, name, flags, Mode::empty())?)
        })
    });
    Some(opened)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use serde_json::json;

    use super::*;

    #[test]
    fn a_folder_is_ready_once_it_says_so_of_this_request() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(BROUGHT_BACK).join("r-1");
        let is_ready = || ready(dir.path(), "r-1", "app", 7).is_some();
        assert!(!is_ready());
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!is_ready());
        let at = folder.join(READY);
        let right = json!({ "id": "r-1", "app": "app", "minute": 7, "what": "state", "tars": 3 });
        std::fs::write(&at, right.to_string()).unwrap();
        assert_eq!(ready(dir.path(), "r-1", "app", 7), Some(folder));
        for (field, other) in [
            ("id", json!("r-2")),
            ("app", json!("other")),
            ("minute", json!(8)),
            ("what", json!("files")),
        ] {
            let mut said = right.clone();
            said[field] = other;
            std::fs::write(&at, said.to_string()).unwrap();
            assert!(!is_ready(), "another {field}");
        }
        std::fs::write(&at, &right.to_string()[1..]).unwrap();
        assert!(!is_ready(), "cut off");
        let long = format!("{right}{}", " ".repeat(64 * 1024));
        std::fs::write(&at, long).unwrap();
        assert!(!is_ready(), "too large");
        let aside = dir.path().join("aside");
        std::fs::write(&aside, right.to_string()).unwrap();
        std::fs::remove_file(&at).unwrap();
        symlink(&aside, &at).unwrap();
        assert!(!is_ready(), "a link");
    }

    #[test]
    fn each_node_has_a_directory_of_its_own_in_the_folder_of_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let (at, own) = (dir.path().join(BROUGHT_BACK), dir.path().join("app"));
        for name in ["2", "10", "01", "+1", "pieces", ".unfinished", "app"] {
            std::fs::create_dir_all(at.join("r-1").join(name)).unwrap();
        }
        let nodes = ["10", "2"].map(|node| at.join("r-1").join(node));
        assert_eq!(copy_dirs(&at.join("r-1")).unwrap(), nodes);
        assert_eq!(copy_dirs(&own).unwrap(), [own]);
        assert_eq!(app_dirs(dir.path(), "app"), nodes.map(|n| n.join("app")));
    }

    #[test]
    fn no_link_is_followed_wherever_in_the_path_it_lies() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let below = "r-1/1/app/segments";
        std::fs::create_dir_all(real.join(BROUGHT_BACK).join(below)).unwrap();
        std::fs::write(real.join(BROUGHT_BACK).join(below).join("f"), b"x").unwrap();
        // The backup directory itself may be one: the operator names it.
        let root = dir.path().join("root");
        symlink(&real, &root).unwrap();
        let mut at = root.join(BROUGHT_BACK).join(below);
        let segments = at.clone();
        let reads = || {
            let listed = names(&segments).ok();
            (read_at_most(&segments.join("f"), 1).is_ok(), listed)
        };
        assert_eq!(reads(), (true, Some(vec!["f".to_owned()])));
        assert_eq!(app_dirs(&root, "app").len(), 1);

        let away = dir.path().join("away");
        while at != root {
            std::fs::rename(&at, &away).unwrap();
            symlink(&away, &at).unwrap();
            assert_eq!(reads(), (false, None), "{}", at.display());
            std::fs::remove_file(&at).unwrap();
            std::fs::rename(&away, &at).unwrap();
            at.pop();
        }
        assert!(reads().0);
        let top = root.join(BROUGHT_BACK);
        std::fs::rename(&top, &away).unwrap();
        symlink(&away, &top).unwrap();
        assert!(app_dirs(&root, "app").is_empty());
        std::fs::remove_file(&top).unwrap();
        assert_eq!(names(&top).unwrap(), Vec::<String>::new(), "nothing there");
    }
}
