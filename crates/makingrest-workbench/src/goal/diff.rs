//! Helpers for interpreting snapshot diffs during goal-to-field work.

use makingrest_wbcore::address::AddressRef;

/// A snapshot change reduced for goal planning: the stable module+RVA key when available.
pub fn change_reference(change: &makingrest_access::Change) -> Option<AddressRef> {
    change
        .module
        .as_ref()
        .zip(change.rva)
        .map(|(m, r)| AddressRef::module_rva(m.clone(), r))
}

/// Filters changes to a module and minimum absolute delta (used by the model's own
/// follow-up ranking; `mem diff` already supports the same filter).
pub fn significant(
    changes: &[makingrest_access::Change],
    min_delta: i64,
) -> Vec<&makingrest_access::Change> {
    changes
        .iter()
        .filter(|c| c.delta.abs() >= min_delta)
        .collect()
}
