"""Has a checkout's /ops/metrics say how many organization and session groups a node leads, and how
many of those hold the read lease. Both builds get it; nothing a call runs changes."""

from pathlib import Path

NODE, API = Path("crates/node/src/node.rs"), Path("crates/node/src/api.rs")


def edit(path, old, new):
    text = path.read_text()
    assert text.count(old) == 1, (path, old)
    path.write_text(text.replace(old, new))


edit(NODE, "    fn family_groups(&self)", "    pub(crate) fn family_groups(&self)")
at = '''    let _r = writeln!(
        out,
        "# HELP calimero_system_read_rounds_total '''
edit(API, at, '''    let led: Vec<_> = node.family_groups().into_iter().filter(|g| g.status().is_leader).collect();
    let _r = writeln!(out, "bench_groups_led {}", led.len());
    let _r = writeln!(out, "bench_groups_leased {}", led.iter().filter(|g| g.read_lease()).count());
''' + at)
