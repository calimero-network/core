//! What a start binds: input refs within each input's declaration, and params within theirs.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::compile::MAX_RUN_FILES;
use crate::model::{InputKind, Param, ParamType, Pipeline, SpecError};

pub const MAX_PARAM_STRING_BYTES: usize = 4096; // a string param's value
const BAD_INPUTS: &str = "BAD_INPUTS";
const BAD_PARAMS: &str = "BAD_PARAMS";

fn bad(path: &str, code: &'static str, message: String) -> SpecError {
    SpecError {
        path: path.to_owned(),
        code,
        message,
    }
}

/// The bound inputs of a start, each within its declaration; an input left unbound must have a
/// default.
pub fn check_inputs(
    pipeline: &Pipeline,
    given: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, Vec<String>>, SpecError> {
    if let Some(name) = given.keys().find(|n| !pipeline.inputs.contains_key(*n)) {
        let message = format!("`{name}` is not an input of the pipeline");
        return Err(bad(&format!("inputs.{name}"), BAD_INPUTS, message));
    }
    let mut bound = BTreeMap::new();
    for (name, input) in &pipeline.inputs {
        let at = format!("inputs.{name}");
        let files = given.get(name).cloned().unwrap_or_default();
        if files.is_empty() && input.default.is_none() {
            let message = format!("input `{name}` needs at least one file");
            return Err(bad(&at, BAD_INPUTS, message));
        }
        let most = match input.kind {
            InputKind::Files => input.max_items.map(|n| n as usize),
            InputKind::Artifact | InputKind::Table => Some(1),
        };
        if let Some(m) = most.filter(|m| files.len() > *m) {
            let message = format!("input `{name}` takes at most {m} file(s)");
            return Err(bad(&at, BAD_INPUTS, message));
        }
        let _prev = bound.insert(name.clone(), files);
    }
    if bound.values().map(Vec::len).sum::<usize>() > MAX_RUN_FILES {
        let message = format!("a run takes at most {MAX_RUN_FILES} files");
        return Err(bad("inputs", BAD_INPUTS, message));
    }
    Ok(bound)
}

fn param_fits(name: &str, param: &Param, value: &Value) -> Result<(), String> {
    let wrong = || format!("param `{name}` is not within its declaration");
    match (param.ty, value) {
        (ParamType::Number, Value::Number(n)) => {
            let x = n.as_f64().ok_or_else(wrong)?;
            if param.min.is_some_and(|m| x < m) || param.max.is_some_and(|m| x > m) {
                return Err(wrong());
            }
        }
        (ParamType::String, Value::String(s)) if s.len() <= MAX_PARAM_STRING_BYTES => {}
        (ParamType::Boolean, Value::Bool(_)) => {}
        _ => return Err(format!("param `{name}` has the wrong type")),
    }
    let same = |a: &Value, b: &Value| match (a.as_f64(), b.as_f64()) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    };
    match &param.values {
        Some(allowed) if !allowed.iter().any(|a| same(a, value)) => Err(wrong()),
        _ => Ok(()),
    }
}

/// The params of a start: each declared one given and within its declaration, or its default.
pub fn check_params(
    pipeline: &Pipeline,
    given: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, SpecError> {
    if let Some(name) = given.keys().find(|n| !pipeline.params.contains_key(*n)) {
        let message = format!("`{name}` is not a param of the pipeline");
        return Err(bad(&format!("params.{name}"), BAD_PARAMS, message));
    }
    let mut out = BTreeMap::new();
    for (name, param) in &pipeline.params {
        let at = format!("params.{name}");
        let Some(value) = given.get(name).or(param.default.as_ref()) else {
            return Err(bad(
                &at,
                BAD_PARAMS,
                format!("param `{name}` needs a value"),
            ));
        };
        param_fits(name, param, value).map_err(|m| bad(&at, BAD_PARAMS, m))?;
        let _prev = out.insert(name.clone(), value.clone());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::compile;

    fn pipeline() -> Pipeline {
        compile(
            "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: p\n\
             inputs:\n  docs: { kind: files, maxItems: 2 }\n  table: { kind: table, default: t }\n\
             params:\n  n: { type: number, min: 1, max: 3 }\n  lang: { type: string, default: en, enum: [en, fr] }\n  dry: { type: boolean, default: false }\n\
             steps:\n  a: { method: m }\n",
        )
        .unwrap()
    }

    fn files(pairs: &[(&str, usize)]) -> BTreeMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(k, n)| ((*k).to_owned(), (0..*n).map(|i| format!("f{i}")).collect()))
            .collect()
    }

    #[test]
    fn inputs_bind_within_their_declarations() {
        let p = pipeline();
        let bound = check_inputs(&p, &files(&[("docs", 2)])).unwrap();
        assert_eq!(bound["docs"].len(), 2);
        assert!(bound["table"].is_empty());
        for given in [
            files(&[("docs", 3)]),
            files(&[]),
            files(&[("docs", 1), ("nope", 1)]),
            files(&[("docs", 1), ("table", 2)]),
        ] {
            assert_eq!(check_inputs(&p, &given).unwrap_err().code, "BAD_INPUTS");
        }
    }

    #[test]
    fn a_run_takes_at_most_its_file_bound() {
        let src = "apiVersion: compute.calimero.network/v1\nkind: Pipeline\nname: p\ninputs:\n  a: { kind: files }\n  b: { kind: files, default: x }\nsteps:\n  s: { method: m }\n";
        let p = compile(src).unwrap();
        assert!(check_inputs(&p, &files(&[("a", MAX_RUN_FILES)])).is_ok());
        let over = files(&[("a", MAX_RUN_FILES), ("b", 1)]);
        assert_eq!(check_inputs(&p, &over).unwrap_err().path, "inputs");
    }

    #[test]
    fn params_bind_with_defaults_and_within_their_declarations() {
        let p = pipeline();
        let given = BTreeMap::from([("n".to_owned(), json!(2))]);
        let bound = check_params(&p, &given).unwrap();
        assert_eq!(
            (bound["lang"].clone(), bound["dry"].clone()),
            (json!("en"), json!(false))
        );
        for (name, value) in [
            ("n", json!(4)),
            ("n", json!("2")),
            ("lang", json!("de")),
            ("lang", json!("x".repeat(MAX_PARAM_STRING_BYTES + 1))),
            ("dry", json!(1)),
            ("nope", json!(1)),
        ] {
            let mut given = BTreeMap::from([("n".to_owned(), json!(2))]);
            let _prev = given.insert(name.to_owned(), value);
            assert_eq!(
                check_params(&p, &given).unwrap_err().code,
                "BAD_PARAMS",
                "{name}"
            );
        }
        let missing = check_params(&p, &BTreeMap::new()).unwrap_err();
        assert_eq!(missing.path, "params.n");
    }
}
