//! The names generated code gives what the ABI declares: PascalCase type names, the
//! component name of an app type, and [`Names`], which keeps an app type from taking a name
//! the generated code already uses. The OpenAPI document and every client share them, so a
//! type is called the same everywhere.

use std::collections::{BTreeMap, BTreeSet};

use crate::abi::AppAbi;

/// `getOrInsert` → `GetOrInsert`; `not_found` → `NotFound`.
#[must_use]
pub(crate) fn pascal(name: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            upper = true;
            continue;
        }
        if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// The component name of an app type: its last path segments, anything else an underscore
/// (`Page<Booking>` → `Page_Booking`).
#[must_use]
pub(crate) fn type_name(abi_text: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            let last = word.rsplit("::").next().unwrap_or(word);
            if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            out.push_str(last);
            word.clear();
        }
    };
    for c in abi_text.chars() {
        if c.is_alphanumeric() || c == '_' || c == ':' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
        }
    }
    flush(&mut word, &mut out);
    if out.is_empty() {
        out.push_str("AppType");
    }
    out
}

pub(crate) fn args_name(method: &str) -> String {
    format!("{}Args", pascal(method))
}

pub(crate) fn error_name(code: &str) -> String {
    format!("{}Error", pascal(code))
}

pub(crate) fn event_name(event: &str) -> String {
    format!("{}Event", pascal(event))
}

/// Component names: the generated ones are reserved first, so an app type that happens to
/// share one is renamed rather than replacing it.
pub(crate) struct Names {
    taken: BTreeSet<String>,
    named: BTreeMap<String, String>,
}

impl Names {
    pub(crate) fn new(abi: &AppAbi) -> Self {
        let mut taken: BTreeSet<String> = [
            "ApiError",
            "AppError",
            "Trap",
            "Confirm",
            "ConfirmRequired",
            "Receipt",
            "CallEvent",
            "EventFrame",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        for (name, _) in abi.client_methods() {
            for suffix in ["Args", "Request", "Response"] {
                let _ = taken.insert(format!("{}{suffix}", pascal(name)));
            }
        }
        taken.extend(abi.errors.keys().map(|c| error_name(c)));
        taken.extend(abi.all_events().keys().map(|e| event_name(e)));
        Self {
            taken,
            named: BTreeMap::new(),
        }
    }

    /// Keeps `names` from app types too: the names a generated client declares or imports.
    pub(crate) fn reserve<'a>(&mut self, names: impl IntoIterator<Item = &'a str>) {
        self.taken.extend(names.into_iter().map(str::to_owned));
    }

    /// The component name of app type `abi_text`, the same on every call.
    pub(crate) fn named(&mut self, abi_text: &str) -> (String, bool) {
        if let Some(name) = self.named.get(abi_text) {
            return (name.clone(), false);
        }
        let base = type_name(abi_text);
        let mut name = base.clone();
        let mut n = 1;
        while self.taken.contains(&name) {
            name = if n == 1 {
                format!("{base}Type")
            } else {
                format!("{base}Type{n}")
            };
            n += 1;
        }
        let _ = self.taken.insert(name.clone());
        let _ = self.named.insert(abi_text.to_owned(), name.clone());
        (name, true)
    }
}

#[cfg(test)]
mod tests;
