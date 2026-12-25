"""Has a checkout's /ops/metrics say how many organization and session groups a node leads, how many
of those hold the read lease, how many rounds this node asked of the organizations' groups, and how
many rounds to the voters it ran as a leader, by kind of group. Both builds get it, and count alike."""

from pathlib import Path

NODE, API = Path("crates/node/src/node.rs"), Path("crates/node/src/api.rs")
LOG = Path("crates/log/src/lib.rs")


def edit(path, old, new):
    text = path.read_text()
    assert text.count(old) == 1, (path, old)
    path.write_text(text.replace(old, new))


LOG.write_text(LOG.read_text() + '''
/// Rounds to the voters, by group.
pub static BENCH_VOTED: std::sync::Mutex<std::collections::BTreeMap<GroupId, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());
/// Rounds this node asked of the organizations' groups.
pub static BENCH_ASKED: AtomicU64 = AtomicU64::new(0);
''')
at = "                Ok(linearizer) => {\n"
edit(LOG, at, at + "                    *BENCH_VOTED.lock().unwrap().entry(self.id).or_default() += 1;\n")

before, name, after = NODE.read_text().partition("    async fn tenant_fresh_with(")
at = "rounds.round(lease, Box::pin(read)).await"
assert at in after[:1500]
after = after.replace(at, '''rounds.round(lease, Box::pin(async {
                calimero_log::BENCH_ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                read.await
            })).await''', 1)
NODE.write_text(before + name + after)
edit(NODE, "    fn family_groups(&self)", '''    /// Rounds to the voters of root, the organizations' groups and the session groups.
    pub(crate) fn bench_voted(&self) -> [u64; 3] {
        let voted = calimero_log::BENCH_VOTED.lock().unwrap();
        let of = |id: GroupId| voted.get(&id).copied().unwrap_or(0);
        let tenants = self.tenants.read().unwrap();
        [
            of(self.system.id()),
            tenants.values().map(|g| of(g.id())).sum(),
            self.hosted_sessions().iter().map(|g| of(g.id())).sum(),
        ]
    }

    pub(crate) fn family_groups(&self)''')
at = '''    let _r = writeln!(
        out,
        "# HELP calimero_system_read_rounds_total '''
edit(API, at, '''    let led: Vec<_> = node.family_groups().into_iter().filter(|g| g.status().is_leader).collect();
    let _r = writeln!(out, "bench_groups_led {}", led.len());
    let _r = writeln!(out, "bench_groups_leased {}", led.iter().filter(|g| g.read_lease()).count());
    let asked = calimero_log::BENCH_ASKED.load(std::sync::atomic::Ordering::Relaxed);
    let _r = writeln!(out, "bench_org_asked {asked}");
    for (kind, n) in ["system", "org", "session"].iter().zip(node.bench_voted()) {
        let _r = writeln!(out, "bench_{kind}_voted {n}");
    }
''' + at)
