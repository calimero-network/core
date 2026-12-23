"""Take named parts of the change out again, so a test that covers each is seen failing."""
import sys

SRC = "crates/node/src/"
NODE = SRC + "node.rs"
UPLOADS = SRC + "node/component/uploads.rs"
POINTS = SRC + "node/restore_points.rs"
EXPORT = SRC + "api/app_export.rs"
INTERNAL = SRC + "api/internal.rs"
LOG = "crates/log/src/machine.rs"
PARTS = {
    "install": [(NODE, "g.applied() > 0 && g.read_local", "g.read_local")],
    "release-wait": [(SRC + "node/component/files.rs", "const RELEASE_WAIT: Duration = Duration::from_secs(2);", "const RELEASE_WAIT: Duration = Duration::from_secs(200);")],
    "bundle": [(SRC + "node/component.rs", "            .filter(|g| has_copy(g))\n            .and_then(|g| g.read_local(|m, _| m.state.bundle.clone()))", "            .and_then(|g| g.read_local(|m, _| m.state.bundle.clone()))")],
    "prepare": [(SRC + "node/component.rs", "                .filter(|g| has_copy(g))\n                .filter_map", "                .filter_map")],
    "tending": [(NODE, "                && g.status().is_leader\n                && g.read_local(|m, _| {\n                    !m.state.initialized", "                && g.read_local(|m, _| {\n                    !m.state.initialized")],
    "digests": [(SRC + "node/digests.rs", "(g.applied() > 0).then(|| g.digests()).flatten()", "g.digests()")],
    "sweep": [(SRC + "node/component/files.rs", "g.applied() == 0 || ", "")],
    "backup-list": [(NODE, " || !has_copy(&g) {", " {")],
    "recovery-list": [(SRC + "node/recovery_disk.rs", "groups.into_iter().filter(|g| has_copy(g))", "groups")],
    "late": [(SRC + "node/component/files.rs", "const LATE_WAIT: Duration = Duration::from_secs(1);", "const LATE_WAIT: Duration = Duration::from_secs(200);")],
    "group-progress": [(NODE, "let g = self.hosted(&app.app_id)?;\n                    return Some(g.read_local(|m, _| ReplicaProgress", "let g = self.hosted_even_empty(&app.app_id)?;\n                    return Some(g.read_local(|m, _| ReplicaProgress"), (INTERNAL, "        .hosted(&body.app)\n", "        .hosted_even_empty(&body.app)\n")],
    "export": [(EXPORT, "node.hosted(&app.app_id)", "node.hosted_even_empty(&app.app_id)"), (EXPORT, ".app_snapshot(group)", ".fresh_snapshot(group)")],
    "restore-point": [(POINTS, "        let g = self\n            .hosted(app_id)", "        let g = self\n            .hosted_even_empty(app_id)"), (POINTS, "if self.hosted(&app.app_id)", "if self.hosted_even_empty(&app.app_id)"), (POINTS, "app_snapshot(&g)", "fresh_snapshot(&g)")],
    "backups": [(NODE, "if !has_copy(g) => continue,", "if !has_copy(g) && g.id() == 0 => continue,"), (SRC + "node/recovery_disk.rs", "app_snapshot(&g)", "fresh_snapshot(&g)")],
    "fuel": [(SRC + "node/component.rs", ".map(|app| match self.replica_group(app) {", ".map(|app| match self.replica_group_even_empty(app) {")],
    "action-walk": [(SRC + "api/actions.rs", "node.next_replica(app, &mut tried)", "({ tried = Vec::<u64>::new(); let _ = &tried; node.other_replica(app) })")],
    "begin-wait": [(UPLOADS, "Self::BeginBody { .. } => FORWARD_TIMEOUT,", "Self::BeginBody { .. } => { let _ = FORWARD_TIMEOUT; PART_FORWARD_TIMEOUT }")],
    "undo-check": [(POINTS, "        self.require_app_state(&found)?;\n", "")],
    "peer-reads": [(INTERNAL, "        .hosted(app)\n", "        .hosted_even_empty(app)\n"), (INTERNAL, "        .hosted(&body.app)\n", "        .hosted_even_empty(&body.app)\n")],
    "stats-wait": [(NODE, "Duration::from_secs(2 * FORWARD_TIMEOUT.as_secs())", "Duration::from_secs(200 * FORWARD_TIMEOUT.as_secs())")],
    "session-at": [(UPLOADS, "let mut leader = at.clone();", "let mut leader: Option<String> = None;")],
    "no-rows": [(LOG, "eyre::ensure!(rows > 0,", "eyre::ensure!(rows < u64::MAX,")],
    "recovery-file": [(SRC + "recovery_disk.rs", "eyre::ensure!(holds_app,", "eyre::ensure!(holds_app || !holds_app,")],
}
for name in sys.argv[1:]:
    for path, there, instead in PARTS[name]:
        text = open(path).read()
        assert there in text, (name, there)
        open(path, "w").write(text.replace(there, instead))
