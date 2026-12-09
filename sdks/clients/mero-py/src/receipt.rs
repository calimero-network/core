//! `verify_job_receipt`: the offline checks of a job receipt, over core's
//! `calimero_client::receipt`.

use std::collections::BTreeMap;

use calimero_client::receipt::{
    verify_job_runs, verify_signed_job_receipt, JobExpect, ReceiptAnswer,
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
) -> Result<(Value, BTreeMap<String, u64>), Refusal> {
    let answer: ReceiptAnswer = serde_json::from_str(answer)
        .map_err(|e| Refusal::Malformed(format!("not a receipt answer: {e}")))?;
    let key = hex::decode(key)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| Refusal::Malformed("a receipt key is 32 bytes of hex".to_owned()))?;
    let receipt = verify_signed_job_receipt(&answer, &key, expect)
        .map_err(|e| Refusal::Signature(format!("{e:#}")))?;
    let keys = verify_job_runs(&receipt).map_err(|e| Refusal::Runs(format!("{e:#}")))?;
    Ok((answer.receipt, keys))
}

/// Checks a job receipt answer offline: `ValueError` unless the receipt key signed it, it is
/// of job `expected_job` of app `expected_app` at `min_version` or later, and every run's proof
/// holds. Answers `{"receipt": ..., "keys": {job key: node}}`.
#[pyfunction]
#[pyo3(signature = (answer, key, expected_app, expected_job, min_version))]
pub(crate) fn verify_job_receipt(
    py: Python<'_>,
    answer: &str,
    key: &str,
    expected_app: &str,
    expected_job: &str,
    min_version: u32,
) -> PyResult<Py<PyAny>> {
    let expect = JobExpect {
        app: expected_app,
        job: expected_job,
        min_version,
    };
    let (receipt, keys) = check_job_receipt(answer, key, &expect)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    to_py(py, &json!({ "receipt": receipt, "keys": keys }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("../tests/fixtures/receipt-vectors.json");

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
        let (receipt, keys) = check_job_receipt(&answer, &key(&v), &held(expect)).unwrap();
        assert_eq!(receipt["version"], 2);
        assert!(!keys.is_empty());
    }

    #[test]
    fn each_refused_vector_is_refused_at_its_stage() {
        let v = vectors();
        for r in v["jobRunReceipt"]["refused"].as_array().unwrap() {
            let err = check_job_receipt(&r["answer"].to_string(), &key(&v), &held(&r["expect"]))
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
            check_job_receipt(&answer, other, &e),
            Err(Refusal::Signature(_))
        ));
        assert!(matches!(
            check_job_receipt(&answer, "00", &e),
            Err(Refusal::Malformed(_))
        ));
        assert!(matches!(
            check_job_receipt("{}", &key(&v), &e),
            Err(Refusal::Malformed(_))
        ));
    }
}
