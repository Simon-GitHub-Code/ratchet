use std::collections::BTreeMap;

use ratchet_core::gates::check_thresholds_monotonic_tightening;
use ratchet_core::toml::{TomlValue, parse_toml};

use crate::glob::normalize_posix;

const SURVIVOR_KEYS: [&str; 3] = ["survivor", "entry", "entries"];
const BITE_KEYS: [&str; 2] = ["bite", "bites"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonotonicKind {
    Thresholds,
    MutationRegister,
    Bites,
}

#[must_use]
pub fn classify_monotonic_path(rel: &str) -> Option<MonotonicKind> {
    let norm = normalize_posix(&rel.replace('\\', "/"));
    if norm == "quality/thresholds.toml" || norm.ends_with("/thresholds.toml") {
        Some(MonotonicKind::Thresholds)
    } else if norm == "quality/mutation-register.toml" || norm.ends_with("/mutation-register.toml")
    {
        Some(MonotonicKind::MutationRegister)
    } else if norm == "quality/bites.toml"
        || norm.ends_with("/bites.toml")
        || norm == "formal/model-bites.toml"
    {
        Some(MonotonicKind::Bites)
    } else {
        None
    }
}

#[must_use]
pub fn is_monotonic_path(rel: &str) -> bool {
    classify_monotonic_path(rel).is_some()
}

fn is_multiset_subset(needle: &[TomlValue], haystack: &[TomlValue]) -> bool {
    let mut used = vec![false; haystack.len()];
    for item in needle {
        let found = haystack
            .iter()
            .enumerate()
            .find(|(idx, cand)| !used[*idx] && *cand == item);
        let Some((idx, _)) = found else {
            return false;
        };
        used[idx] = true;
    }
    true
}

fn check_non_array_keys_equal(
    before: &BTreeMap<String, TomlValue>,
    after: &BTreeMap<String, TomlValue>,
    array_keys: &[&str],
    label: &str,
) -> Result<(), String> {
    for (key, val) in before {
        if !array_keys.contains(&key.as_str()) && after.get(key) != Some(val) {
            return Err(format!(
                "{label} top-level key '{key}' was modified or removed"
            ));
        }
    }
    for key in after.keys() {
        if !array_keys.contains(&key.as_str()) && !before.contains_key(key) {
            return Err(format!("{label} added unexpected top-level key '{key}'"));
        }
    }
    Ok(())
}

fn check_mutation_register_tightening(before: &str, after: &str) -> Result<String, String> {
    let before_tbl =
        parse_toml(before).map_err(|err| format!("base mutation register parse error: {err}"))?;
    let after_tbl = parse_toml(after)
        .map_err(|err| format!("proposed mutation register parse error: {err}"))?;
    check_non_array_keys_equal(&before_tbl, &after_tbl, &SURVIVOR_KEYS, "mutation-register")?;
    let mut removed = 0usize;
    for &key in &SURVIVOR_KEYS {
        let b_arr = match before_tbl.get(key) {
            Some(TomlValue::Array(items)) => items.as_slice(),
            Some(_) => return Err(format!("base mutation register '{key}' is not an array")),
            None => &[],
        };
        let a_arr = match after_tbl.get(key) {
            Some(TomlValue::Array(items)) => items.as_slice(),
            Some(_) => {
                return Err(format!(
                    "proposed mutation register '{key}' is not an array"
                ));
            }
            None => &[],
        };
        if !is_multiset_subset(a_arr, b_arr) {
            return Err(format!(
                "mutation-register '{key}' added or modified a survivor entry"
            ));
        }
        removed += b_arr.len() - a_arr.len();
    }
    Ok(format!(
        "mutation register preserved or tightened ({removed} survivor entry/entries removed)"
    ))
}

fn check_bites_additive(before: &str, after: &str) -> Result<String, String> {
    let before_tbl = parse_toml(before).map_err(|err| format!("base bites parse error: {err}"))?;
    let after_tbl =
        parse_toml(after).map_err(|err| format!("proposed bites parse error: {err}"))?;
    check_non_array_keys_equal(&before_tbl, &after_tbl, &BITE_KEYS, "bites")?;
    let mut added = 0usize;
    for &key in &BITE_KEYS {
        let b_arr = match before_tbl.get(key) {
            Some(TomlValue::Array(items)) => items.as_slice(),
            Some(_) => return Err(format!("base bites '{key}' is not an array")),
            None => &[],
        };
        let a_arr = match after_tbl.get(key) {
            Some(TomlValue::Array(items)) => items.as_slice(),
            Some(_) => return Err(format!("proposed bites '{key}' is not an array")),
            None => &[],
        };
        if !is_multiset_subset(b_arr, a_arr) {
            return Err(format!(
                "bites '{key}' deleted, modified, or weakened an existing bite"
            ));
        }
        added += a_arr.len() - b_arr.len();
    }
    Ok(format!(
        "bites registry preserved or extended ({added} bite(s) added)"
    ))
}

/// Check whether a proposed edit preserves or tightens a monotonic guard file of `kind`.
///
/// # Errors
///
/// Returns a descriptive error message when either document fails to parse or the edit loosens,
/// deletes, or weakens a protected entry.
pub fn check_monotonic_with_kind(
    kind: MonotonicKind,
    before: &str,
    after: &str,
) -> Result<String, String> {
    match kind {
        MonotonicKind::Thresholds => check_thresholds_monotonic_tightening(before, after),
        MonotonicKind::MutationRegister => check_mutation_register_tightening(before, after),
        MonotonicKind::Bites => check_bites_additive(before, after),
    }
}

#[must_use]
pub fn check_monotonic_edit(
    rel: &str,
    before: &str,
    after: &str,
) -> Option<Result<String, String>> {
    Some(check_monotonic_with_kind(
        classify_monotonic_path(rel)?,
        before,
        after,
    ))
}

#[cfg(test)]
mod tests {
    use super::{check_monotonic_edit, is_monotonic_path};

    #[test]
    fn classifies_monotonic_paths() {
        assert!(is_monotonic_path("quality/thresholds.toml"));
        assert!(is_monotonic_path("sub/thresholds.toml"));
        assert!(is_monotonic_path("quality/mutation-register.toml"));
        assert!(is_monotonic_path("sub/mutation-register.toml"));
        assert!(is_monotonic_path("quality/bites.toml"));
        assert!(is_monotonic_path("sub/bites.toml"));
        assert!(is_monotonic_path("formal/model-bites.toml"));
        assert!(!is_monotonic_path("guards/manifest.toml"));
        assert!(!is_monotonic_path("src/main.rs"));
        assert_eq!(check_monotonic_edit("src/main.rs", "", ""), None);
    }

    #[test]
    fn thresholds_allow_tightening_and_reject_loosening() {
        let base = "min_cov = 95\nstrict = false\n[ceilings]\nmax_cog = 80\n";
        let tightened = "min_cov = 98\nstrict = true\nnew_floor = 10\n[ceilings]\nmax_cog = 75\n";
        assert!(
            check_monotonic_edit("quality/thresholds.toml", base, tightened)
                .is_some_and(|r| r.is_ok_and(|msg| msg.contains("4 key(s) tightened or added")))
        );
        assert!(
            check_monotonic_edit("quality/thresholds.toml", base, base)
                .is_some_and(|r| r.is_ok_and(|msg| msg.contains("0 key(s)")))
        );
        assert!(
            check_monotonic_edit(
                "quality/thresholds.toml",
                base,
                "min_cov = 90\nstrict = false\n[ceilings]\nmax_cog = 80\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit(
                "quality/thresholds.toml",
                base,
                "min_cov = 95\nstrict = false\n[ceilings]\nmax_cog = 85\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/thresholds.toml", "bad = [", base)
                .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/thresholds.toml", base, "bad = [")
                .is_some_and(|r| r.is_err())
        );
    }

    #[test]
    fn mutation_register_allows_deleting_stale_survivors_only() {
        let base = "version = 1\n[[survivor]]\nidentity = \"a\"\n[[survivor]]\nidentity = \"b\"\n";
        let pruned = "version = 1\n[[survivor]]\nidentity = \"a\"\n";
        assert!(
            check_monotonic_edit("quality/mutation-register.toml", base, pruned).is_some_and(
                |r| r.is_ok_and(|msg| msg.contains("1 survivor entry/entries removed"))
            )
        );
        assert!(
            check_monotonic_edit(
                "quality/mutation-register.toml",
                base,
                "version = 1\n[[survivor]]\nidentity = \"a\"\n[[survivor]]\nidentity = \"c\"\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit(
                "quality/mutation-register.toml",
                base,
                "version = 2\n[[survivor]]\nidentity = \"a\"\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit(
                "quality/mutation-register.toml",
                base,
                "version = 1\nextra = true\n[[survivor]]\nidentity = \"a\"\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/mutation-register.toml", "bad = [", pruned)
                .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/mutation-register.toml", base, "bad = [")
                .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit(
                "quality/mutation-register.toml",
                "version = 1\nsurvivor = 1\n",
                pruned
            )
            .is_some_and(|r| r.is_err_and(|m| m.contains("not an array")))
        );
        assert!(
            check_monotonic_edit(
                "quality/mutation-register.toml",
                base,
                "version = 1\nsurvivor = 1\n"
            )
            .is_some_and(|r| r.is_err_and(|m| m.contains("not an array")))
        );
    }

    #[test]
    fn bites_allow_additions_and_reject_weakening_or_deletion() {
        let base = "setup = [\"true\"]\n[[bite]]\ngate = \"lint\"\nname = \"b1\"\n";
        let added = "setup = [\"true\"]\n[[bite]]\ngate = \"lint\"\nname = \"b1\"\n[[bite]]\ngate = \"test\"\nname = \"b2\"\n";
        assert!(
            check_monotonic_edit("quality/bites.toml", base, added)
                .is_some_and(|r| r.is_ok_and(|msg| msg.contains("1 bite(s) added")))
        );
        assert!(
            check_monotonic_edit(
                "quality/bites.toml",
                base,
                "setup = [\"true\"]\n[[bite]]\ngate = \"lint\"\nname = \"changed\"\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/bites.toml", base, "setup = [\"true\"]\n")
                .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit(
                "quality/bites.toml",
                base,
                "setup = [\"false\"]\n[[bite]]\ngate = \"lint\"\nname = \"b1\"\n"
            )
            .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/bites.toml", "bad = [", added)
                .is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit("quality/bites.toml", base, "bad = [").is_some_and(|r| r.is_err())
        );
        assert!(
            check_monotonic_edit(
                "quality/bites.toml",
                "setup = [\"true\"]\nbite = 1\n",
                added
            )
            .is_some_and(|r| r.is_err_and(|m| m.contains("not an array")))
        );
        assert!(
            check_monotonic_edit("quality/bites.toml", base, "setup = [\"true\"]\nbite = 1\n")
                .is_some_and(|r| r.is_err_and(|m| m.contains("not an array")))
        );
    }
}
