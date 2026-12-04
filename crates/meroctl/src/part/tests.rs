use super::*;

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_part_dropped_before_commit_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    let mut part = Part::create(&target).await.unwrap();
    part.file.write_all(b"half").await.unwrap();
    assert_eq!(names(dir.path()), ["out.bin.part"]);
    drop(part);
    assert!(names(dir.path()).is_empty());
}

#[tokio::test]
async fn a_dropped_part_leaves_an_existing_target_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    std::fs::write(&target, b"old").unwrap();
    let mut part = Part::create(&target).await.unwrap();
    part.file.write_all(b"new but failed").await.unwrap();
    drop(part);
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert_eq!(names(dir.path()), ["out.bin"]);
}

#[tokio::test]
async fn a_committed_part_replaces_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    std::fs::write(&target, b"old").unwrap();
    let mut part = Part::create(&target).await.unwrap();
    part.file.write_all(b"new").await.unwrap();
    part.commit(&target).await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    assert_eq!(names(dir.path()), ["out.bin"]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_committed_download_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    let mut part = Part::create(&target).await.unwrap();
    part.file.write_all(b"secret").await.unwrap();
    part.commit(&target).await.unwrap();
    let mode = std::fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_planted_at_the_part_path_is_not_written_through() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"keep").unwrap();
    std::os::unix::fs::symlink(&victim, dir.path().join("out.bin.part")).unwrap();
    let mut part = Part::create(&target).await.unwrap();
    part.file.write_all(b"secret").await.unwrap();
    part.commit(&target).await.unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    assert_eq!(std::fs::read(&target).unwrap(), b"secret");
}

#[tokio::test]
async fn a_fetch_that_fails_leaves_no_file_and_the_target_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    std::fs::write(&target, b"old").unwrap();
    let failed: eyre::Result<()> = write_atomically(&target, async |file| {
        file.write_all(b"half").await?;
        eyre::bail!("the hash did not match")
    })
    .await;
    assert!(failed.unwrap_err().to_string().contains("hash"));
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert_eq!(names(dir.path()), ["out.bin"]);
}

#[tokio::test]
async fn a_fetch_that_succeeds_puts_the_file_at_the_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.bin");
    let size = write_atomically(&target, async |file| {
        file.write_all(b"whole").await?;
        Ok(5)
    })
    .await
    .unwrap();
    assert_eq!(size, 5);
    assert_eq!(std::fs::read(&target).unwrap(), b"whole");
    assert_eq!(names(dir.path()), ["out.bin"]);
}
