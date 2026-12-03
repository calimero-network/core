//! What an app reports it used (`action.usage`): a counter per unit, kept by the node.
//! Spec: [Usage an app reports](https://calimero-network.github.io/core/operate/observability/#usage-an-app-reports).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use calimero_app_wit::{MAX_USAGE_UNITS, MAX_USAGE_UNIT_BYTES};

pub const USAGE_BAD_UNIT: &str = "a unit is a short name of [a-z0-9_:./-]";
pub const USAGE_TOO_MANY_UNITS: &str = "the app already reports as many units as it may";
pub const USAGE_NOT_METERED: &str = "this node does not meter reported usage yet";
/// The unit a meter of [`UnitMeter::also_into`] counts a new unit under past [`MAX_USAGE_UNITS`].
pub const USAGE_OTHER_UNIT: &str = "_other";

/// One app's reported usage, by unit; clones share the counters.
#[derive(Clone, Debug, Default)]
pub struct UnitMeter {
    units: Arc<Mutex<BTreeMap<String, u64>>>,
    also: Arc<[UnitMeter]>,
}

impl UnitMeter {
    /// This meter, also counting every report it accepts into each of `meters`, which never
    /// refuse one: past [`MAX_USAGE_UNITS`] a new unit counts as [`USAGE_OTHER_UNIT`].
    #[must_use]
    pub fn also_into(&self, meters: Vec<Self>) -> Self {
        Self {
            units: Arc::clone(&self.units),
            also: meters.into(),
        }
    }

    /// Adds `amount` to `unit`'s counter, saturating; a malformed unit, or a new one past
    /// [`MAX_USAGE_UNITS`], is refused and counts nothing, here or in the meters it also counts into.
    ///
    /// # Errors
    ///
    /// [`USAGE_BAD_UNIT`] or [`USAGE_TOO_MANY_UNITS`].
    pub fn add(&self, unit: &str, amount: u64) -> Result<(), &'static str> {
        if !is_unit(unit) {
            return Err(USAGE_BAD_UNIT);
        }
        {
            let mut units = self.units.lock().unwrap_or_else(PoisonError::into_inner);
            if !units.contains_key(unit) && units.len() >= MAX_USAGE_UNITS {
                return Err(USAGE_TOO_MANY_UNITS);
            }
            let n = units.entry(unit.to_owned()).or_default();
            *n = n.saturating_add(amount);
        }
        for meter in self.also.iter() {
            meter.count(unit, amount);
        }
        Ok(())
    }

    /// Adds `amount` to `unit`, or to [`USAGE_OTHER_UNIT`] once [`MAX_USAGE_UNITS`] others are known.
    fn count(&self, unit: &str, amount: u64) {
        let mut units = self.units.lock().unwrap_or_else(PoisonError::into_inner);
        let key = if units.contains_key(unit) || units.len() < MAX_USAGE_UNITS {
            unit
        } else {
            USAGE_OTHER_UNIT
        };
        let n = units.entry(key.to_owned()).or_default();
        *n = n.saturating_add(amount);
    }

    /// Every unit reported so far, with its total.
    #[must_use]
    pub fn totals(&self) -> BTreeMap<String, u64> {
        self.units
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Whether `unit` is a unit name: 1 to [`MAX_USAGE_UNIT_BYTES`] of `[a-z0-9_:./-]`.
#[must_use]
pub(crate) fn is_unit(unit: &str) -> bool {
    (1..=MAX_USAGE_UNIT_BYTES).contains(&unit.len())
        && unit
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b':' | b'.' | b'/' | b'-'))
}

#[cfg(test)]
mod tests;
