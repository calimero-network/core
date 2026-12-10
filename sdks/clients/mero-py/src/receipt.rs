//! `verify_job_receipt`: the offline checks of a job receipt, over core's
//! `calimero_client::receipt`.

use std::collections::BTreeMap;

use calimero_client::receipt::{
    verify_job_runs, verify_signed_job_receipt, JobExpect, ReceiptAnswer, RECEIPT_VERSION_JOBS,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use serde_json::{json, Value};

use crate::convert::to_py;

/// Why a job receipt answer is refused, by the check that failed.
#[derive(Debug)]
pub(crate) enum Refusal {
    Malformed(String),
    Signature(String),
    Runs(String),
}

impl Refusal {
    /// The check that failed, as the `ValueError` names it before the reason.
    fn stage(&self) -> &'static str {
        match self {
            Self::Malformed(_) => "malformed",
            Self::Signature(_) => "signature",
            Self::Runs(_) => "runs",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Malformed(e) | Self::Signature(e) | Self::Runs(e)) = self;
        f.write_str(e)
    }
}

/// The receipt `answer` (the receipt route's JSON text) when `key` (the answering node's
/// attested receipt key, hex) signed it, it is of `expect`'s app and job at its version or
/// later, and its runs are well formed, and the job key each run's report names, by the node
/// it ran on.
pub(crate) fn check_job_receipt(
    answer: &str,
    key: &str,
    expect: &JobExpect<'_>,
    skip_runs: bool,
) -> Result<(Value, BTreeMap<String, u64>), Refusal> {
    let answer: ReceiptAnswer = serde_json::from_str(answer)
        .map_err(|e| Refusal::Malformed(format!("not a receipt answer: {e}")))?;
    let key = hex::decode(key)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| Refusal::Malformed("a receipt key is 32 bytes of hex".to_owned()))?;
    let receipt = verify_signed_job_receipt(&answer, &key, expect)
        .map_err(|e| Refusal::Signature(format!("{e:#}")))?;
    let keys = if skip_runs {
        BTreeMap::new()
    } else {
        verify_job_runs(&receipt).map_err(|e| Refusal::Runs(format!("{e:#}")))?
    };
    Ok((answer.receipt, keys))
}

/// Checks a job receipt answer offline: `ValueError` unless the receipt key signed it, it is
/// of job `expected_job` of app `expected_app` at `min_version` (2 unless given) or later, and
/// every run's proof holds unless `skip_runs`; the message starts with the failed check,
/// `malformed`, `signature` or `runs`. Answers `{"receipt": ..., "keys": {job key: node}}`.
#[pyfunction]
#[pyo3(signature = (answer, key, expected_app, expected_job, min_version=RECEIPT_VERSION_JOBS, skip_runs=false))]
pub(crate) fn verify_job_receipt(
    py: Python<'_>,
    answer: &str,
    key: &str,
    expected_app: &str,
    expected_job: &str,
    min_version: u32,
    skip_runs: bool,
) -> PyResult<Py<PyAny>> {
    let expect = JobExpect {
        app: expected_app,
        job: expected_job,
        min_version,
    };
    let (receipt, keys) = check_job_receipt(answer, key, &expect, skip_runs)
        .map_err(|e| PyValueError::new_err(format!("{}: {e}", e.stage())))?;
    to_py(py, &json!({ "receipt": receipt, "keys": keys }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str =
        include_str!("../../../../crates/client/tests/fixtures/receipt-vectors.json");

    fn vectors() -> Value {
        serde_json::from_str(VECTORS).unwrap()
    }

    fn key(v: &Value) -> String {
        v["nodes"]["1"].as_str().unwrap().to_owned()
    }

    fn held(e: &Value) -> JobExpect<'_> {
        JobExpect {
            app: e["app"].as_str().unwrap(),
            job: e["job"].as_str().unwrap(),
            min_version: e["minVersion"].as_u64().unwrap() as u32,
        }
    }

    #[test]
    fn a_signed_job_receipt_verifies_and_names_its_job_keys() {
        let v = vectors();
        let answer = v["jobRunReceipt"]["answer"].to_string();
        let expect = &v["jobRunReceipt"]["expect"];
        let (receipt, keys) = check_job_receipt(&answer, &key(&v), &held(expect), false).unwrap();
        assert_eq!(receipt["version"], 2);
        assert!(!keys.is_empty());
    }

    /// `base` with the `[pointer, value]` sets and `[pointer]` removals of `ops` applied.
    fn patched(base: &Value, ops: &[Value]) -> Value {
        let mut out = base.clone();
        for op in ops {
            let (parent, last) = op[0].as_str().unwrap().rsplit_once('/').unwrap();
            let holder = if parent.is_empty() {
                &mut out
            } else {
                out.pointer_mut(parent).unwrap()
            };
            match (holder, op.get(1)) {
                (Value::Object(m), Some(v)) => {
                    let _old = m.insert(last.to_owned(), v.clone());
                }
                (Value::Object(m), None) => {
                    let _old = m.remove(last);
                }
                (Value::Array(a), Some(v)) => a[last.parse::<usize>().unwrap()] = v.clone(),
                _ => panic!("cannot apply {op}"),
            }
        }
        out
    }

    #[test]
    fn each_refused_vector_is_refused_at_its_stage() {
        let v = vectors();
        let run = &v["jobRunReceipt"];
        for r in run["refused"].as_array().unwrap() {
            let answer = patched(&run["answer"], r["ops"].as_array().unwrap());
            let err = check_job_receipt(
                &answer.to_string(),
                &key(&v),
                &held(r.get("expect").unwrap_or(&run["expect"])),
                false,
            )
            .unwrap_err();
            let what = r["what"].as_str().unwrap();
            let stage = match err {
                Refusal::Signature(_) => "signature",
                Refusal::Runs(_) => "runs",
                Refusal::Malformed(e) => panic!("{what}: {e}"),
            };
            assert_eq!(stage, r["stage"], "{what}");
        }
    }

    #[test]
    fn a_wrong_key_or_malformed_input_is_refused() {
        let v = vectors();
        let answer = v["jobRunReceipt"]["answer"].to_string();
        let other = v["nodes"]["2"].as_str().unwrap();
        let e = held(&v["jobRunReceipt"]["expect"]);
        assert!(matches!(
            check_job_receipt(&answer, other, &e, false),
            Err(Refusal::Signature(_))
        ));
        assert!(matches!(
            check_job_receipt(&answer, "00", &e, false),
            Err(Refusal::Malformed(_))
        ));
        assert!(matches!(
            check_job_receipt("{}", &key(&v), &e, false),
            Err(Refusal::Malformed(_))
        ));
    }
}
