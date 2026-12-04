use std::env;

use super::run;

#[test]
fn returns_trimmed_stdout() {
    let out = run("git", &["--version"], &env::temp_dir()).expect("git must run");
    assert!(out.starts_with("git version"), "{out}");
    assert_eq!(out, out.trim());
}

#[test]
fn a_failure_names_the_command_and_its_stderr() {
    let err = run("git", &["no-such-subcommand"], &env::temp_dir()).expect_err("must fail");
    let message = err.to_string();
    assert!(
        message.contains("`git no-such-subcommand` failed"),
        "{message}"
    );
    assert!(message.contains("stderr:"), "{message}");
}
