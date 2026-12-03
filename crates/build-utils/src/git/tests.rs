use std::fs;
use std::fs::File;
use std::path::Path;
use std::thread;
use std::time::Duration;
use std::time::SystemTime;

use tempfile::TempDir;

use super::GitInfo;
use crate::command::run;

/// A test repository: a temporary directory holding one commit of `file`.
struct Repo(TempDir);

impl Repo {
    fn new() -> Self {
        let repo = Self(tempfile::tempdir().expect("temp dir must be creatable"));
        repo.git(&["init", "-q"]);
        repo.write("file", "a");
        repo.git(&["add", "file"]);
        repo.git(&["commit", "-q", "-m", "one"]);
        repo
    }

    /// A repository whose index entry for `file` is stale: the file re-dated, its
    /// content unchanged, as on a fresh CI checkout whose files a cache step touched.
    fn with_stale_index() -> Self {
        let repo = Self::new();
        // Index timestamps have one-second resolution on some filesystems.
        thread::sleep(Duration::from_millis(1100));
        File::options()
            .write(true)
            .open(repo.path().join("file"))
            .expect("file must open")
            .set_modified(SystemTime::now())
            .expect("mtime must be settable");
        repo
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn git(&self, args: &[&str]) -> String {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let all: Vec<&str> = identity.iter().chain(args).copied().collect();
        run("git", &all, self.path()).expect("git must run")
    }

    fn write(&self, name: &str, content: &str) {
        fs::write(self.path().join(name), content).expect("file must be writable");
    }

    fn index_mtime(&self) -> SystemTime {
        fs::metadata(self.path().join(".git/index"))
            .and_then(|meta| meta.modified())
            .expect("index must exist")
    }

    fn info(&self) -> GitInfo {
        GitInfo::of(self.path()).expect("a git repository")
    }
}

#[test]
fn describes_a_tagged_commit_and_its_hash() {
    let repo = Repo::new();
    repo.git(&["tag", "1.2.3"]);

    let info = repo.info();

    assert_eq!(info.describe, "1.2.3");
    assert_eq!(info.commit, repo.git(&["rev-parse", "--short", "HEAD"]));
}

#[test]
fn appends_modified_for_an_uncommitted_change() {
    let repo = Repo::with_stale_index();
    repo.write("file", "b");

    let info = repo.info();

    assert_eq!(info.describe, format!("{}-modified", info.commit));
}

/// A build script that rewrites a file it names in `rerun-if-changed` reruns on the next
/// Cargo command, recompiling every crate above it.
#[test]
fn leaves_the_watched_index_unwritten() {
    let repo = Repo::with_stale_index();
    let before = repo.index_mtime();

    let info = repo.info();

    assert_eq!(repo.index_mtime(), before, "the index was rewritten");
    assert!(!info.describe.ends_with("-modified"), "{}", info.describe);
}

#[test]
fn is_unknown_outside_a_git_checkout() {
    let dir = tempfile::tempdir().expect("temp dir must be creatable");

    let info = GitInfo::of_or_unknown(dir.path());

    assert_eq!(info.describe, "unknown");
    assert_eq!(info.commit, "unknown");
}
