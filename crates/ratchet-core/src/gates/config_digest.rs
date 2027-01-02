use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use super::common::{GateOutcome, MANIFEST_PATH, matches_any, tracked_paths};
use super::ops::{SnapshotMode, snapshot_group_patterns};
use crate::crypto::sha256_hex;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, escape_toml_string, parse_toml};

pub const CONFIG_DIGESTS_PATH: &str = "quality/config-digests.toml";

fn canonical_json(val: &JsonValue) -> String {
    match val {
        JsonValue::Object(entries) => {
            let mut sorted: Vec<(&str, &JsonValue)> =
                entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
            sorted.sort_by_key(|(k, _)| *k);
            let inner: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}:{}",
                        JsonValue::Str(k.to_owned()).to_json(),
                        canonical_json(v)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        JsonValue::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", inner.join(","))
        }
        other => other.to_json(),
    }
}

fn canonical_toml(val: &TomlValue) -> String {
    match val {
        TomlValue::Table(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}={}", escape_toml_string(k), canonical_toml(&map[k])))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        TomlValue::Array(items) => {
            let inner: Vec<String> = items.iter().map(canonical_toml).collect();
            format!("[{}]", inner.join(","))
        }
        TomlValue::Str(s) => format!("s:{}", escape_toml_string(s)),
        TomlValue::Int(n) => format!("i:{n}"),
        TomlValue::Float(f) => format!("f:{f}"),
        TomlValue::Bool(b) => format!("b:{b}"),
    }
}

#[must_use]
pub fn canonicalize_config_bytes(path: &str, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let ext = Path::new(path).extension().and_then(|e| e.to_str());
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("jsonc"))
        && let Ok(parsed) = parse_json(&text)
    {
        return canonical_json(&parsed);
    }
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("toml"))
        && let Ok(parsed) = parse_toml(&text)
    {
        return canonical_toml(&TomlValue::Table(parsed));
    }
    text.lines()
        .map(str::trim_end)
        .filter(|line| {
            let t = line.trim_start();
            !t.is_empty() && !t.starts_with('#')
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn digest_config_file(path: &str, bytes: &[u8]) -> String {
    let canonical = canonicalize_config_bytes(path, bytes);
    format!("sha256:{}", sha256_hex(canonical.as_bytes()))
}

fn format_digest_manifest(digests: &BTreeMap<String, String>) -> String {
    let mut out = String::from("version = 1\n\n[digests]\n");
    for (path, digest) in digests {
        let _ = writeln!(
            out,
            "{} = {}",
            escape_toml_string(path),
            escape_toml_string(digest)
        );
    }
    out
}

fn parse_digest_manifest(text: &str) -> Result<BTreeMap<String, String>, String> {
    let parsed = parse_toml(text).map_err(|e| format!("{CONFIG_DIGESTS_PATH}: {e}"))?;
    let table = parsed
        .get("digests")
        .and_then(TomlValue::as_table)
        .ok_or_else(|| format!("{CONFIG_DIGESTS_PATH}: missing [digests] table"))?;
    let mut out = BTreeMap::new();
    for (k, v) in table {
        let digest = v
            .as_str()
            .ok_or_else(|| format!("{CONFIG_DIGESTS_PATH}: digest for '{k}' must be a string"))?;
        out.insert(k.clone(), digest.to_owned());
    }
    Ok(out)
}

#[must_use]
pub fn run_config_digests(root: &Path, group: &str, mode: SnapshotMode) -> GateOutcome {
    let gate = match mode {
        SnapshotMode::Write => "snapshots",
        SnapshotMode::Check => "snapshots-check",
    };
    let Some(patterns) = snapshot_group_patterns(root, group) else {
        return GateOutcome::report(
            gate,
            vec![format!("{MANIFEST_PATH}: no group named '{group}'")],
            None,
        );
    };
    let mut wanted = BTreeMap::new();
    for path in tracked_paths(root) {
        if matches_any(&path, &patterns)
            && let Ok(bytes) = fs::read(root.join(&path))
        {
            wanted.insert(path.clone(), digest_config_file(&path, &bytes));
        }
    }
    let manifest_path = root.join(CONFIG_DIGESTS_PATH);
    match mode {
        SnapshotMode::Write => {
            if let Some(parent) = manifest_path.parent()
                && let Err(err) = fs::create_dir_all(parent)
            {
                return GateOutcome::report(gate, vec![err.to_string()], None);
            }
            if let Err(err) = fs::write(&manifest_path, format_digest_manifest(&wanted)) {
                return GateOutcome::report(gate, vec![err.to_string()], None);
            }
            GateOutcome::report(gate, Vec::new(), None)
        }
        SnapshotMode::Check => {
            let Ok(text) = fs::read_to_string(&manifest_path) else {
                return GateOutcome::report(
                    gate,
                    vec![format!(
                        "{CONFIG_DIGESTS_PATH}: missing; run `ratchet gate snapshots --digest --write`"
                    )],
                    None,
                );
            };
            let present = match parse_digest_manifest(&text) {
                Ok(m) => m,
                Err(err) => return GateOutcome::report(gate, vec![err], None),
            };
            let mut problems = Vec::new();
            for (path, expected) in &wanted {
                match present.get(path) {
                    None => problems.push(format!(
                        "{CONFIG_DIGESTS_PATH}: missing digest for '{path}'; run `ratchet gate snapshots --digest --write`"
                    )),
                    Some(actual) if actual != expected => problems.push(format!(
                        "{CONFIG_DIGESTS_PATH}: digest mismatch for '{path}' (expected {actual}, got {expected})"
                    )),
                    Some(_) => {}
                }
            }
            for path in present.keys() {
                if !wanted.contains_key(path) {
                    problems.push(format!(
                        "{CONFIG_DIGESTS_PATH}: stale digest for '{path}'; its config is gone"
                    ));
                }
            }
            problems.sort();
            GateOutcome::report(gate, problems, None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{canonicalize_config_bytes, digest_config_file, parse_digest_manifest};

    #[test]
    fn canonicalizes_json_toml_and_text_ignoring_comments_and_key_order() {
        let j1 = digest_config_file("a.json", br#"{"b": 2, "a": [1, {"y": true, "x": null}]}"#);
        let j2 = digest_config_file("a.json", br#"{"a":[1,{"x":null,"y":true}],"b":2}"#);
        let j3 = digest_config_file("a.json", br#"{"a":[1,{"x":null,"y":false}],"b":2}"#);
        assert_eq!(j1, j2);
        assert_ne!(j1, j3);

        let t1 = digest_config_file(
            "c.toml",
            b"# comment\nb = 2\na = 1\nf = 1.5\nok = true\narr = [\"x\"]\n",
        );
        let t2 = digest_config_file(
            "c.toml",
            b"a = 1\narr = [\"x\"]\nb = 2\nf = 1.5\nok = true\n",
        );
        let t3 = digest_config_file(
            "c.toml",
            b"a = 2\narr = [\"x\"]\nb = 2\nf = 1.5\nok = true\n",
        );
        assert_eq!(t1, t2);
        assert_ne!(t1, t3);

        let txt1 = canonicalize_config_bytes("clippy.conf", b"# head\nval = 1   \n\n");
        let txt2 = canonicalize_config_bytes("clippy.conf", b"val = 1\n");
        assert_eq!(txt1, txt2);

        assert!(parse_digest_manifest("version = 1\n").is_err());
        assert!(parse_digest_manifest("[digests]\na = 1\n").is_err());
    }
}
