//! Who reads a pipeline run's files, results and text: its starter, its organization's owners
//! and the accounts an owner granted that run to (`Feature::PipelineRunReaders`). Everyone else
//! who may see the run at all gets [`status_only`]. The run view, list, events and receipt apply
//! it to the leader's answer on the node that serves the request; a step's compute run and the
//! run-private files are judged by the app's leader
//! ([Pipeline run access](https://calimero-network.github.io/core/protocol/compute-actions/#pipeline-run-access)).

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use super::{fresh_record, Principal};
use crate::component::started_or_granted;
use crate::error::ApiError;
use crate::node::{Node, ViewRequest, PIPELINE_VIEW};
use crate::types::{AppRecord, Caller, OrgRole};

const MAX_STEP_TEXT_BYTES: usize = 512; // a step's error text, as a reader sees it

/// The run fields a reader without the run's rights sees.
const RUN_SHOWN: [&str; 17] = [
    "id",
    "pipeline",
    "version",
    "hash",
    "computeBundle",
    "modules",
    "owner",
    "caller",
    "payer",
    "startTsMs",
    "state",
    "cancelRequested",
    "failFast",
    "stopping",
    "steps",
    "endTsMs",
    "retryOf",
];

/// The step fields a reader without the run's rights sees.
const STEP_SHOWN: [&str; 8] = [
    "status",
    "resultsTooLarge",
    "fan",
    "finished",
    "failedItems",
    "cachedCount",
    "cachedItems",
    "cached",
];

/// The caller as a run read judges it: a plain key reads as its account does, a pipeline key only
/// as itself, so it is the starter of what it started and no more.
pub(super) fn reader(p: &Principal) -> Caller {
    match &p.caller {
        Caller::ApiKey { account, .. } if !p.pipeline_key() => Caller::Account {
            account: account.clone(),
        },
        caller => caller.clone(),
    }
}

/// Whether `who` reads the run `starter` started, which `readers` were granted, in full.
pub(super) fn reads(
    node: &Node,
    app: &AppRecord,
    who: &Caller,
    starter: &Caller,
    readers: &BTreeSet<String>,
) -> bool {
    started_or_granted(who, starter, readers) || is_owner(node, app, who)
}

/// Whether `who` is an owner of the app's organization: an account, or a plain key read as its
/// account. A pipeline key is no owner, so it reads only what it started or was granted.
pub(super) fn is_owner(node: &Node, app: &AppRecord, who: &Caller) -> bool {
    matches!(who, Caller::Account { account } if owns(node, app, account))
}

pub(super) fn owns(node: &Node, app: &AppRecord, account: &str) -> bool {
    node.sys(|s| {
        fresh_record(s, app).is_some_and(|app| {
            s.orgs
                .get(&app.org)
                .is_some_and(|o| o.role(account) == Some(OrgRole::Owner))
        })
    })
}

/// Whether `who` may act on a run as its starter or an owner does, as a retry: a reader the owner
/// granted reads the run and does not act on it.
pub(super) fn acts_view(node: &Node, app: &AppRecord, who: &Caller, run: &Value) -> bool {
    let Ok(starter) = serde_json::from_value::<Caller>(run["caller"].clone()) else {
        return false;
    };
    reads(node, app, who, &starter, &BTreeSet::new())
}

/// The run-private files (`FileSeal::private`) `who` may list, describe and export: all of them
/// for an owner of the app's organization, else the final outputs of the live runs `who` started
/// or was granted.
pub(super) struct PrivateFiles {
    all: bool,
    ids: BTreeSet<String>,
}

impl PrivateFiles {
    pub(super) fn may(&self, id: &[u8; 32]) -> bool {
        self.all || self.ids.contains(&hex::encode(id))
    }
}

pub(super) async fn private_files(
    node: &Node,
    app: &AppRecord,
    who: &Caller,
) -> Result<PrivateFiles, ApiError> {
    if is_owner(node, app, who) {
        return Ok(PrivateFiles {
            all: true,
            ids: BTreeSet::new(),
        });
    }
    let answer = node
        .view(&ViewRequest {
            app_id: app.app_id.clone(),
            method: PIPELINE_VIEW.to_owned(),
            args: json!({ "readable": true }),
            caller: who.clone(),
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await?;
    let ids = serde_json::from_value(answer.result["files"].clone()).unwrap_or_default();
    Ok(PrivateFiles { all: false, ids })
}

/// [`PrivateFiles`] of one request, asked for once and only when a private file turns up.
pub(super) struct PrivateReach<'a> {
    node: &'a Node,
    app: &'a AppRecord,
    who: Caller,
    files: tokio::sync::OnceCell<PrivateFiles>,
}

impl<'a> PrivateReach<'a> {
    pub(super) fn new(node: &'a Node, app: &'a AppRecord, who: Caller) -> Self {
        Self {
            node,
            app,
            who,
            files: tokio::sync::OnceCell::new(),
        }
    }

    pub(super) async fn may(&self, id: &[u8; 32]) -> Result<bool, ApiError> {
        let files = self
            .files
            .get_or_try_init(|| private_files(self.node, self.app, &self.who))
            .await?;
        Ok(files.may(id))
    }
}

/// [`reads`] for a run as the leader's view shows it.
pub(super) fn reads_view(node: &Node, app: &AppRecord, who: &Caller, run: &Value) -> bool {
    let Ok(starter) = serde_json::from_value::<Caller>(run["caller"].clone()) else {
        return false;
    };
    let readers: BTreeSet<String> =
        serde_json::from_value(run["readers"].clone()).unwrap_or_default();
    reads(node, app, who, &starter, &readers)
}

/// A step's error text as a reader sees it: no control characters, at most
/// [`MAX_STEP_TEXT_BYTES`] bytes.
pub(super) fn clean(text: &str) -> String {
    let mut out: String = text.chars().filter(|c| !c.is_control()).collect();
    if out.len() > MAX_STEP_TEXT_BYTES {
        let mut cut = MAX_STEP_TEXT_BYTES;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// The run with each step's error text cleaned.
fn cleaned(mut run: Value) -> Value {
    if let Some(steps) = run["steps"].as_object_mut() {
        for step in steps.values_mut() {
            if let Some(reason) = step["reason"].as_str().map(clean) {
                step["reason"] = json!(reason);
            }
        }
    }
    run
}

/// The run's status, timing and step states: nothing it read or made, no error text and no cost.
/// Only the fields named in [`RUN_SHOWN`] and [`STEP_SHOWN`] come through, with the maps a
/// typed client expects left empty.
fn status_only(run: &Value) -> Value {
    let mut out = Map::new();
    for key in RUN_SHOWN {
        if let Some(v) = run.get(key) {
            let _prev = out.insert(key.to_owned(), v.clone());
        }
    }
    let _prev = out.insert("inputs".to_owned(), json!({}));
    let _prev = out.insert("params".to_owned(), json!({}));
    if let Some(steps) = run["steps"].as_object() {
        let shown = steps.iter().map(|(name, step)| {
            let kept: Map<String, Value> = STEP_SHOWN
                .iter()
                .filter_map(|k| step.get(*k).map(|v| ((*k).to_owned(), v.clone())))
                .collect();
            (name.clone(), Value::Object(kept))
        });
        let _prev = out.insert("steps".to_owned(), Value::Object(shown.collect()));
    }
    Value::Object(out)
}

/// The run as `who` sees it.
pub(super) fn shown(node: &Node, app: &AppRecord, who: &Caller, run: Value) -> Value {
    if run.is_null() {
        run
    } else if reads_view(node, app, who, &run) {
        cleaned(run)
    } else {
        status_only(&run)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_loses_control_characters_and_is_cut_on_a_character() {
        assert_eq!(clean("bad\u{1b}[31m\nline\0"), "bad[31mline");
        let long = "é".repeat(400);
        let cut = clean(&long);
        assert!(
            cut.len() <= MAX_STEP_TEXT_BYTES && cut.len() > 500,
            "{}",
            cut.len()
        );
        assert!(cut.chars().all(|c| c == 'é'));
    }

    #[test]
    fn a_status_only_run_names_no_file_cost_or_text() {
        let run = json!({
            "id": "r", "state": "failed", "startTsMs": 1, "inputs": { "docs": ["f"] },
            "inputFiles": { "f": { "sha256": "h" } }, "params": { "k": "v" },
            "cost": { "maxCost": "5" }, "costSoFar": "1", "limits": { "a": { "fuel": 3 } },
            "readers": ["x"],
            "steps": { "a": {
                "status": "failed", "reason": "secret", "finished": 1, "failedItems": 0,
                "cachedItems": 0, "cached": false, "fan": { "total": 1 },
                "outputs": [{ "id": "o", "size": 1, "sha256": "h" }], "result": 4, "cost": "2",
            } },
        });
        let seen = status_only(&run);
        assert_eq!(seen["state"], "failed");
        assert_eq!(seen["steps"]["a"]["status"], "failed");
        assert_eq!(seen["inputs"], json!({}));
        assert_eq!(seen["params"], json!({}));
        let text = seen.to_string();
        for private in [
            "sha256", "secret", "\"cost", "fuel", "\"o\"", "\"f\"", "readers", "limits",
        ] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }
}
