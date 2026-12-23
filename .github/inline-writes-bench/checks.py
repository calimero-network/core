"""Runs the tests a branch adds or changes, then takes each guard out once and says which test
noticed: checks.py CASES [tests | I/N], all of it, the tests alone or the I-th of N parts of the
breaks. Run in the branch's checkout."""

import re
import subprocess
import sys

LOG = "cargo test -p calimero-log --all-features --no-fail-fast "
NODE = "cargo test -p calimero-node --no-fail-fast "
N, L = "crates/node/src/", "crates/log/src/"
ANY_FILE = """|| std::fs::read_dir(&at).into_iter().flatten().flatten().any(|e| e.file_name().to_string_lossy()
    .split('.').next().and_then(|i| i.parse::<u64>().ok()).is_some_and(|i| i >= applied))"""
AGAIN = """if subject == "%s" { let _gone = std::fs::remove_dir_all(&at); }
        if off_workers(|| self.backups_written.holds(&at, g.id(), applied)) {"""
RECOVERY = NODE + "--lib --test it -- recovery_disk an_idle_apps_old_segments"
LEASES = "--test cluster -- --test-threads 1 "
TEN = "f=0; for i in 1 2 3 4 5 6 7 8 9 10; do %s || f=1; done; exit $f"
BOTH = "a_follower_that_is_down_does_not_hold_the_log a_node_joins_though_writes"
CASES = {
    "merge-log": ([LOG.replace("--all-features", "--all-features --lib --tests")], []),
    "merge-node": ([NODE + "--lib --test it -- usage openapi", "cargo run -q -p calimero-client-gen && git diff --exit-code && echo test result: generated files are current"], []),
    "merge-merod": (["cargo test -p merod --no-fail-fast"], []),
    "merge-clippy": (["cargo clippy -p calimero-log -p calimero-node -p calimero-client -p merod --all-targets --all-features -- -D warnings"], []),
    "installs": (["cargo test -p calimero-log --all-features --test cluster --no-run; f=0; for i in 1 2; do timeout 120 cargo test -q -p calimero-log --all-features "
                  "--test cluster -- --nocapture a_node_that_installs || f=1; done; exit $f"],
        [("a heartbeat's answer does not count", L + "network.rs", r"\(answers\(t\.target\) \|\| heard\(\)\)", "(heard() || (false && answers(t.target)))", LOG + "--test cluster -- a_node_that_installs")]),
    "elects": (["cargo test -p calimero-log --all-features --lib --no-run; f=0; for i in $(seq 40); do cargo test -q -p calimero-log --all-features "
                "--lib -- --test-threads 12 sizes:: >out 2>&1 || { f=$((f+1)); grep -A1 'panicked at' out; }; done; echo test result: $f of 40 failed; exit $((f>0))"], []),
    "no-pause": (
        [LOG + "--lib", "cargo clippy -p calimero-log --all-targets --all-features -- -D warnings"],
        [("its rows are cached", L + "store.rs", r"opts\.fill_cache\(false\)", "opts.fill_cache(true)", LOG + "--lib -- a_count_caches")]),
    "at-once": (["for i in 1 2 3 4 5; do cargo test -q -p calimero-log --all-features --test cluster -- a_transfer_holds_the_log || exit 1; done"],
        [("a hold breaks at once, short transfer", L + "cut.rs", r"budget\.saturating_mul\(HELD_BUDGETS\)", "budget.saturating_mul(HELD_BUDGETS - HELD_BUDGETS)", LOG + "--test cluster -- a_transfer_holds_the_log"),
         ("a hold breaks at once, unit", L + "cut.rs", r"budget\.saturating_mul\(HELD_BUDGETS\)", "budget.saturating_mul(HELD_BUDGETS - HELD_BUDGETS)", LOG + "--lib -- cut::")]),
    "held": ([
        "cargo test -p calimero-log --all-features --test cluster --no-run; f=0; for i in 1 2; do timeout 120 cargo test -q -p calimero-log --all-features "
        "--test cluster -- --nocapture a_node_joins_though_writes || f=1; done; exit $f"],
        [("nothing holds the log", L + "cut.rs", r"\.min_by_key\(\|h\| h\.after\);", ".min_by_key(|h| h.after).filter(|_| false);", LOG + "--test cluster -- --nocapture a_node_joins_though_writes"),
         ("a hold breaks at once", L + "cut.rs", r"budget\.saturating_mul\(HELD_BUDGETS\)", "budget.saturating_mul(HELD_BUDGETS - HELD_BUDGETS)", LOG + "--test cluster -- --nocapture a_node_joins_though_writes")]),
    "mute": (["for i in 1 2 3; do cargo test -q -p calimero-log --all-features --test cluster -- --nocapture a_slow_transfer_holds; done"],
        [("an answered piece does not count", L + "network.rs", r"sending\.heard\(\);", "", LOG + LEASES + "--nocapture a_slow_transfer_holds")]),
    "ten-old": ([TEN % (LOG + LEASES + BOTH)], []),
    "ten-new": ([TEN % (LOG + LEASES + BOTH), TEN % (LOG + LEASES + "a_slow_transfer_holds a_follower_that_hangs a_large_cut")], []),
    "log-cut-5": (
        [LOG.replace("--all-features", "--all-features --lib --tests"),
         "cargo test -p merod --no-fail-fast -- raft_config",
         NODE + "--test it -- replication usage_survives component_files::a_snapshot_install",
         "cargo clippy -p calimero-log -p calimero-node -p merod --all-targets --all-features -- -D warnings"],
        [("the cut is not measured before", L + "lib.rs", r"log\.measure\(cut\.through\)", "log.measure(0)", LOG + LEASES + "a_large_cut"),
         ("what was measured is not used", L + "store.rs", r"Some\(bytes\) => Some\(bytes\),", "Some(_) => None,", LOG + "--lib -- a_cut_of_much_log"),
         ("a removed group's count is not waited for", L + "lib.rs", r"let _log = self\.reopen\.log\.lock_size\(\);", "", LOG + "--lib -- a_group_removed_during"),
         ("a transfer to a node that hangs holds", L + "network.rs", r"\(answers\(t\.target\) \|\| heard\(\)\)", "(answers(t.target) || heard() || true)", LOG + LEASES + "a_follower_that_hangs"),
         ("an answered piece does not count", L + "network.rs", r"sending\.heard\(\);", "", LOG + LEASES + "a_slow_transfer_holds"),
         ("a transfer ends another", L + "network.rs", r"transfers\.fetch_add\(1", "transfers.fetch_add(0", LOG + "--lib -- a_transfer_counts"),
         ("entries not applied are left out", L + "cut.rs", r"self\.last\.saturating_sub\(self\.purged\)", "self.applied.saturating_sub(self.purged)", LOG + "--lib -- cut::")]),
    "recovery-2": (
        [NODE + "--test it -- an_accounts_apps_come_back"],
        [("an old cluster's segment stands", N + "node/recovery_disk.rs", r"\|\| super::off_workers\(\|\| segment_opens\(&path, file_key, hash\)\)", "|| segment_opens(&path, file_key, hash) || path.exists()",
          NODE + "--test it -- an_accounts_apps_come_back")]),
    "deadlines-log": (
        [LOG.replace("--all-features", "--all-features --lib --tests"),
         "cargo clippy -p calimero-log -p calimero-node --all-targets --all-features -- -D warnings"],
        [("a vote has no end", L + "network.rs", r"self\.batcher\.election_ttl", "Duration::from_secs(30)", LOG + "--test hung_peer"),
         ("a batch has no end", L + "network.rs", r"timeout\(self\.election_ttl", "timeout(self.election_ttl.max(Duration::from_secs(30))", LOG + "--test hung_peer")]),
    "deadlines-node": (
        [NODE + "--test it -- connections_to_a_peer access_gate --nocapture"],
        [("no request has an end", L + "lib.rs", r"Duration::from_millis\(config\.election_max_ms\)", "Duration::from_secs(30)", NODE + "--test it -- connections_to_a_peer")]),
    "log-cut-4": (
        [LOG.replace("--all-features", "--all-features --lib --tests"),
         "cargo test -p merod --no-fail-fast -- raft_config",
         NODE + "--test it -- replication usage_survives component_files::a_snapshot_install",
         "cargo clippy -p calimero-log -p calimero-node -p merod --all-targets --all-features -- -D warnings"],
        [("a log not counted is not cut", L + "lib.rs", r"cut::decide_uncounted\(purged, covered\)\?", "cut::decide_uncounted(purged, covered).filter(|_| false)?", LOG + "--lib -- a_group_whose_count_never_ends"),
         ("a follower takes no snapshot meanwhile", L + "lib.rs", r"\(follows && by_size\(\)\)", "(follows && (by_size() || true))", LOG + "--lib -- a_follower_snapshots_by"),
         ("a follower always takes one", L + "lib.rs", r"\(follows && by_size\(\)\)", "(follows && by_size() && false)", LOG + "--lib -- a_follower_snapshots_by")]),
    "recovery-1": (
        [RECOVERY, "cargo test -p meroctl --no-fail-fast -- a_restored_apps_file",
         "cargo clippy -p calimero-node -p meroctl --all-targets --all-features -- -D warnings"],
        [
            ("a segment that comes late is left out", N + "node/recovery_disk.rs", r"(?s)pass\.written \+= usize::from\(\s*self\.write_recovery_app\(.*?\.await\?,\s*\);",
             "if !self.write_recovery_app(&g, &app, &holder, &at, &to, &signer).await? { return Ok(()); }",
             NODE + "--test it -- an_idle_apps_old_segments"),
            ("an app not open is not counted", N + "node/recovery_disk.rs", r"&& !open\.contains\(&a\.group\)", "&& !open.contains(&a.group) && a.replicas.is_empty()",
             NODE + "--test it -- an_idle_apps_old_segments"),
            ("a segment's age is from its writing", N + "node/recovery_disk.rs", r"if age > SEGMENT_SEEN \{", "if age > SEGMENT_SEEN * 10_000 {",
             NODE + "--lib -- a_segment_goes_a_week"),
            ("an old cluster's segment stands", N + "node/recovery_disk.rs", r"\|\| super::off_workers\(\|\| segment_opens\(&path, file_key, hash\)\)", "|| segment_opens(&path, file_key, hash) || path.exists()",
             NODE + "--test it -- an_accounts_apps_come_back"),
            ("code sealed to an old key stands", N + "node/recovery_disk.rs", r"opened\.header\.recipient == hex::encode\(to\)\);", "!opened.header.recipient.is_empty());",
             NODE + "--test it -- only_this_nodes_own"),
            ("an old cluster's app file stands", N + "node/recovery_disk.rs", r"&& h\.signing_key == hex::encode\(self\.receipt_public\(\)\)", "", NODE + "--test it -- only_this_nodes_own"),
            ("meroctl takes the highest index", "crates/meroctl/src/ops.rs", r"\(a\.1\.written_at, &a\.0\)\.cmp\(&\(b\.1\.written_at, &b\.0\)\)", "a.0.cmp(&b.0)",
             "cargo test -p meroctl --no-fail-fast -- a_restored_apps_file"),
        ]),
    "followers-4": (
        [NODE + "--test it -- a_second_backup_of_idle",
         "cargo clippy -p calimero-node --all-targets --all-features -- -D warnings"],
        [(f"{group} is really backed up again on every pass", N + "node.rs", r"if off_workers\(\|\| self\.backups_written\.holds\(&at, g\.id\(\), applied\)\) \{",
          AGAIN % group, NODE + "--test it -- a_second_backup_of_idle") for group in ("session-3", "system")]),
    "count-rest": (
        [LOG + "--lib", "cargo clippy -p calimero-log --all-targets --all-features -- -D warnings"],
        [("no rest", L + "store.rs", r"std::thread::sleep\(began\.elapsed\(\)\);", "let _none = began.elapsed();", LOG + "--lib -- a_count_rests"),
         ("its rows are cached", L + "store.rs", r"opts\.fill_cache\(false\)", "opts.fill_cache(true)", LOG + "--lib -- a_count_rests")]),
    "log-cut-3": (
        [LOG.replace("--all-features", "--all-features --lib --tests"),
         "cargo test -p merod --no-fail-fast -- snapshot_flags",
         NODE + "--test it -- replication usage_survives component_files::a_snapshot_install",
         "cargo clippy -p calimero-log -p calimero-node -p merod --all-targets --all-features -- -D warnings"],
        [("a log not counted is not cut", L + "lib.rs", r"let cut = cut::decide_uncounted\(purged, applied, covered, on_disk\)\?;", "let cut = cut::decide_uncounted(purged, applied, covered, on_disk).filter(|_| false)?;",
          LOG + "--lib -- a_group_whose_count_never_ends")]),
    "log-cut-2": (
        [LOG.replace("--all-features", "--all-features --lib --tests"),
         "cargo test -p merod --no-fail-fast -- snapshot_flags",
         NODE + "--test it -- replication usage_survives component_files::a_snapshot_install",
         "cargo clippy -p calimero-log -p calimero-node -p merod --all-targets --all-features -- -D warnings"],
        [
            ("no snapshot to cut to", L + "lib.rs", r"if cut\.snapshot \{", "if false {", LOG + "--test cluster -- by_default"),
            ("a count drifts", L + "machine.rs", r"st\.size\.plus\(tx\.size_change\(\)\)", "st.size.plus(tx.size_change() / 2)", LOG + "--lib -- the_counts_stay_exact"),
            ("the flag counts without a fixed cadence", "crates/merod/src/node_config.rs", r"snapshot_scale_bytes == Some\(0\)", "{ let _ = snapshot_scale_bytes; true }",
             "cargo test -p merod --no-fail-fast -- snapshot_flags"),
        ]),
    "followers-3": (
        [NODE + "--lib --test it -- last_written recovery_disk backup restore an_idle_apps_old_segments seal_wait",
         "cargo clippy -p calimero-node --all-targets --all-features -- -D warnings"],
        [
            ("the file just written may go", N + "recovery_disk.rs", r"files\.retain\(\|path\| Some\(path\.as_path\(\)\) != written\);", "",
             NODE + "--lib -- from_the_future"),
            ("a replaced state stays noted", N + "node/restore.rs", r"(?s)self\.backups_written\s*\.forget\(&dir\.join\(crate::backup::SYSTEM\)\);", "let _ = dir;",
             NODE + "--test it -- a_cluster_comes_back_from_its_recovery"),
            ("another cluster's file counts", N + "node/recovery_disk.rs", r"&& h\.cluster == self\.config\.cluster", "", NODE + "--test it -- only_this_nodes_own"),
            ("another node's file counts", N + "node/recovery_disk.rs", r"&& h\.node == self\.config\.node_id", "", NODE + "--test it -- only_this_nodes_own"),
            ("a file for the old key counts", N + "node/recovery_disk.rs", r"&& h\.recipient == hex::encode\(to\)", "", NODE + "--test it -- only_this_nodes_own"),
            ("the group is not compared", N + "last_written.rs", r"w\.group == group\s*&& ", "", NODE + "--lib -- last_written"),
            ("a new key is not noticed", N + "node/recovery_disk.rs", r"\.join\(hex::encode\(to\)\)", "", NODE + "--test it -- only_this_nodes_own"),
        ]),
    "followers": (
        [LOG + "--lib --test cluster -- seals:: snapshot_leases",
         NODE + "--lib --test it -- last_written recovery_disk backup restore an_idle_apps_old_segments seal_wait"],
        [
            ("an idle app's segments not listed", N + "node/recovery_disk.rs", r"(?s)listed\s*\.entry\(at\.clone\(\)\)\s*\.or_default\(\)\s*\.extend\(.*?\);",
             """if !self.recovery.apps.holds(&at.join(format!("app-{app_id}.")), g.id(), g.applied()) {
                 listed.entry(at.clone()).or_default().extend(segments().iter().map(|h| segment_name(&app_id, h))); }""",
             NODE + "--test it -- an_idle_apps_old_segments"),
            ("a file found in the directory counts", N + "node.rs", r"self\.backups_written\.holds\(&at, g\.id\(\), applied\)",
             "self.backups_written.holds(&at, g.id(), applied) " + ANY_FILE, NODE + "--test it -- founded_again"),
            ("the group is not compared", N + "last_written.rs", r"w\.group == group\s*&& ", "", NODE + "--lib -- last_written"),
            ("its files are not looked at", N + "last_written.rs", r"w\.files\.iter\(\)\.all\(as_written\)", "{ let _ = as_written; true }",
             NODE + "--lib --test it -- last_written idle_groups"),
            ("a damaged backup stays", N + "backup.rs", r"(?s)if find\(dir, cluster_key, &manifest\.app, Some\(&name\)\).*?\{", "if out.exists() {",
             NODE + "--test it -- idle_groups"),
            ("the highest index is kept", N + "recovery_disk.rs", r"at\.unwrap_or_default\(\)", "{ let _ = at; 0 }",
             NODE + "--lib --test it -- the_newest_files a_restored_app_is_written"),
            ("the check waits for the record", L + "machine.rs", r"state\.flags\.snapshot_record\.try_lock\(\)",
             "state.flags.snapshot_record.lock().map_err(std::sync::TryLockError::Poisoned)", LOG + "--lib -- a_check_does_not_wait"),
            ("a stopped core fails the seal", L + "lib.rs", r"let _told = self\.snapshot_now\(\)\.await;", "self.snapshot_now().await?;",
             LOG + "--test cluster -- the_core_has_stopped"),
        ]),
    "log-cut": (
        [LOG + "--lib --test cluster --test sim"],
        [("a broken hold is told again", L + "cut.rs", r"self\.through\.load\(Ordering::Relaxed\) > purged", "purged > u64::MAX - 1", LOG + "--lib -- cut::")]),
    "sizes": (
        [LOG + "--lib", "cargo clippy -p calimero-log --all-targets --all-features -- -D warnings"],
        [("the sizes keep their field names", L + "sizes.rs", r'#\[serde\(from = "\w+", into = "\w+"\)\]\n', "", LOG + "--lib -- the_stored_sizes")]),
}


def run(command):
    out = subprocess.run(command, shell=True, capture_output=True, text=True, timeout=1500)
    text = out.stdout + out.stderr
    failed = sorted({n.split("::")[-1] for n in re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)})
    ran = sum(map(int, re.findall(r"^test result: .*? (\d+) passed", text, re.M)))
    return out.returncode, failed, ran, text


def panics(text):
    """Each panic's message: the end of a long output does not hold them all."""
    lines = text.splitlines()
    at = [i for i, line in enumerate(lines) if "panicked at" in line]
    return "\n".join("\n".join(line[:600] for line in lines[i:i + 8]) for i in at[:12])


def main():
    tests, breaks = CASES[sys.argv[1]]
    part = sys.argv[2] if len(sys.argv) > 2 else ""
    if part == "tests":
        breaks = []
    elif part:
        i, n = map(int, part.split("/"))
        tests, breaks = [], breaks[i - 1::n]
    bad = False
    print("| run | result |\n|---|---|")
    for command in tests:
        code, failed, ran, text = run(command)
        for ln in re.findall(r"^HELD .*|^called .*|^ +left: .*|^CUT .*|^test result.*", text, re.M):
            print(ln[:300], file=sys.stderr, flush=True)
        for ln in re.findall(r"^connections open at most.*", text, re.M):
            print(ln, file=sys.stderr, flush=True)
        print(f"| `{command}` | {'passed' if code == 0 else 'FAILED'}, {ran} tests passed {failed or ''} |", flush=True)
        if code:
            bad = True
            print(panics(text), "\n...\n", text[-12000:], file=sys.stderr, flush=True)
    for name, path, pattern, new, command in breaks:
        before = open(path).read()
        after, n = re.subn(pattern, lambda _: new, before, count=1)
        assert n == 1, f"{name}: nothing to break in {path}"
        open(path, "w").write(after)
        try:
            code, failed, ran, text = run(command)
        finally:
            open(path, "w").write(before)
        noticed = bool(failed)
        for ln in re.findall(r"^CUT .*", text, re.M):
            print(ln[:300], file=sys.stderr, flush=True)
        print(panics(text), file=sys.stderr, flush=True)
        print(f"| without: {name} | {'red: ' + ', '.join(failed) if noticed else 'NOT NOTICED'} |", flush=True)
        if not noticed:
            bad = True
            print(text[-6000:], file=sys.stderr, flush=True)
    sys.exit(bad)


main()
