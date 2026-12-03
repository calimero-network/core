//! The library's state: a few rows per run and per step, and one bitmap chunk per 4,096 items,
//! so no decision reads a row whose size or count grows with the items. Every row starts with
//! its format version; a reader takes every version up to its own and refuses a newer one.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use calimero_pipeline::Limits;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::host::{Host, Units};
use crate::Pipelines;

pub const FORMAT: u16 = 1; // the state format this library writes
pub const BITMAP_CHUNK_ITEMS: u32 = 4_096; // items one bitmap row covers, 512 bytes
const CHUNK_BYTES: usize = BITMAP_CHUNK_ITEMS as usize / 8;
const VERSION_BYTES: usize = 2;

/// Why a row could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RowError {
    /// Written by a newer library; this one neither reads nor overwrites it.
    Unsupported(u16),
    Corrupt,
    /// The host refused a write past the call's limits.
    RunLimit,
}

impl From<crate::host::Refusal> for RowError {
    /// A store refuses only a write past the call's limits.
    fn from(_: crate::host::Refusal) -> Self {
        Self::RunLimit
    }
}

/// Where a pipeline run is in its life.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RunState {
    #[default]
    Running,
    Succeeded,
    /// Every step succeeded or was skipped and some fan-out tolerated failed items.
    SucceededWithFailures,
    Failed,
    Cancelled,
}

/// Where a step is.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StepStatus {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    UpstreamFailed,
    Cancelled,
}

impl StepStatus {
    #[must_use]
    pub const fn is_settled(self) -> bool {
        !matches!(self, Self::Pending | Self::Running)
    }

    /// Whether the steps that need this one may run.
    #[must_use]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Succeeded | Self::Skipped)
    }
}

/// A started step: `total` runs carrying `items` items `batch` at a time, `allowed` may fail.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct FanOut {
    pub total: u32,
    pub items: u32,
    pub batch: u32,
    pub allowed: u32,
}

impl FanOut {
    pub const SINGLE: Self = Self {
        total: 1,
        items: 1,
        batch: 1,
        allowed: 0,
    };

    /// Items run `index` carries: `batch`, or fewer in the last run.
    #[must_use]
    pub fn items_of(&self, index: u32) -> u32 {
        self.items
            .saturating_sub(index.saturating_mul(self.batch))
            .min(self.batch)
    }
}

/// Positions `from .. from + count` among the group's declared inputs.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Span {
    pub from: u32,
    pub count: u32,
}

/// The library's own bookkeeping, one row.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Meta {
    /// The highest format any library wrote here.
    pub wrote: u16,
    pub active: Vec<String>,
    pub finished: VecDeque<String>,
    /// Runs with a wave held back for room or budget.
    pub waiting: BTreeSet<String>,
}

/// One pipeline run; its id is its group's.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Head {
    pub id: String,
    pub pipeline: String,
    /// Hex SHA-256 of the canonical definition, the `defs` row it runs.
    pub hash: String,
    pub caller: String,
    pub start_ts_ms: u64,
    pub end_ts_ms: Option<u64>,
    pub state: RunState,
    pub cancel_requested: bool,
    pub stopping: bool,
    pub fail_fast: bool,
    /// Step names in the definition's order, the order every decision visits them in.
    pub steps: Vec<String>,
    pub final_steps: BTreeSet<String>,
    pub inputs: BTreeMap<String, Span>,
    pub limits: BTreeMap<String, Limits>,
    pub retry_of: Option<String>,
    pub key: Option<String>,
    pub secret_params: BTreeSet<String>,
    pub max_usage: Option<Units>,
    pub usage: Units,
    /// Every final with `seq <= lw` is recorded.
    pub lw: u64,
}

/// One step of a run.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct StepRow {
    pub status: StepStatus,
    pub reason: Option<String>,
    pub fan: FanOut,
    pub started: u32,
    pub finished: u32,
    pub failed_items: u32,
    pub cached_count: u32,
    pub cached_items: u32,
    /// Runs that ended done or cached: the positions a results reference counts over.
    pub done: u32,
    /// Outputs of those runs: the positions an outputs reference counts over.
    pub outputs: u32,
    pub capped: bool,
    /// One run's caps, what each active run holds of the budget.
    pub unit: Units,
    pub usage: Units,
}

/// A checked definition by its hash, kept while a run names it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Def {
    /// The canonical JSON.
    pub json: String,
    pub refs: u32,
}

/// A versioned row: the version, big-endian, then the CBOR body.
pub(crate) fn encode<T: Serialize>(version: u16, row: &T) -> Vec<u8> {
    let mut bytes = version.to_be_bytes().to_vec();
    // SAFETY: rows hold strings, integers, maps and lists, which always encode.
    let body = calimero_cbor::to_vec(row).expect("a row always encodes");
    bytes.extend(body);
    bytes
}

/// The version and body of a row, the version checked against `format`.
fn split(format: u16, bytes: &[u8]) -> Result<&[u8], RowError> {
    let (version, body) = bytes
        .split_at_checked(VERSION_BYTES)
        .ok_or(RowError::Corrupt)?;
    match u16::from_be_bytes([version[0], version[1]]) {
        0 => Err(RowError::Corrupt),
        v if v > format => Err(RowError::Unsupported(v)),
        _ => Ok(body),
    }
}

/// Reads a row of any version up to `format`.
pub(crate) fn decode<T: DeserializeOwned>(format: u16, bytes: &[u8]) -> Result<T, RowError> {
    calimero_cbor::from_slice(split(format, bytes)?).map_err(|_| RowError::Corrupt)
}

impl Pipelines {
    /// Names never hold a `/`: run ids and step names are refused with one.
    fn key(&self, parts: &[&str]) -> Vec<u8> {
        let mut key = self.prefix.clone();
        for part in parts {
            key.push('/');
            key.push_str(part);
        }
        key.into_bytes()
    }

    fn get<T: DeserializeOwned>(
        &self,
        host: &impl Host,
        key: &[u8],
    ) -> Result<Option<T>, RowError> {
        host.read(key).map(|b| decode(self.format, &b)).transpose()
    }

    fn put<T: Serialize>(&self, host: &mut impl Host, key: &[u8], row: &T) -> Result<(), RowError> {
        host.write(key, &encode(self.format, row))
            .map_err(RowError::from)
    }

    pub(crate) fn meta(&self, host: &impl Host) -> Result<Meta, RowError> {
        Ok(self.get(host, &self.key(&["meta"]))?.unwrap_or_default())
    }

    /// Fails when a newer library wrote here: this one must not overwrite what it cannot read.
    pub(crate) fn writable(&self, meta: &Meta) -> Result<(), RowError> {
        if meta.wrote > self.format {
            return Err(RowError::Unsupported(meta.wrote));
        }
        Ok(())
    }

    pub(crate) fn put_meta(&self, host: &mut impl Host, meta: &mut Meta) -> Result<(), RowError> {
        meta.wrote = meta.wrote.max(self.format);
        self.put(host, &self.key(&["meta"]), meta)
    }

    pub(crate) fn head(&self, host: &impl Host, run: &str) -> Result<Option<Head>, RowError> {
        self.get(host, &self.key(&["head", run]))
    }

    pub(crate) fn put_head(&self, host: &mut impl Host, head: &Head) -> Result<(), RowError> {
        self.put(host, &self.key(&["head", &head.id]), head)
    }

    pub(crate) fn step(
        &self,
        host: &impl Host,
        run: &str,
        step: &str,
    ) -> Result<Option<StepRow>, RowError> {
        self.get(host, &self.key(&["step", run, step]))
    }

    pub(crate) fn put_step(
        &self,
        host: &mut impl Host,
        run: &str,
        step: &str,
        row: &StepRow,
    ) -> Result<(), RowError> {
        self.put(host, &self.key(&["step", run, step]), row)
    }

    pub(crate) fn def(&self, host: &impl Host, hash: &str) -> Result<Option<Def>, RowError> {
        self.get(host, &self.key(&["def", hash]))
    }

    pub(crate) fn put_def(
        &self,
        host: &mut impl Host,
        hash: &str,
        def: &Def,
    ) -> Result<(), RowError> {
        self.put(host, &self.key(&["def", hash]), def)
    }

    pub(crate) fn remove_def(&self, host: &mut impl Host, hash: &str) -> Result<(), RowError> {
        Ok(host.remove(&self.key(&["def", hash]))?)
    }

    pub(crate) fn key_row(
        &self,
        host: &impl Host,
        key: &str,
    ) -> Result<Option<crate::start::KeyRow>, RowError> {
        self.get(host, &self.key(&["key", key]))
    }

    pub(crate) fn put_key_row(
        &self,
        host: &mut impl Host,
        key: &str,
        row: &crate::start::KeyRow,
    ) -> Result<(), RowError> {
        self.put(host, &self.key(&["key", key]), row)
    }

    /// The refs each input of a run was bound to, as the caller gave them; a retry declares them
    /// again.
    pub(crate) fn inputs(
        &self,
        host: &impl Host,
        run: &str,
    ) -> Result<BTreeMap<String, Vec<String>>, RowError> {
        Ok(self
            .get(host, &self.key(&["inputs", run]))?
            .unwrap_or_default())
    }

    pub(crate) fn put_inputs(
        &self,
        host: &mut impl Host,
        run: &str,
        inputs: &BTreeMap<String, Vec<String>>,
    ) -> Result<(), RowError> {
        self.put(host, &self.key(&["inputs", run]), inputs)
    }

    /// A run's bound params, each as its JSON.
    pub(crate) fn params(
        &self,
        host: &impl Host,
        run: &str,
    ) -> Result<BTreeMap<String, String>, RowError> {
        Ok(self
            .get(host, &self.key(&["params", run]))?
            .unwrap_or_default())
    }

    pub(crate) fn put_params(
        &self,
        host: &mut impl Host,
        run: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<(), RowError> {
        self.put(host, &self.key(&["params", run]), params)
    }

    fn chunk_key(&self, run: &str, step: &str, index: u32) -> Vec<u8> {
        let chunk = (index / BITMAP_CHUNK_ITEMS).to_string();
        self.key(&["bits", run, step, &chunk])
    }

    /// Sets the settled bit of run `index` of a step; false when it was set already.
    pub(crate) fn settle_bit(
        &self,
        host: &mut impl Host,
        run: &str,
        step: &str,
        index: u32,
    ) -> Result<bool, RowError> {
        let key = self.chunk_key(run, step, index);
        let mut chunk = match host.read(&key) {
            None => vec![0; CHUNK_BYTES],
            Some(bytes) => split(self.format, &bytes)?.to_vec(),
        };
        if chunk.len() != CHUNK_BYTES {
            return Err(RowError::Corrupt);
        }
        let bit = (index % BITMAP_CHUNK_ITEMS) as usize;
        let mask = 1u8 << (bit % 8);
        if chunk[bit / 8] & mask != 0 {
            return Ok(false);
        }
        chunk[bit / 8] |= mask;
        let mut row = self.format.to_be_bytes().to_vec();
        row.extend(chunk);
        host.write(&key, &row)?;
        Ok(true)
    }

    /// Deletes every row of a run: its head, steps and bitmap chunks.
    pub(crate) fn drop_rows(
        &self,
        host: &mut impl Host,
        head: &Head,
        steps: &[(String, StepRow)],
    ) -> Result<(), RowError> {
        for (name, row) in steps {
            for chunk in 0..row.started.div_ceil(BITMAP_CHUNK_ITEMS) {
                host.remove(&self.chunk_key(&head.id, name, chunk * BITMAP_CHUNK_ITEMS))?;
            }
            host.remove(&self.key(&["step", &head.id, name]))?;
        }
        host.remove(&self.key(&["params", &head.id]))?;
        host.remove(&self.key(&["inputs", &head.id]))?;
        if let Some(key) = &head.key {
            host.remove(&self.key(&["key", key]))?;
        }
        Ok(host.remove(&self.key(&["head", &head.id]))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockHost;

    fn lib() -> Pipelines {
        Pipelines::new("p")
    }

    fn head(id: &str) -> Head {
        Head {
            id: id.into(),
            pipeline: "docs".into(),
            steps: vec!["a".into(), "b".into()],
            lw: 7,
            ..Head::default()
        }
    }

    #[test]
    fn rows_read_back_as_written() {
        let (p, mut h) = (lib(), MockHost::default());
        p.put_head(&mut h, &head("g1")).unwrap();
        let row = StepRow {
            status: StepStatus::Running,
            fan: FanOut::SINGLE,
            started: 1,
            ..StepRow::default()
        };
        p.put_step(&mut h, "g1", "a", &row).unwrap();
        assert_eq!(p.head(&h, "g1"), Ok(Some(head("g1"))));
        assert_eq!(p.step(&h, "g1", "a"), Ok(Some(row)));
        assert_eq!(p.step(&h, "g1", "b"), Ok(None));
        assert_eq!(p.head(&h, "g2"), Ok(None));
    }

    #[test]
    fn a_row_starts_with_its_version() {
        let bytes = encode(FORMAT, &head("g1"));
        assert_eq!(bytes[..2], FORMAT.to_be_bytes());
        assert_eq!(decode::<Head>(FORMAT, &bytes), Ok(head("g1")));
    }

    #[test]
    fn a_row_of_a_newer_format_is_refused_not_guessed() {
        let bytes = encode(FORMAT + 1, &head("g1"));
        assert_eq!(
            decode::<Head>(FORMAT, &bytes),
            Err(RowError::Unsupported(FORMAT + 1))
        );
        assert_eq!(decode::<Head>(FORMAT + 1, &bytes), Ok(head("g1")));
    }

    #[test]
    fn a_corrupt_row_is_refused() {
        assert_eq!(decode::<Head>(FORMAT, &[]), Err(RowError::Corrupt));
        assert_eq!(decode::<Head>(FORMAT, &[0, 0, 1]), Err(RowError::Corrupt));
        let mut bytes = encode(FORMAT, &head("g1"));
        bytes.truncate(10);
        assert_eq!(decode::<Head>(FORMAT, &bytes), Err(RowError::Corrupt));
    }

    #[test]
    fn meta_records_the_newest_format_written_and_an_older_library_stops() {
        let (newer, mut h) = (Pipelines::with_format("p", FORMAT + 1), MockHost::default());
        let mut meta = newer.meta(&h).unwrap();
        assert_eq!(meta, Meta::default());
        newer.put_meta(&mut h, &mut meta).unwrap();
        assert_eq!(meta.wrote, FORMAT + 1);
        let older = lib();
        assert_eq!(older.meta(&h), Err(RowError::Unsupported(FORMAT + 1)));
        let written_by_newer = Meta {
            wrote: FORMAT + 1,
            ..Meta::default()
        };
        assert_eq!(
            older.writable(&written_by_newer),
            Err(RowError::Unsupported(FORMAT + 1))
        );
        assert_eq!(newer.writable(&written_by_newer), Ok(()));
    }

    #[test]
    fn a_settled_bit_is_set_once() {
        let (p, mut h) = (lib(), MockHost::default());
        assert_eq!(p.settle_bit(&mut h, "g1", "a", 5), Ok(true));
        assert_eq!(p.settle_bit(&mut h, "g1", "a", 5), Ok(false));
        assert_eq!(p.settle_bit(&mut h, "g1", "a", 4), Ok(true));
        assert_eq!(p.settle_bit(&mut h, "g1", "b", 5), Ok(true));
        assert_eq!(p.settle_bit(&mut h, "g2", "a", 5), Ok(true));
    }

    #[test]
    fn ten_thousand_items_take_three_chunks_and_one_read_each() {
        let (p, mut h) = (lib(), MockHost::default());
        for i in 0..10_000 {
            let reads = h.counts.reads.get();
            assert_eq!(p.settle_bit(&mut h, "g1", "a", i), Ok(true));
            assert_eq!(h.counts.reads.get() - reads, 1);
        }
        assert_eq!(h.rows.len(), 3);
        assert!(h
            .rows
            .values()
            .all(|r| r.len() == VERSION_BYTES + CHUNK_BYTES));
    }

    #[test]
    fn two_fields_never_share_a_row() {
        let (a, b, mut h) = (lib(), Pipelines::new("q"), MockHost::default());
        a.put_head(&mut h, &head("g1")).unwrap();
        assert_eq!(b.head(&h, "g1"), Ok(None));
        assert_eq!(b.settle_bit(&mut h, "g1", "a", 0), Ok(true));
        assert_eq!(a.settle_bit(&mut h, "g1", "a", 0), Ok(true));
    }

    #[test]
    fn dropping_a_run_deletes_its_rows_only() {
        let (p, mut h) = (lib(), MockHost::default());
        let row = StepRow {
            started: 9_000,
            ..StepRow::default()
        };
        for run in ["g1", "g2"] {
            p.put_head(&mut h, &head(run)).unwrap();
            p.put_step(&mut h, run, "a", &row).unwrap();
            let _set = p.settle_bit(&mut h, run, "a", 8_999).unwrap();
            let _set = p.settle_bit(&mut h, run, "a", 0).unwrap();
        }
        p.drop_rows(&mut h, &head("g1"), &[("a".into(), row)])
            .unwrap();
        assert_eq!(p.head(&h, "g1"), Ok(None));
        assert_eq!(p.step(&h, "g1", "a"), Ok(None));
        assert_eq!(p.settle_bit(&mut h, "g1", "a", 0), Ok(true));
        assert!(p.head(&h, "g2").unwrap().is_some());
        assert_eq!(p.settle_bit(&mut h, "g2", "a", 8_999), Ok(false));
    }

    #[test]
    fn items_of_a_run_are_its_batch_or_the_rest() {
        let fan = FanOut {
            total: 3,
            items: 7,
            batch: 3,
            allowed: 0,
        };
        assert_eq!(
            (0..4).map(|i| fan.items_of(i)).collect::<Vec<_>>(),
            [3, 3, 1, 0]
        );
    }
}
