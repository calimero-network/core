"""Take named parts of the change out again, so a test that covers each is seen failing."""
import sys

NODE = "crates/node/src/node.rs"
UPLOADS = "crates/node/src/node/component/uploads.rs"
PARTS = {
    "public-view": ("crates/node/src/api/bytes_egress.rs", "let g = self.ready_group(app)?;", "let g = self.hosted(&app.app_id)?;"),
    "body": (UPLOADS, "} else if let Some(g) = self.ready_group(app) {", "} else if let Some(g) = self.replica_group(app) {"),
    "body-rotation": (UPLOADS, "self.next_replica(app, &mut tried)", "{ let _ = &mut tried; let t: &mut Vec<u64> = &mut tried; t.clear(); self.other_replica(app) }"),
    "action-stream": ("crates/node/src/api/actions.rs", "node.ready_group(app)", "node.replica_group(app)"),
    "stats": (NODE, "        if let Some(g) = self.ready_group(app) {\n            if !strong {", "        if let Some(g) = self.hosted(&app.app_id) {\n            if !strong {"),
    "last-write": (NODE, "        if let Some(g) = self.ready_group(app) {\n            return Some(g.read_local(|m, _| ReplicaProgress {", "        if let Some(g) = self.hosted(&app.app_id) {\n            return Some(g.read_local(|m, _| ReplicaProgress {"),
    "xcalls": (NODE, "if let Some(g) = self.ready_group(app) {\n            return Ok(g.read_local(|m, _| m.xcalls_report()));", "if let Some(g) = self.hosted(&app.app_id) {\n            return Ok(g.read_local(|m, _| m.xcalls_report()));"),
    "view-not-started": (NODE, "None => Err(ApiError::unavailable(NOT_STARTED)),", "None => Err(ApiError::unsupported_engine()),"),
    "command-not-started": (NODE, "None => return Err(WriteError::Unavailable(NOT_STARTED.into())),", "None => crate::app::WASMER_GONE,"),
    "earlier-view": (NODE, 'Ok(api) if api.code == "UNSUPPORTED_ENGINE" => ApiError::unavailable(&api.message),', ""),
    "earlier-command": (NODE, "if !a.conflict && !from_empty_copy(&a) {", "if !a.conflict || from_empty_copy(&a) {"),
    "node-key": ("crates/node/src/node/component.rs", 'r.idempotency_key = Some(format!(\n                "{}{}",\n                crate::app::NODE_KEY_PREFIX,\n                calimero_identity::b64url(&calimero_identity::random::<16>())\n            ));', ""),
    "empty-copy": (NODE, "self.replica_group(app).filter(|g| has_copy(g))", "self.replica_group(app).filter(|g| has_copy(g) || g.status().leader.is_some())"),
}
for name in sys.argv[1:]:
    path, there, instead = PARTS[name]
    text = open(path).read()
    assert text.count(there) == 1, (name, text.count(there))
    open(path, "w").write(text.replace(there, instead))
