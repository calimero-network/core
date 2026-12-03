//! Naming shared by the Swift and Kotlin clients: an ABI name made a valid identifier, string
//! literals, the names one scope hands out kept distinct, and the app's events and errors as
//! the cases of one enum.

use std::collections::{BTreeMap, BTreeSet};

use crate::abi::Fields;
use crate::ty::Type;

/// `name` with anything but letters, digits and `_` made `_`, never starting with a digit
/// (`0` → `_0`, `a-b` → `a_b`).
pub(super) fn sanitize(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// `name` [`sanitize`]d, in backticks when it is one of `keywords` (Swift and Kotlin escape a
/// keyword the same way).
pub(super) fn escaped(name: &str, keywords: &[&str]) -> String {
    let name = sanitize(name);
    if keywords.contains(&name.as_str()) {
        return format!("`{name}`");
    }
    name
}

/// `s` as a double-quoted literal: `\`, `"` and newlines escaped, and each of `also` (Kotlin's
/// `$`, which would start a template) behind a backslash.
pub(super) fn quoted(s: &str, also: &[char]) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            c if c == '\\' || c == '"' || also.contains(&c) => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `NotFound` → `notFound`: a Swift enum case.
pub(super) fn lower_first(name: &str) -> String {
    let mut chars = name.chars();
    chars
        .next()
        .map(|c| c.to_lowercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The names declared in one scope, each handed out once: a name already taken gets `_`
/// appended until it is free.
pub(super) struct Scope(BTreeSet<String>);

impl Scope {
    pub(super) fn new(reserved: &[&str]) -> Self {
        Self(reserved.iter().map(|r| (*r).to_owned()).collect())
    }

    pub(super) fn take(&mut self, base: String) -> String {
        let mut name = base;
        while !self.0.insert(name.clone()) {
            name.push('_');
        }
        name
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// One event or error of the app, as a case of the client's `Event` or `Refusal`.
pub(super) struct Payload {
    /// The case's name in the client.
    pub(super) name: String,
    /// Its ABI name: an event's `kind`, an error's code.
    pub(super) wire: String,
    /// `(property, ABI name, type)` of each field.
    pub(super) fields: Vec<(String, String, Type)>,
}

/// `entries` (the app's events or errors) as cases: each named by `case` from its ABI name,
/// distinct in `scope`, its fields by `field`.
pub(super) fn payloads(
    entries: &BTreeMap<String, Fields>,
    scope: &mut Scope,
    case: impl Fn(&mut Scope, &str) -> String,
    field: impl Fn(&str) -> String,
) -> Vec<Payload> {
    entries
        .iter()
        .map(|(wire, fields)| {
            let mut field_scope = Scope::new(&[]);
            Payload {
                name: case(scope, wire),
                wire: wire.clone(),
                fields: fields
                    .iter()
                    .map(|(f, t)| (field_scope.take(field(f)), f.clone(), t.clone()))
                    .collect(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
