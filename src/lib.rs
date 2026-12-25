//! Reads the clock that counts the time a machine was suspended.

use std::time::Duration;

#[must_use]
#[cfg(target_os = "linux")]
pub fn boot_clock() -> Option<Duration> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `clock_gettime` writes only the `timespec` it is handed, which outlives the call.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut ts) };
    let (secs, nanos) = (u64::try_from(ts.tv_sec), u32::try_from(ts.tv_nsec));
    (rc == 0).then_some(Duration::new(secs.ok()?, nanos.ok()?))
}

#[cfg(all(test, target_os = "linux"))]
mod boot_clock_tests {
    use std::io;
    use std::process::{Command, Output};

    use super::{boot_clock, Duration};

    const BEFORE: &str = "BOOT_CLOCK_BEFORE_SECS";
    const NAME: &str = "boot_clock_tests::it_counts_the_time_the_machine_was_suspended";
    const SUSPENDED: u64 = 1_000_000;

    /// `args` run in a time namespace, which moves the clocks that count a suspend and no other.
    fn as_if_suspended(args: &[&str]) -> io::Result<Output> {
        Command::new("sudo")
            .args(["-n", "unshare", "--time", "--fork", "--boottime"])
            .arg(SUSPENDED.to_string())
            .args(args)
            .output()
    }

    #[test]
    fn it_counts_the_time_the_machine_was_suspended() {
        let now = boot_clock().unwrap();
        if let Ok(before) = std::env::var(BEFORE) {
            let before = Duration::from_secs(before.parse().unwrap());
            assert!(now >= before + Duration::from_secs(SUSPENDED), "{now:?}");
            return;
        }
        let allowed = as_if_suspended(&["true"]);
        if !allowed.as_ref().is_ok_and(|a| a.status.success()) {
            assert!(std::env::var_os("CI").is_none(), "{allowed:?}");
            eprintln!("SKIPPED: this machine allows no time namespace: {allowed:?}");
            return;
        }
        let before = format!("{BEFORE}={}", now.as_secs());
        let this = std::env::current_exe().unwrap();
        let run = as_if_suspended(&["env", &before, this.to_str().unwrap(), "--exact", NAME]);
        let run = run.unwrap();
        let one_passed = String::from_utf8_lossy(&run.stdout).contains("1 passed");
        assert!(run.status.success() && one_passed, "{run:?}");
    }
}
