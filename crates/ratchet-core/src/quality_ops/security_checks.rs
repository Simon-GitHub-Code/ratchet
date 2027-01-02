#[allow(clippy::wildcard_imports)]
use super::*;
use crate::config::glob_matches;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

fn has_word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_')
}

fn has_word_boundary_after(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'=')
}

fn has_stack_trace_leak(text: &str) -> bool {
    if text.contains("Traceback (most recent call last):") || text.contains("stack backtrace:") {
        return true;
    }
    let bytes = text.as_bytes();
    for (idx, _) in text.match_indices("panic:") {
        if has_word_boundary_before(bytes, idx)
            && bytes.get(idx + 6).is_some_and(u8::is_ascii_whitespace)
        {
            return true;
        }
    }
    for (idx, _) in text.match_indices("File \"") {
        if let Some(q) = text[idx + 6..].find('"')
            && let Some(rest) = text[idx + 7 + q..].strip_prefix(", line ")
            && rest.bytes().next().is_some_and(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    text.lines().any(|line| {
        let t = line.trim_start_matches([' ', '\t']);
        t.len() < line.len()
            && t.strip_prefix("at ")
                .and_then(|r| r.split_once('('))
                .and_then(|(_, after)| after.split_once(')'))
                .and_then(|(inside, _)| inside.rsplit_once(':'))
                .is_some_and(|(_, num)| num.bytes().next().is_some_and(|b| b.is_ascii_digit()))
    })
}

fn has_internal_path_leak(text: &str) -> bool {
    let bytes = text.as_bytes();
    INTERNAL_PATH_ROOTS.iter().any(|root| {
        text.match_indices(root).any(|(idx, _)| {
            let prev_ok = idx == 0
                || matches!(
                    bytes[idx - 1],
                    b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'=' | b'('
                );
            let next_ok = bytes.get(idx + root.len()).is_some_and(|&b| {
                !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b')' | b'>')
            });
            prev_ok && next_ok
        })
    })
}

fn has_credential_leak(text: &str) -> bool {
    if text
        .find("-----BEGIN ")
        .is_some_and(|i| text[i..].contains("PRIVATE KEY-----"))
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let ob = text.as_bytes();
    for (idx, _) in lower.match_indices("bearer") {
        if has_word_boundary_before(lb, idx) {
            let mut cur = idx + 6;
            while cur < ob.len() && matches!(ob[cur], b' ' | b'\t') {
                cur += 1;
            }
            if cur > idx + 6 {
                let start = cur;
                while cur < ob.len() && is_token_char(ob[cur]) {
                    cur += 1;
                }
                if cur - start >= 8 {
                    return true;
                }
            }
        }
    }
    for (idx, _) in text.match_indices("AKIA") {
        if has_word_boundary_before(ob, idx)
            && idx + 20 <= ob.len()
            && has_word_boundary_after(ob, idx + 20)
            && ob[idx + 4..idx + 20]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
    }
    for (pref, min_len) in [
        ("sk_live_", 8usize),
        ("ghp_", 20),
        ("gho_", 20),
        ("ghu_", 20),
        ("ghs_", 20),
        ("ghr_", 20),
    ] {
        for (idx, _) in text.match_indices(pref) {
            if has_word_boundary_before(ob, idx) {
                let mut cur = idx + pref.len();
                while cur < ob.len() && ob[cur].is_ascii_alphanumeric() {
                    cur += 1;
                }
                if cur - (idx + pref.len()) >= min_len && has_word_boundary_after(ob, cur) {
                    return true;
                }
            }
        }
    }
    for kw in [
        "api_key",
        "api-key",
        "apikey",
        "secret",
        "passwd",
        "auth_token",
        "auth-token",
        "authtoken",
    ] {
        for (idx, _) in lower.match_indices(kw) {
            if !has_word_boundary_before(lb, idx) {
                continue;
            }
            let mut cur = idx + kw.len();
            while cur < ob.len() && matches!(ob[cur], b' ' | b'\t') {
                cur += 1;
            }
            if ob.get(cur).is_some_and(|&b| matches!(b, b':' | b'=')) {
                cur += 1;
                while cur < ob.len() && matches!(ob[cur], b' ' | b'\t') {
                    cur += 1;
                }
                if ob.get(cur).is_some_and(|&b| matches!(b, b'"' | b'\'')) {
                    cur += 1;
                }
                let start = cur;
                while cur < ob.len() && is_token_char(ob[cur]) {
                    cur += 1;
                }
                if cur - start >= 8 {
                    return true;
                }
            }
        }
    }
    false
}

#[must_use]
pub fn scan_error_envelope(text: &str) -> Vec<&'static str> {
    let mut leaks = Vec::new();
    if has_stack_trace_leak(text) {
        leaks.push("stack-trace");
    }
    if has_internal_path_leak(text) {
        leaks.push("internal-path");
    }
    if has_credential_leak(text) {
        leaks.push("credential-pattern");
    }
    leaks
}

#[must_use]
pub fn check_error_envelopes(samples: &[PathBuf]) -> (usize, Vec<String>) {
    if samples.is_empty() {
        return (0, vec![String::from("no error envelope samples provided")]);
    }
    let mut checked = 0;
    let mut findings = Vec::new();
    for sample in samples {
        let Ok(text) = fs::read_to_string(sample) else {
            findings.push(format!("{}: missing sample file", sample.display()));
            continue;
        };
        checked += 1;
        let leaks = scan_error_envelope(&text);
        if !leaks.is_empty() {
            findings.push(format!("{}: leaked {}", sample.display(), leaks.join(", ")));
        }
    }
    (checked, findings)
}

#[must_use]
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let stripped = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if stripped.chars().any(char::is_whitespace) {
        return None;
    }
    let core = stripped.split(['-', '+']).next().unwrap_or(stripped);
    let mut parts = core.split('.');
    let triple = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    parts.next().is_none().then_some(triple)
}

#[derive(Debug, Clone, Default)]
pub struct WireCompatOptions {
    pub base_version: Option<String>,
    pub head_version: Option<String>,
    pub reader_cmd: Option<String>,
    pub payload_path: Option<PathBuf>,
    pub lifecycle: Option<String>,
    pub root: Option<PathBuf>,
}

pub(super) fn load_json_object(path: &Path, label: &str) -> Result<JsonValue, String> {
    let text = fs::read_to_string(path)
        .map_err(|_| format!("{label}: missing file {}", path.display()))?;
    let val = parse_json(&text)
        .map_err(|e| format!("{label}: invalid JSON in {}: {e}", path.display()))?;
    if val.as_object().is_none() {
        return Err(format!(
            "{label}: JSON root in {} must be an object",
            path.display()
        ));
    }
    Ok(val)
}

fn openapi_type_sig(schema: Option<&JsonValue>) -> String {
    let Some(obj) = schema else {
        return String::from("unknown");
    };
    if let Some(r) = obj.get("$ref").and_then(JsonValue::as_str) {
        return format!("ref:{r}");
    }
    let ty = obj
        .get("type")
        .and_then(JsonValue::as_str)
        .unwrap_or("object");
    if ty == "array" {
        return format!("array<{}>", openapi_type_sig(obj.get("items")));
    }
    if let Some(fmt) = obj.get("format").and_then(JsonValue::as_str) {
        return format!("{ty}:{fmt}");
    }
    ty.to_owned()
}

fn project_openapi_doc_fields(doc: &JsonValue) -> Option<BTreeMap<String, (String, bool)>> {
    let paths = doc.get("paths")?.as_object()?;
    let mut fields = BTreeMap::new();
    for (route, methods_val) in paths {
        let Some(methods) = methods_val.as_object() else {
            continue;
        };
        for (method, op_val) in methods {
            let upper = method.to_ascii_uppercase();
            if !HTTP_METHODS.contains(&upper.as_str()) {
                continue;
            }
            let op_key = format!("op:{upper} {route}");
            fields.insert(op_key.clone(), (String::from("operation"), true));
            if let Some(params) = op_val.get("parameters").and_then(JsonValue::as_array) {
                for p in params {
                    if let Some(pname) = p.get("name").and_then(JsonValue::as_str) {
                        let pin = p.get("in").and_then(JsonValue::as_str).unwrap_or("query");
                        let req = p
                            .get("required")
                            .and_then(JsonValue::as_bool)
                            .unwrap_or(false);
                        fields.insert(
                            format!("{op_key}:param:{pin}:{pname}"),
                            (openapi_type_sig(p.get("schema")), req),
                        );
                    }
                }
            }
            if let Some(rb) = op_val.get("requestBody") {
                let req = rb
                    .get("required")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let sch = rb
                    .get("content")
                    .and_then(|c| c.get("application/json"))
                    .and_then(|m| m.get("schema"));
                fields.insert(format!("{op_key}:req"), (openapi_type_sig(sch), req));
            }
            if let Some(resps) = op_val.get("responses").and_then(JsonValue::as_object) {
                for (code, rval) in resps {
                    let sch = rval
                        .get("content")
                        .and_then(|c| c.get("application/json"))
                        .and_then(|m| m.get("schema"));
                    let rty = if sch.is_some() {
                        openapi_type_sig(sch)
                    } else {
                        String::from("empty")
                    };
                    fields.insert(format!("{op_key}:resp:{code}"), (rty, true));
                }
            }
        }
    }
    if let Some(schemas) = doc
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(JsonValue::as_object)
    {
        for (sname, sdef) in schemas {
            let skey = format!("schema:{sname}");
            fields.insert(skey.clone(), (openapi_type_sig(Some(sdef)), true));
            let req_set: BTreeSet<&str> = sdef
                .get("required")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten()
                .filter_map(JsonValue::as_str)
                .collect();
            if let Some(props) = sdef.get("properties").and_then(JsonValue::as_object) {
                for (pname, pdef) in props {
                    fields.insert(
                        format!("{skey}.{pname}"),
                        (
                            openapi_type_sig(Some(pdef)),
                            req_set.contains(pname.as_str()),
                        ),
                    );
                }
            }
        }
    }
    Some(fields)
}

fn normalize_schema_fields(
    schema: &JsonValue,
    label: &str,
) -> (BTreeMap<String, (String, bool)>, Vec<String>) {
    if schema.get("fields").is_none()
        && let Some(projected) = project_openapi_doc_fields(schema)
    {
        return (projected, Vec::new());
    }
    let Some(obj) = schema.get("fields").and_then(JsonValue::as_object) else {
        return (
            BTreeMap::new(),
            vec![format!("{label}: schema must define a 'fields' object")],
        );
    };
    let mut parsed = BTreeMap::new();
    let mut errors = Vec::new();
    for (name, spec) in obj {
        if let Some(ty) = spec.as_str() {
            parsed.insert(name.clone(), (ty.to_owned(), false));
        } else if let Some(ty) = spec.get("type").and_then(JsonValue::as_str) {
            let req = spec
                .get("required")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            parsed.insert(name.clone(), (ty.to_owned(), req));
        } else {
            errors.push(format!(
                "{label}: field '{name}' must be a type string or {{type, required}}"
            ));
        }
    }
    (parsed, errors)
}

pub(super) fn extract_schema_refs_from_type(ty: &str, out: &mut BTreeSet<String>) {
    let marker = "#/components/schemas/";
    let mut rest = ty;
    while let Some(idx) = rest.find(marker) {
        let after = &rest[idx + marker.len()..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
            .unwrap_or(after.len());
        if end > 0 {
            out.insert(format!("schema:{}", &after[..end]));
        }
        rest = &after[end..];
    }
}

fn collect_request_bound_schemas(
    base_fields: &BTreeMap<String, (String, bool)>,
    base_ops: &BTreeSet<&str>,
) -> BTreeSet<String> {
    let mut req_schemas = BTreeSet::new();
    for (k, (ty, _)) in base_fields {
        if let Some(op_pos) = k.strip_prefix("op:").and_then(|s| s.find(':')) {
            let op_key = &k[..3 + op_pos];
            let tail = &k[4 + op_pos..];
            if base_ops.contains(op_key) && (tail == "req" || tail.starts_with("param:")) {
                extract_schema_refs_from_type(ty, &mut req_schemas);
            }
        }
    }
    loop {
        let before = req_schemas.len();
        let current: Vec<String> = req_schemas.iter().cloned().collect();
        for (k, (ty, _)) in base_fields {
            let top = k.split(['.', '#']).next().unwrap_or(k.as_str());
            if current.iter().any(|s| s == top) {
                extract_schema_refs_from_type(ty, &mut req_schemas);
            }
        }
        if req_schemas.len() == before {
            break;
        }
    }
    req_schemas
}

fn is_additive_wire_addition(
    name: &str,
    base_ops: &BTreeSet<&str>,
    base_schemas: &BTreeSet<&str>,
    req_schemas: &BTreeSet<String>,
) -> bool {
    if let Some(after_op) = name.strip_prefix("op:") {
        return match after_op.split_once(':') {
            None => !base_ops.contains(name),
            Some((route_part, tail)) => {
                let op_key = format!("op:{route_part}");
                !base_ops.contains(op_key.as_str()) || tail.starts_with("resp:")
            }
        };
    }
    if name.starts_with("schema:") {
        let top = name.split(['.', '#']).next().unwrap_or(name);
        if !base_schemas.contains(top) {
            return true;
        }
        if !base_ops.is_empty() && !req_schemas.contains(top) {
            return true;
        }
    }
    false
}

#[must_use]
pub fn resolve_wire_lifecycle(explicit: Option<&str>, root: Option<&Path>) -> Option<String> {
    if let Some(lc) = explicit {
        return Some(lc.to_owned());
    }
    let root_dir = root?;
    let text = fs::read_to_string(root_dir.join("ratchet.toml")).ok()?;
    let parsed = parse_toml(&text).ok()?;
    parsed
        .get("project")
        .and_then(TomlValue::as_table)
        .and_then(|t| t.get("lifecycle"))
        .and_then(TomlValue::as_str)
        .map(str::to_owned)
}

#[must_use]
pub fn check_wire_compat(
    base_schema_path: &Path,
    head_schema_path: &Path,
    options: &WireCompatOptions,
) -> Vec<String> {
    let mut errors = Vec::new();
    let effective_lifecycle =
        resolve_wire_lifecycle(options.lifecycle.as_deref(), options.root.as_deref());
    if let Some(ref lc) = effective_lifecycle
        && !matches!(lc.as_str(), "draft" | "active" | "deployed")
    {
        errors.push(format!(
            "invalid lifecycle '{lc}'; expected draft, active, or deployed"
        ));
        return errors;
    }
    let base_obj = load_json_object(base_schema_path, "base-schema")
        .map_err(|e| errors.push(e))
        .ok();
    let head_obj = load_json_object(head_schema_path, "head-schema")
        .map_err(|e| errors.push(e))
        .ok();
    let (Some(base_obj), Some(head_obj)) = (base_obj, head_obj) else {
        return errors;
    };
    let (base_fields, b_errs) = normalize_schema_fields(&base_obj, "base-schema");
    let (head_fields, h_errs) = normalize_schema_fields(&head_obj, "head-schema");
    errors.extend(b_errs);
    errors.extend(h_errs);
    let raw_b = options
        .base_version
        .as_deref()
        .or_else(|| base_obj.get("version").and_then(JsonValue::as_str))
        .or_else(|| {
            base_obj
                .get("info")
                .and_then(|i| i.get("version"))
                .and_then(JsonValue::as_str)
        });
    let raw_h = options
        .head_version
        .as_deref()
        .or_else(|| head_obj.get("version").and_then(JsonValue::as_str))
        .or_else(|| {
            head_obj
                .get("info")
                .and_then(|i| i.get("version"))
                .and_then(JsonValue::as_str)
        });
    let (bver, hver) = (raw_b.and_then(parse_semver), raw_h.and_then(parse_semver));
    if bver.is_none() {
        errors.push(format!(
            "base-schema: invalid or missing SemVer version {raw_b:?}"
        ));
    }
    if hver.is_none() {
        errors.push(format!(
            "head-schema: invalid or missing SemVer version {raw_h:?}"
        ));
    }
    let (Some(bv), Some(hv)) = (bver, hver) else {
        return errors;
    };
    if !errors.is_empty() {
        return errors;
    }

    let is_draft = effective_lifecycle.as_deref() == Some("draft");
    let base_ops: BTreeSet<&str> = base_fields
        .keys()
        .map(String::as_str)
        .filter(|k| k.starts_with("op:") && !k[3..].contains(':'))
        .collect();
    let base_schemas: BTreeSet<&str> = base_fields
        .keys()
        .filter(|k| k.starts_with("schema:"))
        .map(|k| k.split(['.', '#']).next().unwrap_or(k.as_str()))
        .collect();
    let req_schemas = collect_request_bound_schemas(&base_fields, &base_ops);

    let mut findings = Vec::new();
    let mut breaking = Vec::new();
    for (name, (bty, breq)) in &base_fields {
        match head_fields.get(name) {
            None => breaking.push(format!("removed field '{name}'")),
            Some((hty, _)) if hty != bty => {
                breaking.push(format!(
                    "changed type of field '{name}' from '{bty}' to '{hty}'"
                ));
            }
            Some((_, true)) if !breq => {
                if !is_additive_wire_addition(name, &base_ops, &base_schemas, &req_schemas) {
                    breaking.push(format!(
                        "tightened field '{name}' from optional to required"
                    ));
                }
            }
            Some(_) => {}
        }
    }
    for (name, (_, hreq)) in &head_fields {
        if !base_fields.contains_key(name)
            && *hreq
            && !is_additive_wire_addition(name, &base_ops, &base_schemas, &req_schemas)
        {
            breaking.push(format!("added required field '{name}'"));
        }
    }
    if !is_draft && !breaking.is_empty() && hv.0 <= bv.0 {
        findings.push(format!(
            "breaking wire change without major version bump ({}.{}.{} -> {}.{}.{}): {}",
            bv.0,
            bv.1,
            bv.2,
            hv.0,
            hv.1,
            hv.2,
            breaking.join("; ")
        ));
    }
    let rejects_unknown = base_obj
        .get("additionalProperties")
        .and_then(JsonValue::as_bool)
        == Some(false)
        || base_obj.get("unknown_fields").and_then(JsonValue::as_str) == Some("reject")
        || base_obj.get("strict").and_then(JsonValue::as_bool) == Some(true);
    if rejects_unknown {
        findings.push(String::from(
            "N-1 base schema rejects additive unknown fields",
        ));
    }
    if let Some(ref reader_cmd) = options.reader_cmd {
        let mut pairs: Vec<(String, JsonValue)> = if let Some(ref pp) = options.payload_path {
            match load_json_object(pp, "payload") {
                Ok(obj) => obj.as_object().map_or_else(Vec::new, ToOwned::to_owned),
                Err(e) => {
                    findings.push(e);
                    return findings;
                }
            }
        } else {
            head_fields
                .iter()
                .map(|(k, (ty, _))| {
                    let val = match ty.as_str() {
                        "integer" => JsonValue::I64(1),
                        "number" => JsonValue::Float(String::from("1.0")),
                        "boolean" => JsonValue::Bool(true),
                        "array" => JsonValue::Array(Vec::new()),
                        "object" => JsonValue::Object(Vec::new()),
                        _ => JsonValue::Str(String::from("sample")),
                    };
                    (k.clone(), val)
                })
                .collect()
        };
        pairs.push((
            String::from(PROBE_FIELD),
            JsonValue::Str(String::from(PROBE_VALUE)),
        ));
        let payload = JsonValue::Object(pairs).to_json();
        let argv = shlex_split(reader_cmd);
        match run_process_with_timeout(
            &argv,
            Path::new("."),
            Some(payload.as_bytes()),
            Duration::from_secs(30),
            &[],
        ) {
            Ok(out) if out.exit_code == Some(0) && !out.timed_out => {}
            Ok(out) => {
                let err_s = String::from_utf8_lossy(&out.stderr);
                let out_s = String::from_utf8_lossy(&out.stdout);
                let detail = if err_s.trim().is_empty() {
                    out_s.trim()
                } else {
                    err_s.trim()
                };
                findings.push(format!(
                    "N-1 reader rejected additive unknown field '{PROBE_FIELD}': {detail}"
                ));
            }
            Err(e) => findings.push(e),
        }
    }
    findings
}

pub(super) fn parse_numeric_ip(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    let numeric = if let Some(hex) = host.strip_prefix("0x").or_else(|| host.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()?
    } else if host.len() > 1
        && host.starts_with('0')
        && host.bytes().all(|b| matches!(b, b'0'..=b'7'))
    {
        u64::from_str_radix(&host[1..], 8).ok()?
    } else if host.bytes().all(|b| b.is_ascii_digit()) {
        host.parse::<u64>().ok()?
    } else {
        return None;
    };
    u32::try_from(numeric)
        .ok()
        .map(|b| IpAddr::V4(Ipv4Addr::from(b)))
}

fn ipv4_refusal_reason(ip: Ipv4Addr) -> Option<&'static str> {
    let [a, b, c, _] = ip.octets();
    if ip.is_loopback() {
        return Some("loopback address");
    }
    if ip.is_link_local() {
        return Some("link-local/metadata address");
    }
    if ip.is_private() {
        return Some("private address");
    }
    let non_global = a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113)
        || a >= 224;
    non_global.then_some("non-global address")
}

fn ip_refusal_reason(addr: IpAddr) -> Option<String> {
    match addr {
        IpAddr::V4(v4) => ipv4_refusal_reason(v4).map(str::to_owned),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return ipv4_refusal_reason(mapped).map(|r| format!("ipv4-mapped {r}"));
            }
            let s0 = v6.segments()[0];
            if v6.is_loopback() {
                Some(String::from("loopback address"))
            } else if (s0 & 0xffc0) == 0xfe80 {
                Some(String::from("link-local/metadata address"))
            } else if (s0 & 0xfe00) == 0xfc00 {
                Some(String::from("private address"))
            } else if v6.is_unspecified()
                || v6.is_multicast()
                || (s0 == 0x2001 && v6.segments()[1] == 0x0db8)
            {
                Some(String::from("non-global address"))
            } else {
                None
            }
        }
    }
}

#[must_use]
pub fn ssrf_target_problem(target: &str, allowed_schemes: &[String]) -> Option<String> {
    let raw = target.trim();
    if raw.is_empty() {
        return Some(String::from("empty target"));
    }
    let host = if let Some((scheme, rest)) = raw.split_once("://") {
        let low = scheme.to_ascii_lowercase();
        if !allowed_schemes.iter().any(|s| s == &low) {
            return Some(format!("disallowed scheme '{low}'"));
        }
        let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
        let hp = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        hp.strip_prefix('[').map_or_else(
            || hp.split(':').next().unwrap_or(""),
            |a| a.split(']').next().unwrap_or(""),
        )
    } else {
        raw.trim_matches(|c| c == '[' || c == ']')
    };
    if host.is_empty() {
        return Some(String::from("missing hostname"));
    }
    let norm = host.trim_end_matches('.').to_ascii_lowercase();
    if BLOCKED_HOST_EXACT.contains(&norm.as_str())
        || BLOCKED_HOST_SUFFIXES.iter().any(|s| norm.ends_with(s))
    {
        return Some(format!("blocked internal hostname '{norm}'"));
    }
    parse_numeric_ip(&norm).and_then(ip_refusal_reason)
}

#[must_use]
pub fn check_ssrf_targets(targets: &[String], allowed_schemes: &[String]) -> (usize, Vec<String>) {
    if targets.is_empty() {
        return (0, vec![String::from("no outbound targets provided")]);
    }
    let findings = targets
        .iter()
        .filter_map(|t| {
            ssrf_target_problem(t, allowed_schemes)
                .map(|p| format!("SSRF target refused: {t} ({p})"))
        })
        .collect();
    (targets.len(), findings)
}

#[must_use]
pub fn parse_budget_spec(raw: &str) -> Option<(String, u64)> {
    let (pat, lim) = raw.rsplit_once('=')?;
    let trimmed = pat.trim();
    let limit = lim.trim().parse::<u64>().ok()?;
    (!trimmed.is_empty() && limit > 0).then(|| (trimmed.to_owned(), limit))
}

#[must_use]
pub fn load_bundle_budget_config(
    config_path: &Path,
) -> (Vec<(String, u64)>, Option<u64>, Vec<String>) {
    let Ok(text) = fs::read_to_string(config_path) else {
        return (
            Vec::new(),
            None,
            vec![format!("missing budget config {}", config_path.display())],
        );
    };
    let data = match parse_toml(&text) {
        Ok(d) => d,
        Err(e) => {
            return (
                Vec::new(),
                None,
                vec![format!("invalid TOML in {}: {e}", config_path.display())],
            );
        }
    };
    let mut rules = Vec::new();
    let mut errors = Vec::new();
    if let Some(raw_b) = data.get("budgets") {
        if let Some(tbl) = raw_b.as_table() {
            for (pat, val) in tbl {
                if let Some(u) = val
                    .as_i64()
                    .filter(|&n| n > 0)
                    .and_then(|n| u64::try_from(n).ok())
                {
                    rules.push((pat.clone(), u));
                } else {
                    errors.push(format!(
                        "{}: budget for '{pat}' must be a positive integer",
                        config_path.display()
                    ));
                }
            }
        } else {
            errors.push(format!(
                "{}: [budgets] must be a table",
                config_path.display()
            ));
        }
    }
    let total_max = data.get("total_max_bytes").and_then(|v| {
        v.as_i64()
            .filter(|&n| n > 0)
            .and_then(|n| u64::try_from(n).ok())
            .or_else(|| {
                errors.push(format!(
                    "{}: total_max_bytes must be a positive integer",
                    config_path.display()
                ));
                None
            })
    });
    (rules, total_max, errors)
}

#[must_use]
pub fn check_bundle_budget(
    root: &Path,
    rules: &[(String, u64)],
    total_max: Option<u64>,
) -> (u64, Vec<String>) {
    if rules.is_empty() {
        return (0, vec![String::from("no bundle budget rules configured")]);
    }
    let mut disk = Vec::new();
    walk_files_recursive(root, &mut disk);
    let rel_files: Vec<(String, PathBuf)> = disk
        .into_iter()
        .map(|p| {
            let rel = path_to_posix(p.strip_prefix(root).unwrap_or(&p));
            (rel, p)
        })
        .collect();
    let mut findings = Vec::new();
    let mut matched_sizes: BTreeMap<PathBuf, u64> = BTreeMap::new();
    for (pat, ceiling) in rules {
        let matched: Vec<&PathBuf> = rel_files
            .iter()
            .filter(|(rel, _)| glob_matches(pat, rel))
            .map(|(_, p)| p)
            .collect();
        if matched.is_empty() {
            findings.push(format!("bundle budget glob '{pat}' matched 0 files"));
            continue;
        }
        let mut group_bytes = 0u64;
        for full in matched {
            let sz = fs::metadata(full).map_or(0, |m| m.len());
            matched_sizes.insert(full.clone(), sz);
            group_bytes = group_bytes.saturating_add(sz);
        }
        if group_bytes > *ceiling {
            findings.push(format!(
                "bundle budget exceeded for '{pat}': {group_bytes} bytes > {ceiling} bytes"
            ));
        }
    }
    let total: u64 = matched_sizes.values().copied().sum();
    if let Some(max) = total_max
        && total > max
    {
        findings.push(format!(
            "total bundle budget exceeded: {total} bytes > {max} bytes"
        ));
    }
    (total, findings)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TautologyFinding {
    pub path: String,
    pub line: usize,
    pub kind: String,
    pub test_name: String,
    pub detail: String,
}

impl TautologyFinding {
    pub(super) fn new(path: &str, line: usize, kind: &str, test_name: &str, detail: &str) -> Self {
        Self {
            path: path.to_owned(),
            line,
            kind: kind.to_owned(),
            test_name: test_name.to_owned(),
            detail: detail.to_owned(),
        }
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let loc = if self.line > 0 {
            format!("{}:{}", self.path, self.line)
        } else {
            self.path.clone()
        };
        format!("{loc}: [{}] {}: {}", self.kind, self.test_name, self.detail)
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("path"), JsonValue::Str(self.path.clone())),
            (String::from("line"), JsonValue::U64(self.line as u64)),
            (String::from("kind"), JsonValue::Str(self.kind.clone())),
            (
                String::from("test_name"),
                JsonValue::Str(self.test_name.clone()),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct AntiTautologyReport {
    pub passed: bool,
    pub ground_truth_preserved: usize,
    pub findings: Vec<TautologyFinding>,
}

impl AntiTautologyReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if self.findings.is_empty() {
            return String::from("anti-tautology: green\n");
        }
        format!(
            "{}\n",
            self.findings
                .iter()
                .map(TautologyFinding::format_text)
                .collect::<Vec<_>>()
                .join("\n")
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("ground_truth_preserved"),
                JsonValue::U64(self.ground_truth_preserved as u64),
            ),
            (
                String::from("findings"),
                JsonValue::Array(
                    self.findings
                        .iter()
                        .map(TautologyFinding::to_json_value)
                        .collect(),
                ),
            ),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone)]
pub struct IndependenceResult {
    pub oracle: String,
    pub impl_path: String,
    pub similarity: f64,
    pub max_similarity: f64,
    pub passed: bool,
    pub mode: String,
    pub error: Option<String>,
}

impl IndependenceResult {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(ref e) = self.error {
            return format!("oracle-independence: red: {e}\n");
        }
        if self.passed {
            format!(
                "oracle-independence: green: similarity {:.4} <= {:.4} ({})\n",
                self.similarity, self.max_similarity, self.mode
            )
        } else {
            format!(
                "oracle-independence: red: similarity {:.4} > {:.4} ({}); oracle duplicates implementation under test\n",
                self.similarity, self.max_similarity, self.mode
            )
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("oracle"), JsonValue::Str(self.oracle.clone())),
            (String::from("impl"), JsonValue::Str(self.impl_path.clone())),
            (String::from("similarity"), json_f64(self.similarity)),
            (
                String::from("max_similarity"),
                json_f64(self.max_similarity),
            ),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (String::from("mode"), JsonValue::Str(self.mode.clone())),
            (
                String::from("error"),
                self.error
                    .as_ref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
            ),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone)]
pub struct VerifyOracleResult {
    pub oracle: String,
    pub passed: bool,
    pub mutation: Option<String>,
    pub detail: String,
}

impl VerifyOracleResult {
    #[must_use]
    pub fn format_text(&self) -> String {
        format!(
            "verify-oracle: {}: {}\n",
            if self.passed { "green" } else { "red" },
            self.detail
        )
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("oracle"), JsonValue::Str(self.oracle.clone())),
            (String::from("passed"), JsonValue::Bool(self.passed)),
            (
                String::from("mutation"),
                self.mutation
                    .as_ref()
                    .map_or(JsonValue::Null, |m| JsonValue::Str(m.clone())),
            ),
            (String::from("detail"), JsonValue::Str(self.detail.clone())),
        ])
        .to_json()
    }
}

pub(super) fn is_ground_truth_path(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    parts
        .windows(2)
        .any(|w| w[0] == "tests" && w[1] == "ground-truth")
}

pub(super) fn is_allowed_skip_reason(reason: &str, allow_reasons: &[String]) -> bool {
    let bytes = reason.as_bytes();
    let has_ticket = (0..bytes.len()).any(|i| {
        (bytes[i] == b'#' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
            || (bytes[i..].starts_with(b"owner:") && !reason[i + 6..].trim_start().is_empty())
            || (bytes[i].is_ascii_uppercase() && {
                let mut j = i + 1;
                while j < bytes.len()
                    && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit())
                {
                    j += 1;
                }
                j > i + 1
                    && bytes.get(j) == Some(&b'-')
                    && bytes.get(j + 1).is_some_and(u8::is_ascii_digit)
            })
    });
    has_ticket
        || allow_reasons
            .iter()
            .any(|a| !a.is_empty() && reason.contains(a.as_str()))
}

pub(super) fn collapse_ws(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

pub(super) fn split_top_level_args(inner: &str) -> Vec<String> {
    let (mut args, mut cur, mut depth, mut quote) = (Vec::new(), String::new(), 0usize, None);
    for ch in inner.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => args.push(std::mem::take(&mut cur)),
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        args.push(cur);
    }
    args
}

#[derive(Default)]
struct PyAntiVacuityState {
    conditional_obs: usize,
    unguarded_if_line: usize,
    in_except_indent: Option<usize>,
    in_if_indent: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
fn finalize_py_test_findings(
    label: &str,
    fn_name: &str,
    def_line: usize,
    obs: usize,
    mock: usize,
    av: &PyAntiVacuityState,
    fn_findings: &mut Vec<TautologyFinding>,
) {
    let has_skip = fn_findings.iter().any(|f| f.kind == KIND_EARLY_RETURN_SKIP);
    if obs == 0 && mock > 0 {
        fn_findings.push(TautologyFinding::new(
            label,
            def_line,
            KIND_MOCK_ONLY,
            fn_name,
            "test only asserts mock calls with no observable state or output assertion",
        ));
    } else if obs == 0 && mock == 0 && !has_skip {
        fn_findings.push(TautologyFinding::new(
            label,
            def_line,
            KIND_ZERO_ASSERTION,
            fn_name,
            "test has zero assertions",
        ));
    } else if obs > 0 && av.conditional_obs == obs && av.unguarded_if_line > 0 {
        fn_findings.push(TautologyFinding::new(
            label,
            av.unguarded_if_line,
            KIND_VACUOUS_CONDITION,
            fn_name,
            "unguarded if block contains test's only assertions without else",
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_python_anti_vacuity_line(
    label: &str,
    fn_name: &str,
    fn_indent: usize,
    line_no: usize,
    indent: usize,
    bt: &str,
    state: &mut PyAntiVacuityState,
    fn_findings: &mut Vec<TautologyFinding>,
) {
    if let Some(ex_ind) = state.in_except_indent {
        if indent > ex_ind && bt == "pass" {
            fn_findings.push(TautologyFinding::new(
                label,
                line_no,
                KIND_SILENT_CATCH,
                fn_name,
                "silent except pass in test",
            ));
        }
        if indent <= ex_ind {
            state.in_except_indent = None;
        }
    }
    if let Some(if_ind) = state.in_if_indent
        && indent <= if_ind
    {
        state.in_if_indent = None;
    }
    if bt.starts_with("except") && bt.ends_with(':') {
        state.in_except_indent = Some(indent);
    } else if bt.starts_with("else:") {
        state.unguarded_if_line = 0;
        state.in_if_indent = None;
    } else if bt.starts_with("if ") && bt.ends_with(':') && indent <= fn_indent + 4 {
        state.in_if_indent = Some(indent);
        state.unguarded_if_line = line_no;
    }
    if bt.contains("time.sleep(") {
        fn_findings.push(TautologyFinding::new(
            label,
            line_no,
            KIND_SLEEP_IN_TEST,
            fn_name,
            "sleep call inside test introduces flakiness",
        ));
    }
    if let Some(rhs) = bt.strip_prefix("_ =")
        && [".verify(", ".check(", "verify(", "check("]
            .iter()
            .any(|n| rhs.contains(n))
    {
        fn_findings.push(TautologyFinding::new(
            label,
            line_no,
            KIND_DISCARDED_VERDICT,
            fn_name,
            "discarded verdict or check result via '_ ='",
        ));
    }
}

#[must_use]
pub fn check_python_tautologies(
    label: &str,
    text: &str,
    allow_skip_reasons: &[String],
) -> Vec<TautologyFinding> {
    const PY_MOCK_CALLS: &[&str] = &[
        ".assert_called",
        ".assert_called_once",
        ".assert_called_with",
        ".assert_called_once_with",
        ".assert_any_call",
        ".assert_has_calls",
        ".assert_not_called",
    ];
    let lines: Vec<&str> = text.lines().collect();
    let mut findings = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        let Some(after_def) = trimmed
            .strip_prefix("def ")
            .or_else(|| trimmed.strip_prefix("async def "))
        else {
            i += 1;
            continue;
        };
        let fn_name = after_def.split(['(', ':']).next().unwrap_or("").trim();
        if !fn_name.starts_with("test_") {
            i += 1;
            continue;
        }
        let fn_indent = lines[i].len() - lines[i].trim_start().len();
        let mut fn_findings = Vec::new();
        let mut dec = i;
        while dec > 0 && lines[dec - 1].trim().starts_with('@') {
            let p = lines[dec - 1].trim();
            let is_skip = (p.contains(".skip") || p.starts_with("@skip"))
                && !p.contains("skipif(")
                && !p.contains("skipIf(");
            let is_true_skipif = (p.contains("skipif(") || p.contains("skipIf("))
                && p.split_once('(')
                    .is_some_and(|(_, a)| a.trim_start().starts_with("True"));
            if (is_skip || is_true_skipif) && !is_allowed_skip_reason(p, allow_skip_reasons) {
                fn_findings.push(TautologyFinding::new(
                    label,
                    dec,
                    KIND_EARLY_RETURN_SKIP,
                    fn_name,
                    "unconditional skip decorator without ticket or owner",
                ));
            }
            dec -= 1;
        }
        let mut end = i + 1;
        while end < lines.len() {
            let l = lines[end];
            if !l.trim().is_empty()
                && !l.trim().starts_with('#')
                && l.len() - l.trim_start().len() <= fn_indent
            {
                break;
            }
            end += 1;
        }
        let (mut obs, mut mock, mut saw_assert) = (0usize, 0usize, false);
        let mut av = PyAntiVacuityState::default();
        for (off, &raw) in lines[i + 1..end].iter().enumerate() {
            let line_no = i + 2 + off;
            let indent = raw.len() - raw.trim_start().len();
            let bt = raw.trim();
            if bt.is_empty() || bt.starts_with('#') {
                continue;
            }
            scan_python_anti_vacuity_line(
                label,
                fn_name,
                fn_indent,
                line_no,
                indent,
                bt,
                &mut av,
                &mut fn_findings,
            );
            if !saw_assert
                && raw.len() - raw.trim_start().len() <= fn_indent + 4
                && (bt == "return" || bt.starts_with("return "))
            {
                fn_findings.push(TautologyFinding::new(
                    label,
                    line_no,
                    KIND_EARLY_RETURN_SKIP,
                    fn_name,
                    "unconditional return before assert",
                ));
                saw_assert = true;
                continue;
            }
            if (bt.contains("pytest.skip(") || bt.contains(".skipTest("))
                && !is_allowed_skip_reason(bt, allow_skip_reasons)
            {
                fn_findings.push(TautologyFinding::new(
                    label,
                    line_no,
                    KIND_EARLY_RETURN_SKIP,
                    fn_name,
                    "unconditional skip() without ticket or owner",
                ));
            }
            if PY_MOCK_CALLS.iter().any(|c| bt.contains(c))
                || (bt.starts_with("assert ")
                    && [".called", ".call_count"].iter().any(|a| bt.contains(a))
                    && !bt.contains('('))
            {
                mock += 1;
                saw_assert = true;
            } else if let Some(expr) = bt.strip_prefix("assert ") {
                saw_assert = true;
                obs += 1;
                if av.in_if_indent.is_some() {
                    av.conditional_obs += 1;
                }
                let t = expr.trim();
                let is_const = matches!(t, "True" | "1" | "not False");
                let is_self = ["==", "<=", ">=", " is "].iter().any(|op| {
                    t.split_once(op).is_some_and(|(l, r)| {
                        let ln = collapse_ws(l);
                        let rn = collapse_ws(r.split(',').next().unwrap_or(r));
                        !ln.is_empty() && ln == rn
                    })
                });
                if is_const || is_self {
                    fn_findings.push(TautologyFinding::new(
                        label,
                        line_no,
                        KIND_SELF_COMPARISON,
                        fn_name,
                        if is_const {
                            "tautological constant assertion"
                        } else {
                            "self-comparison assertion"
                        },
                    ));
                }
            } else if bt.contains("raises(") || bt.contains("assertRaises") || bt.contains("assert")
            {
                saw_assert = true;
                obs += 1;
                if let Some(idx) = bt.find("assertEqual(")
                    && let Some(close) = bt[idx + 12..].rfind(')')
                {
                    let args = split_top_level_args(&bt[idx + 12..idx + 12 + close]);
                    if args.len() >= 2 && collapse_ws(&args[0]) == collapse_ws(&args[1]) {
                        fn_findings.push(TautologyFinding::new(
                            label,
                            line_no,
                            KIND_SELF_COMPARISON,
                            fn_name,
                            "self-comparison in assertEqual()",
                        ));
                    }
                }
            }
        }
        finalize_py_test_findings(label, fn_name, i + 1, obs, mock, &av, &mut fn_findings);
        findings.extend(fn_findings);
        i = end;
    }
    findings
}
