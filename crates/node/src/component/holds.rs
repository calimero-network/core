//! The file holds of compute runs: which files a run may name as inputs, and the pins, holds
//! and final-output counts its inputs and outputs keep on the app's sealed files.

use std::collections::BTreeMap;

use calimero_log::StateTx;

use super::parse_hex32;
use super::runs::RunInputRef;
use crate::app::AppMachine;
use crate::types::Caller;

impl AppMachine {
    /// The marks of `ids` as the app's sealed files hold them; none when one is not held.
    pub(super) fn file_refs<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a String>,
    ) -> Option<Vec<RunInputRef>> {
        let blobs = &self.state.component.blobs.records;
        ids.into_iter()
            .map(|id| {
                let record = blobs.get(&parse_hex32(id)?)?;
                let seal = Some(&record.file).filter(|f| !f.log)?;
                Some(RunInputRef {
                    id: id.clone(),
                    size: record.size,
                    sha256: hex::encode(&seal.sha256.0),
                })
            })
            .collect()
    }

    /// Adds `delta` references to each distinct file in `ids`.
    pub(super) fn pin_files<'a>(
        &mut self,
        tx: &mut StateTx<'_>,
        ids: impl IntoIterator<Item = &'a String>,
        delta: i64,
        ts_ms: u64,
    ) {
        let mut deltas = BTreeMap::new();
        for id in ids.into_iter().filter_map(|i| parse_hex32(i)) {
            *deltas.entry(id).or_insert(0) += delta;
        }
        self.state.component.blobs.count(tx, &deltas, ts_ms);
    }

    /// Holds each of the app's sealed files `ids` names ([`crate::component::blobs::FileSeal::held`]).
    pub(super) fn hold_files<'a>(
        &mut self,
        tx: &mut StateTx<'_>,
        ids: impl Iterator<Item = &'a String>,
    ) {
        for id in ids.filter_map(|id| parse_hex32(id)) {
            self.state.component.blobs.hold(tx, &id);
        }
    }

    /// Whether `caller` may name the sealed file `id` as an input of a new run
    /// ([`crate::component::blobs::FileSeal::named_by`]). A key's uploads carry its name and,
    /// for a key that acts as the person, the account's; apply cannot tell the two apart, so the
    /// API (which can) holds a pipeline key to its own.
    pub(super) fn may_name_input(&self, id: &str, caller: &Caller, own_outputs: bool) -> bool {
        let names = upload_names(caller);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let blobs = &self.state.component.blobs.records;
        parse_hex32(id)
            .and_then(|id| blobs.get(&id))
            .is_some_and(|r| r.file.named_by(&names, own_outputs))
    }

    /// Whether `caller` put the bytes of the sealed file `id` there: a run group declares only those.
    pub(super) fn is_own_upload(&self, id: &str, caller: &Caller) -> bool {
        let names = upload_names(caller);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let blobs = &self.state.component.blobs.records;
        parse_hex32(id)
            .and_then(|id| blobs.get(&id))
            .is_some_and(|r| !r.file.log && r.file.uploaded_by(&names))
    }

    /// Adds `delta` to the final-output count of the file `id`; whether the app holds it.
    pub(super) fn count_final(&mut self, tx: &mut StateTx<'_>, id: &str, delta: i64) -> bool {
        let Some(id) = parse_hex32(id) else {
            return false;
        };
        self.state.component.blobs.count_final(tx, &id, delta)
    }
}

/// The uploader names `caller`'s uploads carry: its account's, and its API key's own.
fn upload_names(caller: &Caller) -> Vec<String> {
    let keyed = match caller {
        Caller::ApiKey { key, account } => Some(crate::node::key_uploader(account, key)),
        _ => None,
    };
    keyed
        .into_iter()
        .chain(caller.account().map(str::to_owned))
        .collect()
}
