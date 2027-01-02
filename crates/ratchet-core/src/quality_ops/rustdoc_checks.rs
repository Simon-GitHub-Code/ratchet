use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use crate::config::glob_matches;
use crate::crypto::{encode_hex, sha256};
use crate::git::atomic_write;
use crate::json::{JsonValue, parse_json};
use crate::toml::{TomlValue, parse_toml};
use crate::workspace::{
    Ecosystem, WorkspaceGraph, list_workspace_files, normalize_rel_path, push_framed,
};

use super::THRESHOLDS_REL;
use super::lexer::{
    SourceLang, TokKind, Token, inner_span, is_product_exempt_test_path, lex_source,
    load_configured_test_globs, skip_balanced, strip_comments_preserving_lines,
    strip_rust_cfg_test_tokens,
};

const RUSTDOC_CACHE_VERSION: &str = "ratchet-rustdoc-cache-v2";
const RUSTDOC_FLAGS_JSON: &str = "-Z unstable-options --output-format json -A warnings";

#[derive(Debug, Clone)]
pub struct CrateTargetInfo {
    pub package: String,
    pub lib_name: String,
    pub dir: String,
    pub has_lib: bool,
    pub bin_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustdocViolation {
    pub rule: String,
    pub file: String,
    pub line: u32,
    pub symbol: String,
    pub crate_name: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct RustEncapsulationOptions {
    pub crates: Vec<String>,
    pub validated_structs: Vec<String>,
    pub check_facades: bool,
    pub no_cache: bool,
    pub jobs: Option<usize>,
    pub rustdoc_json_files: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct RustEncapsulationReport {
    pub ok: bool,
    pub crates_checked: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub violations: Vec<RustdocViolation>,
    pub error: Option<String>,
}

impl RustEncapsulationReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(err) = &self.error {
            return format!("rust-encapsulation: red: {err}\n");
        }
        if self.ok {
            return format!(
                "rust-encapsulation: green ({} crate(s) verified, cache hits={}, misses={})\n",
                self.crates_checked, self.cache_hits, self.cache_misses
            );
        }
        let mut out = String::new();
        for v in &self.violations {
            let _ = writeln!(
                out,
                "rust-encapsulation: red: {}:{}: [{}] {}",
                v.file, v.line, v.rule, v.detail
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let viols: Vec<JsonValue> = self.violations.iter().map(violation_to_json).collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("crates_checked"),
                JsonValue::U64(self.crates_checked as u64),
            ),
            (
                String::from("cache_hits"),
                JsonValue::U64(self.cache_hits as u64),
            ),
            (
                String::from("cache_misses"),
                JsonValue::U64(self.cache_misses as u64),
            ),
            (
                String::from("error"),
                self.error
                    .as_ref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
            ),
            (String::from("violations"), JsonValue::Array(viols)),
        ])
        .to_json()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReachabilityOptions {
    pub crates: Vec<String>,
    pub entry_crates: Vec<String>,
    pub facades: Vec<String>,
    pub allow: Vec<String>,
    pub no_cache: bool,
    pub jobs: Option<usize>,
    pub rustdoc_json_files: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ReachabilityReport {
    pub ok: bool,
    pub crates_checked: usize,
    pub pub_fns_checked: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub violations: Vec<RustdocViolation>,
    pub error: Option<String>,
}

impl ReachabilityReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        if let Some(err) = &self.error {
            return format!("reachability: red: {err}\n");
        }
        if self.ok {
            return format!(
                "reachability: green ({} crate(s), {} pub fn(s) verified reachable)\n",
                self.crates_checked, self.pub_fns_checked
            );
        }
        let mut out = String::new();
        for v in &self.violations {
            let _ = writeln!(
                out,
                "reachability: red: {}:{}: [{}] {}",
                v.file, v.line, v.rule, v.detail
            );
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let viols: Vec<JsonValue> = self.violations.iter().map(violation_to_json).collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (
                String::from("crates_checked"),
                JsonValue::U64(self.crates_checked as u64),
            ),
            (
                String::from("pub_fns_checked"),
                JsonValue::U64(self.pub_fns_checked as u64),
            ),
            (
                String::from("cache_hits"),
                JsonValue::U64(self.cache_hits as u64),
            ),
            (
                String::from("cache_misses"),
                JsonValue::U64(self.cache_misses as u64),
            ),
            (
                String::from("error"),
                self.error
                    .as_ref()
                    .map_or(JsonValue::Null, |e| JsonValue::Str(e.clone())),
            ),
            (String::from("violations"), JsonValue::Array(viols)),
        ])
        .to_json()
    }
}

fn encap_error(
    crates_checked: usize,
    cache_hits: usize,
    cache_misses: usize,
    err: String,
) -> RustEncapsulationReport {
    RustEncapsulationReport {
        ok: false,
        crates_checked,
        cache_hits,
        cache_misses,
        violations: Vec::new(),
        error: Some(err),
    }
}

fn reach_error(
    crates_checked: usize,
    cache_hits: usize,
    cache_misses: usize,
    err: String,
) -> ReachabilityReport {
    ReachabilityReport {
        ok: false,
        crates_checked,
        pub_fns_checked: 0,
        cache_hits,
        cache_misses,
        violations: Vec::new(),
        error: Some(err),
    }
}

fn violation_to_json(v: &RustdocViolation) -> JsonValue {
    JsonValue::Object(vec![
        (String::from("rule"), JsonValue::Str(v.rule.clone())),
        (String::from("file"), JsonValue::Str(v.file.clone())),
        (String::from("line"), JsonValue::U64(u64::from(v.line))),
        (String::from("symbol"), JsonValue::Str(v.symbol.clone())),
        (
            String::from("crate_name"),
            JsonValue::Str(v.crate_name.clone()),
        ),
        (String::from("detail"), JsonValue::Str(v.detail.clone())),
    ])
}

fn violation_from_json(v: &JsonValue) -> Option<RustdocViolation> {
    Some(RustdocViolation {
        rule: v.get("rule").and_then(JsonValue::as_str)?.to_owned(),
        file: v.get("file").and_then(JsonValue::as_str)?.to_owned(),
        line: u32::try_from(v.get("line").and_then(JsonValue::as_u64)?).ok()?,
        symbol: v.get("symbol").and_then(JsonValue::as_str)?.to_owned(),
        crate_name: v.get("crate_name").and_then(JsonValue::as_str)?.to_owned(),
        detail: v.get("detail").and_then(JsonValue::as_str)?.to_owned(),
    })
}

fn read_quality_section(root: &Path, section: &str) -> Option<BTreeMap<String, TomlValue>> {
    for rel in ["ratchet.toml", THRESHOLDS_REL] {
        if let Some(tbl) = fs::read_to_string(root.join(rel))
            .ok()
            .and_then(|raw| parse_toml(&raw).ok())
            .and_then(|p| {
                p.get("quality")
                    .and_then(TomlValue::as_table)
                    .and_then(|q| q.get(section))
                    .and_then(TomlValue::as_table)
                    .cloned()
            })
        {
            return Some(tbl);
        }
    }
    None
}

fn is_rs_file(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
}

enum CargoWorkspaceScope {
    Unrestricted,
    RootPackageOnly,
    Workspace {
        members: Vec<String>,
        exclude: Vec<String>,
    },
}

fn load_cargo_workspace_scope(root: &Path) -> CargoWorkspaceScope {
    let Some(parsed) = fs::read_to_string(root.join("Cargo.toml"))
        .ok()
        .and_then(|s| parse_toml(&s).ok())
    else {
        return CargoWorkspaceScope::Unrestricted;
    };
    if let Some(ws) = parsed.get("workspace").and_then(TomlValue::as_table) {
        let members = ws
            .get("members")
            .and_then(TomlValue::as_string_list)
            .unwrap_or_default()
            .into_iter()
            .map(|m| normalize_rel_path(&m))
            .collect();
        let exclude = ws
            .get("exclude")
            .and_then(TomlValue::as_string_list)
            .unwrap_or_default()
            .into_iter()
            .map(|e| normalize_rel_path(&e))
            .collect();
        return CargoWorkspaceScope::Workspace { members, exclude };
    }
    CargoWorkspaceScope::RootPackageOnly
}

fn is_workspace_member(
    scope: &CargoWorkspaceScope,
    pkg_root: &str,
    pkg_manifest: Option<&BTreeMap<String, TomlValue>>,
) -> bool {
    if pkg_root == "." {
        return true;
    }
    match scope {
        CargoWorkspaceScope::Unrestricted => true,
        CargoWorkspaceScope::RootPackageOnly => false,
        CargoWorkspaceScope::Workspace { members, exclude } => {
            if pkg_manifest.and_then(|t| t.get("workspace")).is_some() {
                return false;
            }
            if exclude
                .iter()
                .any(|ex| glob_matches(ex, pkg_root) || pkg_root.starts_with(&format!("{ex}/")))
            {
                return false;
            }
            members.is_empty() || members.iter().any(|m| glob_matches(m, pkg_root))
        }
    }
}

fn discover_cargo_targets(root: &Path, graph: &WorkspaceGraph) -> Vec<CrateTargetInfo> {
    let scope = load_cargo_workspace_scope(root);
    let mut out = Vec::new();
    for pkg in &graph.packages {
        if pkg.ecosystem != Ecosystem::Cargo {
            continue;
        }
        let manifest_abs = root.join(&pkg.manifest_path);
        let parsed = fs::read_to_string(&manifest_abs)
            .ok()
            .and_then(|s| parse_toml(&s).ok());
        if !is_workspace_member(&scope, &pkg.root, parsed.as_ref()) {
            continue;
        }
        let crate_dir = if pkg.root == "." {
            String::new()
        } else {
            pkg.root.clone()
        };
        let prefix = |rel: &str| {
            if crate_dir.is_empty() {
                rel.to_owned()
            } else {
                format!("{crate_dir}/{rel}")
            }
        };
        let lib_table = parsed
            .as_ref()
            .and_then(|t| t.get("lib"))
            .and_then(TomlValue::as_table);
        let lib_name = lib_table
            .and_then(|t| t.get("name"))
            .and_then(TomlValue::as_str)
            .map_or_else(|| pkg.name.replace('-', "_"), str::to_owned);
        let lib_path = lib_table
            .and_then(|t| t.get("path"))
            .and_then(TomlValue::as_str)
            .map_or_else(|| prefix("src/lib.rs"), prefix);
        let has_lib = root.join(&lib_path).is_file();

        let mut bin_paths = Vec::new();
        let main_rel = prefix("src/main.rs");
        if root.join(&main_rel).is_file() {
            bin_paths.push(main_rel);
        }
        if let Ok(entries) = fs::read_dir(root.join(prefix("src/bin"))) {
            for p in entries.flatten().map(|e| e.path()) {
                if p.is_file()
                    && p.extension().is_some_and(|s| s.eq_ignore_ascii_case("rs"))
                    && let Ok(r) = p.strip_prefix(root)
                {
                    bin_paths.push(normalize_rel_path(&r.to_string_lossy()));
                }
            }
        }
        bin_paths.extend(
            parsed
                .as_ref()
                .and_then(|t| t.get("bin"))
                .and_then(TomlValue::as_array)
                .into_iter()
                .flatten()
                .filter_map(|b| b.as_table()?.get("path")?.as_str())
                .map(&prefix)
                .filter(|rel| root.join(rel).is_file()),
        );
        bin_paths.sort();
        bin_paths.dedup();

        out.push(CrateTargetInfo {
            package: pkg.name.clone(),
            lib_name,
            dir: crate_dir,
            has_lib,
            bin_paths,
        });
    }
    out.sort_by(|a, b| a.package.cmp(&b.package));
    out
}

fn rustdoc_cache_dir(root: &Path) -> PathBuf {
    crate::verdict_cache::workspace_subdir(root, "rustdoc-cache")
}

fn resolve_target_dir(root: &Path, env_target_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = env_target_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir).join("ratchet-rustdoc");
    }
    crate::verdict_cache::workspace_subdir(root, "rustdoc-target")
}

fn rustc_version_stamp() -> String {
    let out = Command::new("rustc").arg("--version").output();
    out.ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

fn resolve_jobs(explicit: Option<usize>, env_jobs: Option<&str>) -> Option<usize> {
    explicit.or_else(|| {
        env_jobs
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
    })
}

fn hash_file_into(buf: &mut Vec<u8>, root: &Path, rel: &str) {
    if let Ok(bytes) = fs::read(root.join(rel)) {
        push_framed(buf, "file", rel.as_bytes());
        push_framed(buf, "sha", &sha256(&bytes));
    }
}

fn compute_crate_cone_hash(
    root: &Path,
    graph: &WorkspaceGraph,
    all_files: &[String],
    pkg_name: &str,
    rustc_ver: &str,
    mode_tag: &str,
) -> String {
    let mut buf = Vec::new();
    push_framed(&mut buf, "ver", RUSTDOC_CACHE_VERSION.as_bytes());
    push_framed(&mut buf, "rustc", rustc_ver.as_bytes());
    push_framed(&mut buf, "mode", mode_tag.as_bytes());
    push_framed(&mut buf, "pkg", pkg_name.as_bytes());
    hash_file_into(&mut buf, root, "Cargo.toml");
    hash_file_into(&mut buf, root, "Cargo.lock");

    let mut cone_pkgs: BTreeSet<String> = graph
        .transitive_dependencies(pkg_name)
        .into_iter()
        .collect();
    cone_pkgs.insert(pkg_name.to_owned());

    let mut cone_prefixes: Vec<String> = Vec::new();
    for pkg in cone_pkgs
        .iter()
        .filter_map(|name| graph.package_by_name(name))
    {
        hash_file_into(&mut buf, root, &pkg.manifest_path);
        let src_prefix = if pkg.root == "." {
            String::from("src/")
        } else {
            format!("{}/src/", pkg.root)
        };
        cone_prefixes.push(src_prefix);
    }
    for rel in all_files {
        if is_rs_file(rel) && cone_prefixes.iter().any(|p| rel.starts_with(p)) {
            hash_file_into(&mut buf, root, rel);
        }
    }
    encode_hex(&sha256(&buf))
}

fn run_batch_cargo_rustdoc(
    root: &Path,
    packages: &[&CrateTargetInfo],
    jobs: Option<usize>,
) -> Result<PathBuf, String> {
    let env_target = std::env::var("CARGO_TARGET_DIR").ok();
    let target_dir = resolve_target_dir(root, env_target.as_deref());
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root)
        .env("RUSTC_BOOTSTRAP", "1")
        .env("RUSTDOCFLAGS", RUSTDOC_FLAGS_JSON)
        .env("CARGO_TARGET_DIR", &target_dir)
        .args(["doc", "--no-deps", "--lib"]);
    if root.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    cmd.args(
        jobs.into_iter()
            .flat_map(|j| [String::from("-j"), j.to_string()]),
    );
    for pkg in packages {
        cmd.arg("-p").arg(&pkg.package);
    }
    match cmd.output() {
        Ok(output) if output.status.success() => Ok(target_dir.join("doc")),
        other => {
            let detail = other
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_owned())
                .unwrap_or_default();
            Err(format!("cargo doc rustdoc JSON failed:\n{detail}"))
        }
    }
}

fn id_to_key(val: &JsonValue) -> Option<String> {
    match val {
        JsonValue::Str(s) => Some(s.clone()),
        JsonValue::U64(n) => Some(n.to_string()),
        _ => None,
    }
}

fn span_file_and_line(span: Option<&JsonValue>, fallback_file: &str) -> (String, u32, u32) {
    let Some(s) = span else {
        return (fallback_file.to_owned(), 1, 1);
    };
    let file = s
        .get("filename")
        .and_then(JsonValue::as_str)
        .map_or_else(|| fallback_file.to_owned(), normalize_rel_path);
    let begin = s
        .get("begin")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(JsonValue::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(1);
    let end = s
        .get("end")
        .and_then(JsonValue::as_array)
        .and_then(|a| a.first())
        .and_then(JsonValue::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(begin);
    (file, begin, end)
}

fn read_source_lines<'a>(
    root: &Path,
    rel_file: &str,
    cache: &'a mut BTreeMap<String, Vec<String>>,
) -> &'a [String] {
    if !cache.contains_key(rel_file) {
        let lines = fs::read_to_string(root.join(rel_file))
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        cache.insert(rel_file.to_owned(), lines);
    }
    cache.get(rel_file).map_or(&[], Vec::as_slice)
}

fn snippet_lines(lines: &[String], start_line: u32, end_line: u32) -> String {
    let s = (start_line.max(1) as usize)
        .saturating_sub(1)
        .min(lines.len());
    let e = (end_line.max(start_line) as usize).min(lines.len());
    lines[s..e].join("\n")
}

fn line_bracket_counts(clean_line: &str) -> (usize, usize) {
    let mut opens = 0usize;
    let mut closes = 0usize;
    for tok in lex_source(SourceLang::Rust, clean_line) {
        if tok.kind == TokKind::OpenBracket {
            opens += 1;
        } else if tok.kind == TokKind::CloseBracket {
            closes += 1;
        }
    }
    (opens, closes)
}

fn collect_attached_struct_attrs(lines: &[String], struct_line: u32) -> (u32, String) {
    let struct_idx = (struct_line.max(1) as usize).saturating_sub(1);
    if struct_idx >= lines.len() {
        return (struct_line.max(1), String::new());
    }
    let prefix_src = lines[..=struct_idx].join("\n");
    let clean_src = strip_comments_preserving_lines(SourceLang::Rust, &prefix_src);
    let clean_lines: Vec<&str> = clean_src.split('\n').collect();
    let mut first_idx = struct_idx;
    let mut cur = struct_idx;
    let mut bracket_depth = 0usize;
    while cur > 0 {
        cur -= 1;
        let trimmed = clean_lines.get(cur).copied().unwrap_or("").trim();
        if bracket_depth > 0 {
            let (opens, closes) = line_bracket_counts(trimmed);
            bracket_depth = bracket_depth.saturating_add(closes).saturating_sub(opens);
            if bracket_depth == 0 {
                if trimmed.starts_with("#[") {
                    first_idx = cur;
                } else {
                    break;
                }
            }
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.ends_with(']') {
            let (opens, closes) = line_bracket_counts(trimmed);
            if trimmed.starts_with("#[") && opens == closes {
                first_idx = cur;
                continue;
            }
            if closes > opens {
                bracket_depth = closes - opens;
                continue;
            }
        }
        break;
    }
    let attr_start = u32::try_from(first_idx + 1).unwrap_or(1);
    (attr_start, lines[first_idx..=struct_idx].join("\n"))
}

fn attr_meta_matches(meta: &[Token<'_>], pred: fn(&[Token<'_>]) -> bool) -> bool {
    if pred(meta) {
        return true;
    }
    if meta
        .first()
        .is_some_and(|t| t.kind == TokKind::Ident && t.text == "cfg_attr")
        && meta.get(1).is_some_and(|t| t.kind == TokKind::OpenParen)
    {
        let close = skip_balanced(meta, 1, TokKind::OpenParen, TokKind::CloseParen);
        let args = inner_span(meta, 1, close, TokKind::CloseParen);
        let mut depth = 0usize;
        let mut seg_start = 0usize;
        let mut seen_cond = false;
        for (idx, tok) in args.iter().enumerate() {
            match tok.kind {
                TokKind::OpenParen | TokKind::OpenBracket | TokKind::OpenBrace => depth += 1,
                TokKind::CloseParen | TokKind::CloseBracket | TokKind::CloseBrace => {
                    depth = depth.saturating_sub(1);
                }
                TokKind::Comma if depth == 0 => {
                    if seen_cond && attr_meta_matches(&args[seg_start..idx], pred) {
                        return true;
                    }
                    seen_cond = true;
                    seg_start = idx + 1;
                }
                _ => {}
            }
        }
        if seen_cond && seg_start < args.len() && attr_meta_matches(&args[seg_start..], pred) {
            return true;
        }
    }
    false
}

fn outer_attrs_match(snippet: &str, pred: fn(&[Token<'_>]) -> bool) -> bool {
    let tokens = lex_source(SourceLang::Rust, snippet);
    let mut i = 0usize;
    while i + 1 < tokens.len() {
        if tokens[i].text == "#" && tokens[i + 1].kind == TokKind::OpenBracket {
            let close = skip_balanced(&tokens, i + 1, TokKind::OpenBracket, TokKind::CloseBracket);
            let meta = inner_span(&tokens, i + 1, close, TokKind::CloseBracket);
            if attr_meta_matches(meta, pred) {
                return true;
            }
            i = close;
            continue;
        }
        i += 1;
    }
    false
}

fn meta_is_serde_try_from(meta: &[Token<'_>]) -> bool {
    if !meta
        .first()
        .is_some_and(|t| t.kind == TokKind::Ident && t.text == "serde")
        || !meta.get(1).is_some_and(|t| t.kind == TokKind::OpenParen)
    {
        return false;
    }
    let close = skip_balanced(meta, 1, TokKind::OpenParen, TokKind::CloseParen);
    let args = inner_span(meta, 1, close, TokKind::CloseParen);
    args.windows(2).any(|w| {
        w[0].kind == TokKind::Ident
            && w[0].text == "try_from"
            && w[1].kind == TokKind::Op
            && w[1].text == "="
    })
}

fn meta_is_derive_deserialize(meta: &[Token<'_>]) -> bool {
    if !meta
        .first()
        .is_some_and(|t| t.kind == TokKind::Ident && t.text == "derive")
        || !meta.get(1).is_some_and(|t| t.kind == TokKind::OpenParen)
    {
        return false;
    }
    let close = skip_balanced(meta, 1, TokKind::OpenParen, TokKind::CloseParen);
    let args = inner_span(meta, 1, close, TokKind::CloseParen);
    args.split(|t| t.kind == TokKind::Comma).any(|part| {
        part.last()
            .is_some_and(|t| t.kind == TokKind::Ident && t.text == "Deserialize")
    })
}

fn contains_serde_try_from_attr(snippet: &str) -> bool {
    outer_attrs_match(snippet, meta_is_serde_try_from)
}

fn contains_derive_deserialize(snippet: &str) -> bool {
    outer_attrs_match(snippet, meta_is_derive_deserialize)
}

fn struct_public_fields(
    struct_inner: &JsonValue,
    index: &BTreeMap<String, &JsonValue>,
) -> Vec<String> {
    let mut pub_fields = Vec::new();
    let kind = struct_inner.get("kind");
    if let Some(fields) = kind
        .and_then(|k| k.get("plain"))
        .and_then(|p| p.get("fields"))
        .and_then(JsonValue::as_array)
    {
        pub_fields.extend(fields.iter().filter_map(|fid| {
            let key = id_to_key(fid)?;
            let field = index.get(&key)?;
            (field.get("visibility").and_then(JsonValue::as_str) == Some("public")).then(|| {
                field
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .unwrap_or(&key)
                    .to_owned()
            })
        }));
    } else if let Some(tuple_fields) = kind
        .and_then(|k| k.get("tuple"))
        .and_then(JsonValue::as_array)
    {
        pub_fields.extend(tuple_fields.iter().enumerate().filter_map(|(pos, fid)| {
            let key = id_to_key(fid)?;
            let field = index.get(&key)?;
            (field.get("visibility").and_then(JsonValue::as_str) == Some("public"))
                .then(|| format!("field_{pos}"))
        }));
    }
    pub_fields
}

fn struct_impl_summary<'a>(
    struct_inner: &JsonValue,
    index: &BTreeMap<String, &'a JsonValue>,
) -> (bool, Vec<&'a JsonValue>) {
    let mut has_validated_ctor = false;
    let mut deserialize_impls = Vec::new();
    for impl_id in struct_inner
        .get("impls")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
    {
        let Some(impl_item) = id_to_key(impl_id).and_then(|k| index.get(&k).copied()) else {
            continue;
        };
        let Some(impl_body) = impl_item.get("inner").and_then(|i| i.get("impl")) else {
            continue;
        };
        let trait_val = impl_body.get("trait");
        if matches!(trait_val, None | Some(JsonValue::Null)) {
            for mid in impl_body
                .get("items")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(mkey) = id_to_key(mid)
                    && let Some(method) = index.get(&mkey)
                    && method.get("visibility").and_then(JsonValue::as_str) == Some("public")
                    && matches!(
                        method.get("name").and_then(JsonValue::as_str),
                        Some("try_new" | "parse")
                    )
                {
                    has_validated_ctor = true;
                }
            }
            continue;
        }
        if !matches!(impl_body.get("blanket_impl"), None | Some(JsonValue::Null)) {
            continue;
        }
        let trait_path = trait_val
            .and_then(|t| {
                t.get("path")
                    .or_else(|| t.get("name"))
                    .and_then(JsonValue::as_str)
            })
            .unwrap_or("");
        if trait_path.rsplit("::").next() == Some("Deserialize") {
            deserialize_impls.push(impl_item);
        }
    }
    (has_validated_ctor, deserialize_impls)
}

fn is_derived_deserialize_impl(
    root: &Path,
    de_span: Option<&JsonValue>,
    struct_file: &str,
    attr_start_line: u32,
    struct_end: u32,
    attached_attrs: &str,
    lines_cache: &mut BTreeMap<String, Vec<String>>,
) -> bool {
    let Some(span) = de_span else {
        return true;
    };
    let (de_file, de_begin, de_end) = span_file_and_line(Some(span), struct_file);
    let lines = read_source_lines(root, &de_file, lines_cache);
    let excerpt = snippet_lines(lines, de_begin, de_end);
    if contains_derive_deserialize(&excerpt) {
        return true;
    }
    de_file == struct_file
        && de_begin <= struct_end
        && de_end >= attr_start_line
        && contains_derive_deserialize(attached_attrs)
}

#[allow(clippy::missing_errors_doc)]
pub fn analyze_encapsulation_json(
    root: &Path,
    crate_name: &str,
    crate_dir: &str,
    json_src: &str,
    validated_structs: &BTreeSet<String>,
    check_facades: bool,
) -> Result<Vec<RustdocViolation>, String> {
    let doc = parse_json(json_src)
        .map_err(|e| format!("failed to parse rustdoc JSON for '{crate_name}': {e}"))?;
    let Some(index_obj) = doc.get("index").and_then(JsonValue::as_object) else {
        return Err(format!(
            "rustdoc JSON for '{crate_name}' missing 'index' object"
        ));
    };
    let mut index: BTreeMap<String, &JsonValue> = BTreeMap::new();
    for (k, v) in index_obj {
        index.insert(k.clone(), v);
    }
    let root_key = doc.get("root").and_then(id_to_key).unwrap_or_default();
    let crate_id = index
        .get(&root_key)
        .and_then(|item| item.get("crate_id"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let lib_rel = if crate_dir.is_empty() {
        String::from("src/lib.rs")
    } else {
        format!("{crate_dir}/src/lib.rs")
    };

    let mut lines_cache: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut violations = Vec::new();

    for item in index.values() {
        if item.get("crate_id").and_then(JsonValue::as_u64) != Some(crate_id) {
            continue;
        }
        let Some(inner) = item.get("inner") else {
            continue;
        };
        let name = item.get("name").and_then(JsonValue::as_str).unwrap_or("");
        let (rel_file, line_no, end_line) = span_file_and_line(item.get("span"), &lib_rel);

        if check_facades && item.get("visibility").and_then(JsonValue::as_str) == Some("public") {
            if let Some(use_obj) = inner.get("use")
                && use_obj.get("is_glob").and_then(JsonValue::as_bool) == Some(true)
            {
                let source = use_obj
                    .get("source")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("*");
                violations.push(RustdocViolation {
                    rule: String::from("curated-facade-modules"),
                    file: rel_file.clone(),
                    line: line_no,
                    symbol: source.to_owned(),
                    crate_name: crate_name.to_owned(),
                    detail: format!(
                        "glob `pub use {source}::*` is forbidden in `{crate_name}`; list re-exports explicitly"
                    ),
                });
            } else if let Some(mod_obj) = inner.get("module")
                && mod_obj.get("is_crate").and_then(JsonValue::as_bool) != Some(true)
                && rel_file != lib_rel
            {
                violations.push(RustdocViolation {
                    rule: String::from("curated-facade-modules"),
                    file: rel_file.clone(),
                    line: line_no,
                    symbol: name.to_owned(),
                    crate_name: crate_name.to_owned(),
                    detail: format!(
                        "public module `{name}` in `{crate_name}` exposes internal file `{rel_file}` directly"
                    ),
                });
            }
        }

        let Some(struct_inner) = inner.get("struct") else {
            continue;
        };
        let (has_ctor, de_impls) = struct_impl_summary(struct_inner, &index);
        if !has_ctor && !validated_structs.contains(name) {
            continue;
        }
        let pub_fields = struct_public_fields(struct_inner, &index);
        if !pub_fields.is_empty() {
            violations.push(RustdocViolation {
                rule: String::from("encapsulated-constructors"),
                file: rel_file.clone(),
                line: line_no,
                symbol: name.to_owned(),
                crate_name: crate_name.to_owned(),
                detail: format!(
                    "struct `{name}` exposes public field(s) [{}] despite validated try_new/parse constructor",
                    pub_fields.join(", ")
                ),
            });
        }
        let lines = read_source_lines(root, &rel_file, &mut lines_cache);
        let (attr_start_line, attached_attrs) = collect_attached_struct_attrs(lines, line_no);
        for de_impl in de_impls {
            if !is_derived_deserialize_impl(
                root,
                de_impl.get("span"),
                &rel_file,
                attr_start_line,
                end_line,
                &attached_attrs,
                &mut lines_cache,
            ) {
                continue;
            }
            if contains_serde_try_from_attr(&attached_attrs) {
                continue;
            }
            violations.push(RustdocViolation {
                rule: String::from("encapsulated-constructors"),
                file: rel_file.clone(),
                line: line_no,
                symbol: name.to_owned(),
                crate_name: crate_name.to_owned(),
                detail: format!(
                    "struct `{name}` derives raw Deserialize bypassing try_new/parse validation"
                ),
            });
        }
    }

    sort_violations(&mut violations);
    Ok(violations)
}

fn sort_violations(violations: &mut [RustdocViolation]) {
    violations.sort_by(|a, b| {
        (&a.file, a.line, &a.symbol, &a.rule).cmp(&(&b.file, b.line, &b.symbol, &b.rule))
    });
}

fn read_cached_violations(cache_path: &Path) -> Option<Vec<RustdocViolation>> {
    let raw = fs::read_to_string(cache_path).ok()?;
    let doc = parse_json(&raw).ok()?;
    let arr = doc.get("violations").and_then(JsonValue::as_array)?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(violation_from_json(item)?);
    }
    Some(out)
}

fn write_cached_violations(cache_path: &Path, violations: &[RustdocViolation]) {
    let _ = cache_path.parent().map(fs::create_dir_all);
    let payload = JsonValue::Object(vec![(
        String::from("violations"),
        JsonValue::Array(violations.iter().map(violation_to_json).collect()),
    )])
    .to_json();
    let _ = atomic_write(cache_path, &payload);
}

fn analyze_doc_file_for_encap(
    root: &Path,
    doc_path: &Path,
    info: &CrateTargetInfo,
    validated: &BTreeSet<String>,
    check_facades: bool,
) -> Result<Vec<RustdocViolation>, String> {
    let raw = fs::read_to_string(doc_path)
        .map_err(|e| format!("missing rustdoc JSON {}: {e}", doc_path.display()))?;
    analyze_encapsulation_json(
        root,
        &info.package,
        &info.dir,
        &raw,
        validated,
        check_facades,
    )
}

struct EncapCollectCtx<'a> {
    root: &'a Path,
    doc_dir: &'a Path,
    graph: &'a WorkspaceGraph,
    all_files: &'a [String],
    rustc_ver: &'a str,
    mode_tag: &'a str,
    cache_dir: &'a Path,
    validated: &'a BTreeSet<String>,
    check_facades: bool,
    no_cache: bool,
}

fn collect_encap_from_doc_dir(
    ctx: &EncapCollectCtx<'_>,
    misses: &[(&CrateTargetInfo, PathBuf)],
) -> Result<Vec<RustdocViolation>, String> {
    let results: Vec<Result<Vec<RustdocViolation>, String>> = thread::scope(|scope| {
        let handles: Vec<_> = misses
            .iter()
            .map(|(info, cache_file)| {
                let doc_path = ctx.doc_dir.join(format!("{}.json", info.lib_name));
                let post_hash = compute_crate_cone_hash(
                    ctx.root,
                    ctx.graph,
                    ctx.all_files,
                    &info.package,
                    ctx.rustc_ver,
                    ctx.mode_tag,
                );
                let post_cache_file = ctx.cache_dir.join(format!("{post_hash}.json"));
                scope.spawn(move || {
                    let found = analyze_doc_file_for_encap(
                        ctx.root,
                        &doc_path,
                        info,
                        ctx.validated,
                        ctx.check_facades,
                    )?;
                    if !ctx.no_cache {
                        write_cached_violations(cache_file, &found);
                        write_cached_violations(&post_cache_file, &found);
                    }
                    Ok(found)
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut out = Vec::new();
    for res in results {
        out.extend(res?);
    }
    Ok(out)
}

#[must_use]
pub fn evaluate_rust_encapsulation(
    root: &Path,
    opts: &RustEncapsulationOptions,
) -> RustEncapsulationReport {
    let mut validated: BTreeSet<String> = opts.validated_structs.iter().cloned().collect();
    let mut wanted_crates = opts.crates.clone();
    let mut check_facades = opts.check_facades;
    if let Some(tbl) = read_quality_section(root, "rust_encapsulation") {
        if wanted_crates.is_empty() {
            wanted_crates = tbl
                .get("crates")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
        }
        validated.extend(
            tbl.get("validated_structs")
                .and_then(TomlValue::as_string_list)
                .into_iter()
                .flatten(),
        );
        check_facades = check_facades
            || tbl
                .get("check_facades")
                .and_then(TomlValue::as_bool)
                .unwrap_or(false);
    }

    if !opts.rustdoc_json_files.is_empty() {
        let mut all_viols = Vec::new();
        for path in &opts.rustdoc_json_files {
            let abs = if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            };
            let crate_name = abs
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("crate")
                .to_owned();
            let info = CrateTargetInfo {
                package: crate_name,
                lib_name: String::new(),
                dir: String::new(),
                has_lib: true,
                bin_paths: Vec::new(),
            };
            match analyze_doc_file_for_encap(root, &abs, &info, &validated, check_facades) {
                Ok(v) => all_viols.extend(v),
                Err(err) => return encap_error(0, 0, 0, err),
            }
        }
        return RustEncapsulationReport {
            ok: all_viols.is_empty(),
            crates_checked: opts.rustdoc_json_files.len(),
            cache_hits: 0,
            cache_misses: opts.rustdoc_json_files.len(),
            violations: all_viols,
            error: None,
        };
    }

    let all_files = list_workspace_files(root);
    let graph = WorkspaceGraph::discover_from_files(root, &all_files);
    let targets = discover_cargo_targets(root, &graph);
    let selected: Vec<CrateTargetInfo> = if wanted_crates.is_empty() {
        targets.into_iter().filter(|t| t.has_lib).collect()
    } else {
        let wanted_set: BTreeSet<&str> = wanted_crates.iter().map(String::as_str).collect();
        targets
            .into_iter()
            .filter(|t| wanted_set.contains(t.package.as_str()) && t.has_lib)
            .collect()
    };
    if selected.is_empty() {
        return encap_error(
            0,
            0,
            0,
            String::from("no Rust library crates found to check for encapsulation"),
        );
    }

    let rustc_ver = rustc_version_stamp();
    let mode_tag = format!(
        "encap:facades={check_facades}:val={}",
        validated.iter().cloned().collect::<Vec<_>>().join(",")
    );
    let cache_dir = rustdoc_cache_dir(root);

    let mut violations = Vec::new();
    let mut cache_hits = 0usize;
    let mut misses: Vec<(&CrateTargetInfo, PathBuf)> = Vec::new();
    for info in &selected {
        let hash = compute_crate_cone_hash(
            root,
            &graph,
            &all_files,
            &info.package,
            &rustc_ver,
            &mode_tag,
        );
        let cache_file = cache_dir.join(format!("{hash}.json"));
        if !opts.no_cache
            && let Some(cached) = read_cached_violations(&cache_file)
        {
            cache_hits += 1;
            violations.extend(cached);
        } else {
            misses.push((info, cache_file));
        }
    }

    let cache_misses = misses.len();
    if !misses.is_empty() {
        let miss_infos: Vec<&CrateTargetInfo> = misses.iter().map(|(i, _)| *i).collect();
        let env_jobs = std::env::var("CARGO_BUILD_JOBS").ok();
        let batch_res = run_batch_cargo_rustdoc(
            root,
            &miss_infos,
            resolve_jobs(opts.jobs, env_jobs.as_deref()),
        )
        .and_then(|doc_dir| {
            let collect_ctx = EncapCollectCtx {
                root,
                doc_dir: &doc_dir,
                graph: &graph,
                all_files: &all_files,
                rustc_ver: &rustc_ver,
                mode_tag: &mode_tag,
                cache_dir: &cache_dir,
                validated: &validated,
                check_facades,
                no_cache: opts.no_cache,
            };
            collect_encap_from_doc_dir(&collect_ctx, &misses)
        });
        match batch_res {
            Ok(v) => violations.extend(v),
            Err(err) => return encap_error(selected.len(), cache_hits, cache_misses, err),
        }
    }

    sort_violations(&mut violations);
    RustEncapsulationReport {
        ok: violations.is_empty(),
        crates_checked: selected.len(),
        cache_hits,
        cache_misses,
        violations,
        error: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PubFnItem {
    pub crate_name: String,
    pub name: String,
    pub file: String,
    pub line: u32,
}

#[allow(clippy::missing_errors_doc)]
pub fn extract_pub_fns_from_rustdoc_json(
    crate_name: &str,
    crate_dir: &str,
    json_src: &str,
) -> Result<Vec<PubFnItem>, String> {
    let doc = parse_json(json_src)
        .map_err(|e| format!("failed to parse rustdoc JSON for '{crate_name}': {e}"))?;
    let Some(index_obj) = doc.get("index").and_then(JsonValue::as_object) else {
        return Err(format!(
            "rustdoc JSON for '{crate_name}' missing 'index' object"
        ));
    };
    let mut index: BTreeMap<String, &JsonValue> = BTreeMap::new();
    for (k, v) in index_obj {
        index.insert(k.clone(), v);
    }
    let root_key = doc.get("root").and_then(id_to_key).unwrap_or_default();
    let crate_id = index
        .get(&root_key)
        .and_then(|item| item.get("crate_id"))
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    let lib_rel = if crate_dir.is_empty() {
        String::from("src/lib.rs")
    } else {
        format!("{crate_dir}/src/lib.rs")
    };

    let mut trait_impl_method_ids: BTreeSet<String> = BTreeSet::new();
    for item in index.values() {
        if let Some(impl_body) = item.get("inner").and_then(|i| i.get("impl"))
            && !matches!(impl_body.get("trait"), None | Some(JsonValue::Null))
            && let Some(items) = impl_body.get("items").and_then(JsonValue::as_array)
        {
            trait_impl_method_ids.extend(items.iter().filter_map(id_to_key));
        }
    }

    let mut fns = Vec::new();
    for (id_key, item) in &index {
        if item.get("crate_id").and_then(JsonValue::as_u64) != Some(crate_id)
            || trait_impl_method_ids.contains(id_key)
            || item.get("visibility").and_then(JsonValue::as_str) != Some("public")
            || item.get("inner").and_then(|i| i.get("function")).is_none()
        {
            continue;
        }
        if let Some(name) = item.get("name").and_then(JsonValue::as_str)
            && name != "main"
        {
            let (file, line, _) = span_file_and_line(item.get("span"), &lib_rel);
            fns.push(PubFnItem {
                crate_name: crate_name.to_owned(),
                name: name.to_owned(),
                file,
                line,
            });
        }
    }
    fns.sort_by(|a, b| (&a.file, a.line, &a.name).cmp(&(&b.file, b.line, &b.name)));
    Ok(fns)
}

fn load_pub_fns_from_doc_file(
    doc_path: &Path,
    crate_name: &str,
    crate_dir: &str,
) -> Result<Vec<PubFnItem>, String> {
    let raw = fs::read_to_string(doc_path)
        .map_err(|e| format!("missing rustdoc JSON {}: {e}", doc_path.display()))?;
    extract_pub_fns_from_rustdoc_json(crate_name, crate_dir, &raw)
}

struct ReachCollectCtx<'a> {
    root: &'a Path,
    doc_dir: &'a Path,
    graph: &'a WorkspaceGraph,
    all_files: &'a [String],
    rustc_ver: &'a str,
    cache_dir: &'a Path,
    no_cache: bool,
}

fn collect_reach_from_doc_dir(
    ctx: &ReachCollectCtx<'_>,
    misses: &[(&CrateTargetInfo, PathBuf)],
) -> Result<Vec<PubFnItem>, String> {
    let mut out = Vec::new();
    for (info, cache_file) in misses {
        let doc_path = ctx.doc_dir.join(format!("{}.json", info.lib_name));
        let items = load_pub_fns_from_doc_file(&doc_path, &info.package, &info.dir)?;
        if !ctx.no_cache {
            let arr: Vec<JsonValue> = items
                .iter()
                .map(|it| {
                    JsonValue::Object(vec![
                        (
                            String::from("crate_name"),
                            JsonValue::Str(it.crate_name.clone()),
                        ),
                        (String::from("name"), JsonValue::Str(it.name.clone())),
                        (String::from("file"), JsonValue::Str(it.file.clone())),
                        (String::from("line"), JsonValue::U64(u64::from(it.line))),
                    ])
                })
                .collect();
            let _ = cache_file.parent().map(fs::create_dir_all);
            let payload =
                JsonValue::Object(vec![(String::from("pub_fns"), JsonValue::Array(arr))]).to_json();
            let _ = atomic_write(cache_file, &payload);
            let post_hash = compute_crate_cone_hash(
                ctx.root,
                ctx.graph,
                ctx.all_files,
                &info.package,
                ctx.rustc_ver,
                "reachability-pub-fns",
            );
            let post_file = ctx.cache_dir.join(format!("{post_hash}.json"));
            let _ = atomic_write(&post_file, &payload);
        }
        out.extend(items);
    }
    Ok(out)
}

fn extract_serde_attr_refs(
    tokens: &[Token<'_>],
    open_bracket: usize,
    root_refs: &mut BTreeSet<String>,
) {
    let close = skip_balanced(
        tokens,
        open_bracket,
        TokKind::OpenBracket,
        TokKind::CloseBracket,
    );
    let inner = inner_span(tokens, open_bracket, close, TokKind::CloseBracket);
    if inner.first().is_none_or(|t| t.text != "serde") {
        return;
    }
    let mut k = 0usize;
    while k + 2 < inner.len() {
        if matches!(
            inner[k].text,
            "default" | "deserialize_with" | "serialize_with" | "with"
        ) && inner[k + 1].text == "="
            && inner[k + 2].kind == TokKind::Literal
            && inner[k + 2].text.starts_with('"')
        {
            let trimmed = inner[k + 2].text.trim_matches('"');
            let sym = trimmed.rsplit("::").next().unwrap_or(trimmed).trim();
            if !sym.is_empty() {
                root_refs.insert(sym.to_owned());
            }
            k += 3;
            continue;
        }
        k += 1;
    }
}

fn is_codec_trait_impl(tokens: &[Token<'_>], impl_idx: usize) -> Option<usize> {
    let mut j = impl_idx + 1;
    let mut saw_codec = false;
    while j < tokens.len() && tokens[j].kind != TokKind::OpenBrace {
        if tokens[j].kind == TokKind::Semi {
            return None;
        }
        if matches!(
            tokens[j].text,
            "Serialize" | "Deserialize" | "Encode" | "Decode"
        ) {
            saw_codec = true;
        }
        if tokens[j].text == "for" && saw_codec {
            while j < tokens.len() && tokens[j].kind != TokKind::OpenBrace {
                j += 1;
            }
            return (j < tokens.len()).then_some(j);
        }
        j += 1;
    }
    None
}

fn collect_rust_call_graph_from_src(
    src: &str,
    is_entry_root: bool,
    root_refs: &mut BTreeSet<String>,
    fn_callees: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let raw_tokens = lex_source(SourceLang::Rust, src);
    let tokens = strip_rust_cfg_test_tokens(&raw_tokens);
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].kind == TokKind::OpenBracket && i > 0 && tokens[i - 1].text == "#" {
            extract_serde_attr_refs(&tokens, i, root_refs);
            i = skip_balanced(&tokens, i, TokKind::OpenBracket, TokKind::CloseBracket);
            continue;
        }
        if tokens[i].kind == TokKind::Ident
            && tokens[i].text == "impl"
            && let Some(open) = is_codec_trait_impl(&tokens, i)
        {
            let close = skip_balanced(&tokens, open, TokKind::OpenBrace, TokKind::CloseBrace);
            for tok in inner_span(&tokens, open, close, TokKind::CloseBrace) {
                if tok.kind == TokKind::Ident {
                    root_refs.insert(tok.text.to_owned());
                }
            }
            i = close;
            continue;
        }
        if tokens[i].kind == TokKind::Ident
            && tokens[i].text == "fn"
            && let Some(name_tok) = tokens.get(i + 1)
            && name_tok.kind == TokKind::Ident
        {
            let fn_name = name_tok.text.to_owned();
            let mut j = i + 2;
            while j < tokens.len()
                && tokens[j].kind != TokKind::OpenBrace
                && tokens[j].kind != TokKind::Semi
            {
                j += 1;
            }
            if j < tokens.len() && tokens[j].kind == TokKind::OpenBrace {
                let close = skip_balanced(&tokens, j, TokKind::OpenBrace, TokKind::CloseBrace);
                let mut body_refs = BTreeSet::new();
                for tok in inner_span(&tokens, j, close, TokKind::CloseBrace) {
                    if tok.kind == TokKind::Ident && tok.text != fn_name {
                        body_refs.insert(tok.text.to_owned());
                    }
                }
                if is_entry_root {
                    root_refs.insert(fn_name.clone());
                    root_refs.extend(body_refs.iter().cloned());
                }
                fn_callees.entry(fn_name).or_default().extend(body_refs);
                i = close;
                continue;
            }
        }
        if tokens[i].kind == TokKind::Ident
            && tokens[i].text == "macro_rules"
            && tokens.get(i + 1).is_some_and(|t| t.text == "!")
            && let Some(open_pos) =
                (i + 2..tokens.len()).find(|&k| tokens[k].kind == TokKind::OpenBrace)
        {
            i = skip_balanced(&tokens, open_pos, TokKind::OpenBrace, TokKind::CloseBrace);
            continue;
        }
        if tokens[i].kind == TokKind::Ident
            && tokens.get(i + 1).is_some_and(|t| t.text == "!")
            && let Some(open) = tokens.get(i + 2)
            && let Some(close_kind) = match open.kind {
                TokKind::OpenParen => Some(TokKind::CloseParen),
                TokKind::OpenBrace => Some(TokKind::CloseBrace),
                TokKind::OpenBracket => Some(TokKind::CloseBracket),
                _ => None,
            }
        {
            let close = skip_balanced(&tokens, i + 2, open.kind, close_kind);
            for tok in inner_span(&tokens, i + 2, close, close_kind) {
                if tok.kind == TokKind::Ident {
                    root_refs.insert(tok.text.to_owned());
                }
            }
            i = close;
            continue;
        }
        if is_entry_root && tokens[i].kind == TokKind::Ident {
            root_refs.insert(tokens[i].text.to_owned());
        }
        i += 1;
    }
}

fn propagate_reachable_symbols(
    root_refs: &BTreeSet<String>,
    fn_callees: &BTreeMap<String, BTreeSet<String>>,
) -> BTreeSet<String> {
    let mut reachable = root_refs.clone();
    let mut queue: VecDeque<String> = root_refs.iter().cloned().collect();
    while let Some(sym) = queue.pop_front() {
        if let Some(callees) = fn_callees.get(&sym) {
            for next in callees {
                if reachable.insert(next.clone()) {
                    queue.push_back(next.clone());
                }
            }
        }
    }
    reachable
}

fn pub_fn_from_json(item: &JsonValue) -> Option<PubFnItem> {
    Some(PubFnItem {
        crate_name: item.get("crate_name")?.as_str()?.to_owned(),
        name: item.get("name")?.as_str()?.to_owned(),
        file: item.get("file")?.as_str()?.to_owned(),
        line: u32::try_from(item.get("line")?.as_u64()?).unwrap_or(1),
    })
}

fn is_entry_or_facade_file(
    rel: &str,
    targets: &[CrateTargetInfo],
    entry_crates: &BTreeSet<String>,
    facades: &[String],
) -> bool {
    if rel.ends_with("/src/main.rs")
        || rel == "src/main.rs"
        || rel.contains("/src/bin/")
        || rel.starts_with("src/bin/")
    {
        return true;
    }
    for t in targets {
        if t.bin_paths.iter().any(|b| b == rel) {
            return true;
        }
        if entry_crates.contains(&t.package) || facades.iter().any(|f| f == &t.package) {
            let prefix = if t.dir.is_empty() {
                String::from("src/")
            } else {
                format!("{}/src/", t.dir)
            };
            if rel.starts_with(&prefix) {
                return true;
            }
        }
    }
    facades
        .iter()
        .any(|f| rel == f || rel.starts_with(&format!("{f}/")))
}

fn matches_allow_list(item: &PubFnItem, allow: &[String]) -> bool {
    let qualified = format!("{}::{}", item.crate_name, item.name);
    allow
        .iter()
        .any(|pat| pat == &item.name || pat == &qualified)
}

#[must_use]
pub fn evaluate_reachability(root: &Path, opts: &ReachabilityOptions) -> ReachabilityReport {
    let mut wanted_crates = opts.crates.clone();
    let mut entry_crates: BTreeSet<String> = opts.entry_crates.iter().cloned().collect();
    let mut facades = opts.facades.clone();
    let mut allow = opts.allow.clone();

    if let Some(tbl) = read_quality_section(root, "reachability") {
        if wanted_crates.is_empty() {
            wanted_crates = tbl
                .get("crates")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
        }
        if entry_crates.is_empty() {
            entry_crates.extend(
                tbl.get("entry_crates")
                    .and_then(TomlValue::as_string_list)
                    .into_iter()
                    .flatten(),
            );
        }
        if facades.is_empty() {
            facades = tbl
                .get("facades")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
        }
        allow.extend(
            tbl.get("allow")
                .and_then(TomlValue::as_string_list)
                .into_iter()
                .flatten(),
        );
    }

    let all_files = list_workspace_files(root);
    let graph = WorkspaceGraph::discover_from_files(root, &all_files);
    let targets = discover_cargo_targets(root, &graph);

    let mut pub_fns = Vec::new();
    let crates_checked;
    let mut cache_hits = 0usize;
    let cache_misses;

    if opts.rustdoc_json_files.is_empty() {
        let selected: Vec<CrateTargetInfo> = if wanted_crates.is_empty() {
            targets
                .iter()
                .filter(|t| t.has_lib && !entry_crates.contains(&t.package))
                .cloned()
                .collect()
        } else {
            let wanted_set: BTreeSet<&str> = wanted_crates.iter().map(String::as_str).collect();
            targets
                .iter()
                .filter(|t| wanted_set.contains(t.package.as_str()) && t.has_lib)
                .cloned()
                .collect()
        };
        if selected.is_empty() {
            return reach_error(
                0,
                0,
                0,
                String::from("no Rust library crates found to check for reachability"),
            );
        }
        crates_checked = selected.len();
        let rustc_ver = rustc_version_stamp();
        let cache_dir = rustdoc_cache_dir(root);
        let mut misses: Vec<(&CrateTargetInfo, PathBuf)> = Vec::new();
        for info in &selected {
            let hash = compute_crate_cone_hash(
                root,
                &graph,
                &all_files,
                &info.package,
                &rustc_ver,
                "reachability-pub-fns",
            );
            let cache_file = cache_dir.join(format!("{hash}.json"));
            if !opts.no_cache
                && let Ok(raw) = fs::read_to_string(&cache_file)
                && let Ok(doc) = parse_json(&raw)
                && let Some(arr) = doc.get("pub_fns").and_then(JsonValue::as_array)
            {
                cache_hits += 1;
                pub_fns.extend(arr.iter().filter_map(pub_fn_from_json));
            } else {
                misses.push((info, cache_file));
            }
        }
        cache_misses = misses.len();
        if !misses.is_empty() {
            let miss_infos: Vec<&CrateTargetInfo> = misses.iter().map(|(i, _)| *i).collect();
            let env_jobs = std::env::var("CARGO_BUILD_JOBS").ok();
            let batch_res = run_batch_cargo_rustdoc(
                root,
                &miss_infos,
                resolve_jobs(opts.jobs, env_jobs.as_deref()),
            )
            .and_then(|doc_dir| {
                let reach_ctx = ReachCollectCtx {
                    root,
                    doc_dir: &doc_dir,
                    graph: &graph,
                    all_files: &all_files,
                    rustc_ver: &rustc_ver,
                    cache_dir: &cache_dir,
                    no_cache: opts.no_cache,
                };
                collect_reach_from_doc_dir(&reach_ctx, &misses)
            });
            match batch_res {
                Ok(items) => pub_fns.extend(items),
                Err(err) => return reach_error(crates_checked, cache_hits, cache_misses, err),
            }
        }
    } else {
        crates_checked = opts.rustdoc_json_files.len();
        cache_misses = crates_checked;
        for path in &opts.rustdoc_json_files {
            let abs = if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            };
            let crate_name = abs
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("crate")
                .to_owned();
            match load_pub_fns_from_doc_file(&abs, &crate_name, "") {
                Ok(items) => pub_fns.extend(items),
                Err(err) => return reach_error(0, 0, 0, err),
            }
        }
    }

    let test_globs = load_configured_test_globs(root);
    let mut root_refs = BTreeSet::new();
    let mut fn_callees: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for rel in &all_files {
        if !is_rs_file(rel) || is_product_exempt_test_path(rel, &test_globs) {
            continue;
        }
        let src = fs::read_to_string(root.join(rel)).unwrap_or_default();
        let is_root = is_entry_or_facade_file(rel, &targets, &entry_crates, &facades);
        collect_rust_call_graph_from_src(&src, is_root, &mut root_refs, &mut fn_callees);
    }
    let reachable = propagate_reachable_symbols(&root_refs, &fn_callees);

    let mut violations = Vec::new();
    for item in &pub_fns {
        if matches_allow_list(item, &allow) || reachable.contains(&item.name) {
            continue;
        }
        violations.push(RustdocViolation {
            rule: String::from("pub-fn-reachability"),
            file: item.file.clone(),
            line: item.line,
            symbol: item.name.clone(),
            crate_name: item.crate_name.clone(),
            detail: format!(
                "pub fn `{}` in crate `{}` is unreachable from any non-test binary, HTTP route, CLI command, or declared public facade",
                item.name, item.crate_name
            ),
        });
    }

    ReachabilityReport {
        ok: violations.is_empty(),
        crates_checked,
        pub_fns_checked: pub_fns.len(),
        cache_hits,
        cache_misses,
        violations,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::json::JsonValue;

    use super::{
        CrateTargetInfo, ReachabilityOptions, RustEncapsulationOptions, analyze_encapsulation_json,
        collect_attached_struct_attrs, collect_rust_call_graph_from_src,
        contains_derive_deserialize, contains_serde_try_from_attr, discover_cargo_targets,
        evaluate_reachability, evaluate_rust_encapsulation, extract_pub_fns_from_rustdoc_json,
        id_to_key, is_derived_deserialize_impl, is_entry_or_facade_file, read_cached_violations,
        resolve_jobs, resolve_target_dir, rustdoc_cache_dir, write_cached_violations,
    };

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "rq-rustdoc-{tag}-{}-{stamp}-{id}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_rel(root: &Path, rel: &str, content: &str) {
        let p = root.join(rel);
        let _ = p.parent().map(fs::create_dir_all);
        let _ = fs::write(p, content);
    }

    fn sample_encap_json() -> &'static str {
        r#"{
  "root": 0,
  "index": {
    "0": {"id": 0, "crate_id": 0, "name": "demo", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [1, 1], "end": [1, 1]}, "inner": {"module": {"is_crate": true, "items": []}}},
    "1": {"id": 1, "crate_id": 0, "name": "BadStruct", "visibility": "public", "span": {"filename": "src/model.rs", "begin": [2, 1], "end": [4, 1]}, "inner": {"struct": {"kind": {"plain": {"fields": [2]}}, "impls": [3, 4, 999, 16, 17]}}},
    "2": {"id": 2, "crate_id": 0, "name": "amount", "visibility": "public", "inner": {"struct_field": {}}},
    "3": {"id": 3, "crate_id": 0, "inner": {"impl": {"trait": null, "items": [5, 23]}}},
    "4": {"id": 4, "crate_id": 0, "span": {"filename": "src/model.rs", "begin": [1, 1], "end": [1, 30]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}},
    "5": {"id": 5, "crate_id": 0, "name": "try_new", "visibility": "public", "inner": {"function": {}}},
    "23": {"id": 23, "crate_id": 0, "name": "helper", "visibility": "public", "inner": {"function": {}}},
    "6": {"id": 6, "crate_id": 0, "name": "SafeStruct", "visibility": "public", "span": {"filename": "src/safe.rs", "begin": [3, 1], "end": [5, 1]}, "inner": {"struct": {"kind": {"tuple": [7]}, "impls": [8, 9, 18, 21]}}},
    "7": {"id": 7, "crate_id": 0, "visibility": "default", "inner": {"struct_field": {}}},
    "8": {"id": 8, "crate_id": 0, "inner": {"impl": {"trait": null, "items": [10]}}},
    "9": {"id": 9, "crate_id": 0, "span": {"filename": "src/safe.rs", "begin": [1, 1], "end": [1, 30]}, "inner": {"impl": {"trait": {"name": "Deserialize"}, "blanket_impl": null, "items": []}}},
    "10": {"id": 10, "crate_id": 0, "name": "parse", "visibility": "public", "inner": {"function": {}}},
    "11": {"id": 11, "crate_id": 0, "name": "BadTuple", "visibility": "public", "span": {"filename": "src/model.rs", "begin": [6, 1], "end": [6, 30]}, "inner": {"struct": {"kind": {"tuple": [12]}, "impls": []}}},
    "12": {"id": 12, "crate_id": 0, "visibility": "public", "inner": {"struct_field": {}}},
    "13": {"id": 13, "crate_id": 0, "name": "glob", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [2, 1], "end": [2, 20]}, "inner": {"use": {"is_glob": true, "source": "inner"}}},
    "14": {"id": 14, "crate_id": 0, "name": "internal", "visibility": "public", "span": {"filename": "src/internal.rs", "begin": [1, 1], "end": [1, 10]}, "inner": {"module": {"is_crate": false, "items": []}}},
    "15": {"id": 15, "crate_id": 1, "name": "Foreign", "visibility": "public", "inner": {"struct": {"kind": {"plain": {"fields": []}}, "impls": []}}},
    "16": {"id": 16, "crate_id": 0, "inner": {"function": {}}},
    "17": {"id": 17, "crate_id": 0, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": "T", "items": []}}},
    "18": {"id": 18, "crate_id": 0, "span": {"filename": "src/manual_de.rs", "begin": [20, 1], "end": [25, 1]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}},
    "19": {"id": 19, "crate_id": 0, "name": "NoInner"},
    "20": {"id": 20, "crate_id": 0, "name": "PlainDto", "visibility": "public", "span": {"filename": "src/model.rs", "begin": [7, 1], "end": [7, 25]}, "inner": {"struct": {"kind": {"plain": {"fields": []}}, "impls": []}}},
    "21": {"id": 21, "crate_id": 0, "span": {"filename": "src/safe.rs", "begin": [3, 1], "end": [4, 1]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}},
    "22": {"id": 22, "crate_id": 0, "name": "UnitMarker", "visibility": "public", "span": {"filename": "src/safe.rs", "begin": [6, 1], "end": [6, 20]}, "inner": {"struct": {"kind": "unit", "impls": [8]}}}
  }
}"#
    }

    #[test]
    fn encapsulation_analyzer_catches_pub_fields_raw_deserialize_and_facades() {
        let dir = temp_dir("encap");
        write_rel(
            &dir,
            "src/model.rs",
            "#[derive(Deserialize)]\npub struct BadStruct {\n    pub amount: i64,\n}\n\npub struct BadTuple(pub i64);\n",
        );
        write_rel(
            &dir,
            "src/safe.rs",
            "#[derive(Deserialize)]\n#[serde(rename_all = \"camelCase\")]\n#[serde(try_from = \"i64\")]\npub struct SafeStruct(i64);\n",
        );
        write_rel(
            &dir,
            "src/manual_de.rs",
            "impl Deserialize for SafeStruct {}\n",
        );

        let mut extra = BTreeSet::new();
        extra.insert(String::from("BadTuple"));
        let viols = analyze_encapsulation_json(
            &dir,
            "demo",
            "crates/demo",
            sample_encap_json(),
            &extra,
            true,
        )
        .unwrap_or_default();
        assert_eq!(viols.len(), 5);
        assert!(
            viols
                .iter()
                .any(|v| v.symbol == "BadStruct" && v.detail.contains("public field"))
        );
        assert!(
            viols
                .iter()
                .any(|v| v.symbol == "BadStruct" && v.detail.contains("raw Deserialize"))
        );
        assert!(
            viols
                .iter()
                .any(|v| v.symbol == "BadTuple" && v.detail.contains("field_0"))
        );
        assert!(
            viols
                .iter()
                .any(|v| v.rule == "curated-facade-modules" && v.detail.contains("glob"))
        );
        assert!(
            viols
                .iter()
                .any(|v| v.rule == "curated-facade-modules" && v.symbol == "internal")
        );

        assert!(is_derived_deserialize_impl(
            &dir,
            None,
            "src/model.rs",
            1,
            2,
            "",
            &mut std::collections::BTreeMap::new()
        ));
        let macro_span = super::parse_json(
            r#"{"filename": "src/manual_de.rs", "begin": [1, 1], "end": [1, 20]}"#,
        )
        .ok();
        assert!(!is_derived_deserialize_impl(
            &dir,
            macro_span.as_ref(),
            "src/manual_de.rs",
            1,
            2,
            "validated_string_newtype!(Code);",
            &mut std::collections::BTreeMap::new()
        ));
        assert!(!contains_serde_try_from_attr("#[serde(unclosed"));
        assert!(!contains_derive_deserialize("#[derive(Debug)]"));
        assert!(!contains_derive_deserialize(
            "#[cfg_attr(feature = \"serde\")]"
        ));
        assert!(contains_derive_deserialize(
            "#[cfg_attr(all(feature = \"serde\", not(test)), derive(Debug), derive(serde::Deserialize))]"
        ));
        assert!(contains_derive_deserialize(
            "#[cfg_attr(feature = \"serde\", derive(Deserialize), serde(rename_all = \"camelCase\"))]"
        ));
        assert!(contains_serde_try_from_attr(
            "#[cfg_attr(feature = \"serde\", serde(try_from = \"Raw\"))]"
        ));
        assert_eq!(collect_attached_struct_attrs(&[], 5), (5, String::new()));
        let non_attr_lines: Vec<String> = ["foo![", "    1", "]", "pub struct AfterMacro;"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            collect_attached_struct_attrs(&non_attr_lines, 4),
            (4, String::from("pub struct AfterMacro;"))
        );
        let inner_attr_lines: Vec<String> = ["#![allow(dead_code)]", "pub struct AfterInner;"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(
            collect_attached_struct_attrs(&inner_attr_lines, 2),
            (2, String::from("pub struct AfterInner;"))
        );
        assert_eq!(
            id_to_key(&JsonValue::Str(String::from("k"))),
            Some(String::from("k"))
        );
        assert_eq!(id_to_key(&JsonValue::Null), None);
        assert_eq!(resolve_jobs(None, Some("4")), Some(4));
        assert_eq!(
            resolve_target_dir(&dir, Some("/tmp/t")),
            PathBuf::from("/tmp/t/ratchet-rustdoc")
        );

        let cache_file = dir.join("cache/entry.json");
        write_cached_violations(&cache_file, &viols);
        assert_eq!(read_cached_violations(&cache_file), Some(viols));

        assert!(analyze_encapsulation_json(&dir, "demo", "", "{", &extra, false).is_err());
        assert!(analyze_encapsulation_json(&dir, "demo", "", "{}", &extra, false).is_err());

        write_rel(&dir, "demo.json", sample_encap_json());
        let rep = evaluate_rust_encapsulation(
            &dir,
            &RustEncapsulationOptions {
                validated_structs: vec![String::from("BadTuple")],
                check_facades: true,
                rustdoc_json_files: vec![PathBuf::from("demo.json")],
                ..RustEncapsulationOptions::default()
            },
        );
        assert!(!rep.ok);
        assert!(rep.format_text().contains("rust-encapsulation: red"));
        assert!(rep.to_json().contains("\"ok\":false"));

        let missing_json = evaluate_rust_encapsulation(
            &dir,
            &RustEncapsulationOptions {
                rustdoc_json_files: vec![PathBuf::from("nope.json")],
                ..RustEncapsulationOptions::default()
            },
        );
        assert!(!missing_json.ok);
        assert!(missing_json.format_text().contains("missing rustdoc JSON"));

        let bad_json = evaluate_rust_encapsulation(
            &dir,
            &RustEncapsulationOptions {
                rustdoc_json_files: vec![dir.join("src/model.rs")],
                ..RustEncapsulationOptions::default()
            },
        );
        assert!(!bad_json.ok);

        let no_crates = evaluate_rust_encapsulation(&dir, &RustEncapsulationOptions::default());
        assert!(!no_crates.ok);
        assert!(no_crates.format_text().contains("no Rust library crates"));
        assert!(no_crates.to_json().contains("no Rust library crates"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reachability_traces_calls_from_main_and_flags_orphan_pub_fns() {
        let dir = temp_dir("reach");
        write_rel(
            &dir,
            "src/lib.rs",
            "trait T { fn decl_only(); }\nconst TOP: i32 = 1;\npub fn live_entry() { live_helper(); }\npub fn live_helper() {}\npub fn dead_orphan() {}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    fn t() { dead_orphan(); }\n}\n",
        );
        write_rel(
            &dir,
            "src/main.rs",
            "const BOOT: i32 = 1;\nfn main() { demo::live_entry(); }\n",
        );
        let rustdoc = r#"{
  "root": 0,
  "index": {
    "0": {"id": 0, "crate_id": 0, "name": "demo", "inner": {"module": {"is_crate": true}}},
    "1": {"id": 1, "crate_id": 0, "name": "live_entry", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [1, 1], "end": [1, 30]}, "inner": {"function": {}}},
    "2": {"id": 2, "crate_id": 0, "name": "live_helper", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [2, 1], "end": [2, 20]}, "inner": {"function": {}}},
    "3": {"id": 3, "crate_id": 0, "name": "dead_orphan", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [3, 1], "end": [3, 20]}, "inner": {"function": {}}},
    "4": {"id": 4, "crate_id": 0, "name": "fmt", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [4, 1], "end": [4, 10]}, "inner": {"function": {}}},
    "5": {"id": 5, "crate_id": 0, "inner": {"impl": {"trait": {"path": "Display"}, "items": [4]}}},
    "6": {"id": 6, "crate_id": 0, "name": "main", "visibility": "public", "inner": {"function": {}}}
  }
}"#;
        write_rel(&dir, "demo.json", rustdoc);

        let fns =
            extract_pub_fns_from_rustdoc_json("demo", "crates/demo", rustdoc).unwrap_or_default();
        assert_eq!(fns.len(), 3);
        assert!(extract_pub_fns_from_rustdoc_json("demo", "", "{").is_err());
        assert!(extract_pub_fns_from_rustdoc_json("demo", "", "{}").is_err());

        let targets = vec![
            CrateTargetInfo {
                package: String::from("app"),
                lib_name: String::from("app"),
                dir: String::from("crates/app"),
                has_lib: true,
                bin_paths: vec![String::from("crates/app/src/custom.rs")],
            },
            CrateTargetInfo {
                package: String::from("rootpkg"),
                lib_name: String::from("rootpkg"),
                dir: String::new(),
                has_lib: true,
                bin_paths: Vec::new(),
            },
        ];
        let entry: BTreeSet<String> = [String::from("app")].into_iter().collect();
        let facades = vec![String::from("rootpkg")];
        assert!(is_entry_or_facade_file(
            "crates/app/src/custom.rs",
            &targets,
            &entry,
            &facades
        ));
        assert!(is_entry_or_facade_file(
            "crates/app/src/routes.rs",
            &targets,
            &entry,
            &facades
        ));
        assert!(is_entry_or_facade_file(
            "src/api.rs",
            &targets,
            &entry,
            &facades
        ));
        assert!(is_entry_or_facade_file(
            "crates/fac/src/lib.rs",
            &[],
            &BTreeSet::new(),
            &[String::from("crates/fac")]
        ));

        let red = evaluate_reachability(
            &dir,
            &ReachabilityOptions {
                rustdoc_json_files: vec![dir.join("demo.json")],
                ..ReachabilityOptions::default()
            },
        );
        assert!(!red.ok);
        assert_eq!(red.violations.len(), 1);
        assert_eq!(red.violations[0].symbol, "dead_orphan");
        assert!(red.format_text().contains("src/lib.rs:3"));
        assert!(red.to_json().contains("\"symbol\":\"dead_orphan\""));

        let green = evaluate_reachability(
            &dir,
            &ReachabilityOptions {
                allow: vec![String::from("demo::dead_orphan")],
                rustdoc_json_files: vec![PathBuf::from("demo.json")],
                ..ReachabilityOptions::default()
            },
        );
        assert!(green.ok);
        assert!(green.format_text().contains("reachability: green"));
        assert!(green.to_json().contains("\"ok\":true"));

        let missing = evaluate_reachability(
            &dir,
            &ReachabilityOptions {
                rustdoc_json_files: vec![PathBuf::from("missing.json")],
                ..ReachabilityOptions::default()
            },
        );
        assert!(!missing.ok);

        let empty = evaluate_reachability(&dir, &ReachabilityOptions::default());
        assert!(!empty.ok);
        assert!(empty.format_text().contains("no Rust library crates"));
        assert!(empty.to_json().contains("no Rust library crates"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_cargo_workspace_encapsulation_reachability_cache_and_errors() {
        let dir = temp_dir("real-cargo-ws");
        let _ = Command::new("git")
            .current_dir(&dir)
            .args(["init", "-q", "-b", "main"])
            .output();
        write_rel(
            &dir,
            "Cargo.toml",
            "[workspace]\nresolver = \"2\"\nmembers = [\"crates/dom\", \"crates/app\"]\n",
        );
        write_rel(&dir, "package.json", "{\"name\": \"web\"}\n");
        write_rel(
            &dir,
            "crates/dom/Cargo.toml",
            "[package]\nname = \"dom\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\nname = \"dom\"\npath = \"src/lib.rs\"\n",
        );
        write_rel(
            &dir,
            "crates/dom/src/lib.rs",
            "pub struct SafeVal(i64);\nimpl SafeVal { pub fn try_new(v: i64) -> Option<Self> { Some(Self(v)) } }\npub fn used_fn() -> Option<SafeVal> { SafeVal::try_new(1) }\n",
        );
        write_rel(
            &dir,
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[[bin]]\nname = \"extra\"\npath = \"src/extra_main.rs\"\n[dependencies]\ndom = { path = \"../dom\" }\n",
        );
        write_rel(
            &dir,
            "crates/app/src/main.rs",
            "fn main() { let _ = dom::used_fn(); }\n",
        );
        write_rel(&dir, "crates/app/src/extra_main.rs", "fn main() {}\n");
        write_rel(&dir, "crates/app/src/bin/tool.rs", "fn main() {}\n");
        write_rel(&dir, "crates/app/src/bin/README.txt", "notes\n");
        write_rel(
            &dir,
            "ratchet.toml",
            "[quality.rust_encapsulation]\ncrates = [\"dom\"]\nvalidated_structs = [\"SafeVal\"]\ncheck_facades = true\n[quality.reachability]\ncrates = [\"dom\"]\nentry_crates = [\"app\"]\nfacades = []\nallow = []\n",
        );

        assert!(rustdoc_cache_dir(&dir).ends_with("rustdoc-cache"));
        assert!(resolve_target_dir(&dir, None).ends_with("rustdoc-target"));
        assert!(!resolve_target_dir(&dir, None).starts_with(&dir));

        let encap_cold = evaluate_rust_encapsulation(
            &dir,
            &RustEncapsulationOptions {
                jobs: Some(2),
                ..RustEncapsulationOptions::default()
            },
        );
        assert!(encap_cold.ok);
        assert!(
            encap_cold
                .format_text()
                .contains("rust-encapsulation: green")
        );
        assert!(encap_cold.to_json().contains("\"ok\":true"));
        assert_eq!(encap_cold.cache_misses, 1);

        let encap_warm = evaluate_rust_encapsulation(
            &dir,
            &RustEncapsulationOptions {
                crates: vec![String::from("dom")],
                jobs: Some(2),
                ..RustEncapsulationOptions::default()
            },
        );
        assert!(encap_warm.ok);
        assert_eq!(encap_warm.cache_hits, 1);

        let reach_cold = evaluate_reachability(
            &dir,
            &ReachabilityOptions {
                jobs: Some(2),
                ..ReachabilityOptions::default()
            },
        );
        assert!(reach_cold.ok);
        assert_eq!(reach_cold.cache_misses, 1);

        let reach_warm = evaluate_reachability(
            &dir,
            &ReachabilityOptions {
                crates: vec![String::from("dom")],
                entry_crates: vec![String::from("app")],
                facades: vec![String::from("crates/app/src/main.rs")],
                jobs: Some(2),
                ..ReachabilityOptions::default()
            },
        );
        assert!(reach_warm.ok);
        assert_eq!(reach_warm.cache_hits, 1);

        write_rel(&dir, "crates/dom/src/lib.rs", "this is broken syntax !!!\n");
        let encap_broken = evaluate_rust_encapsulation(
            &dir,
            &RustEncapsulationOptions {
                no_cache: true,
                jobs: Some(2),
                ..RustEncapsulationOptions::default()
            },
        );
        assert!(!encap_broken.ok);
        assert!(
            encap_broken
                .format_text()
                .contains("cargo doc rustdoc JSON failed")
        );

        let reach_broken = evaluate_reachability(
            &dir,
            &ReachabilityOptions {
                no_cache: true,
                jobs: Some(2),
                ..ReachabilityOptions::default()
            },
        );
        assert!(!reach_broken.ok);

        let _ = fs::remove_dir_all(&dir);

        let solo = temp_dir("real-cargo-solo");
        write_rel(
            &solo,
            "Cargo.toml",
            "[package]\nname = \"solo_pkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_rel(&solo, "src/lib.rs", "pub fn solo_fn() -> i32 { 1 }\n");
        write_rel(
            &solo,
            "src/main.rs",
            "fn main() { let _ = solo_pkg::solo_fn(); }\n",
        );
        assert!(rustdoc_cache_dir(&solo).ends_with("rustdoc-cache"));
        assert!(resolve_target_dir(&solo, None).ends_with("rustdoc-target"));
        let solo_reach = evaluate_reachability(
            &solo,
            &ReachabilityOptions {
                jobs: Some(2),
                ..ReachabilityOptions::default()
            },
        );
        assert!(solo_reach.ok);
        assert!(
            evaluate_reachability(
                &solo,
                &ReachabilityOptions {
                    no_cache: true,
                    jobs: Some(2),
                    ..ReachabilityOptions::default()
                },
            )
            .ok
        );
        assert!(
            evaluate_rust_encapsulation(
                &solo,
                &RustEncapsulationOptions {
                    no_cache: true,
                    jobs: None,
                    ..RustEncapsulationOptions::default()
                },
            )
            .ok
        );

        let dummy_info = CrateTargetInfo {
            package: String::from("ghost"),
            lib_name: String::from("ghost"),
            dir: String::new(),
            has_lib: true,
            bin_paths: Vec::new(),
        };
        let empty_files: Vec<String> = Vec::new();
        let empty_graph =
            crate::workspace::WorkspaceGraph::discover_from_files(&solo, &empty_files);
        let missing_misses = vec![(&dummy_info, solo.join("c.json"))];
        let encap_ctx = super::EncapCollectCtx {
            root: &solo,
            doc_dir: &solo,
            graph: &empty_graph,
            all_files: &empty_files,
            rustc_ver: "1",
            mode_tag: "m",
            cache_dir: &solo,
            validated: &BTreeSet::new(),
            check_facades: false,
            no_cache: true,
        };
        assert!(super::collect_encap_from_doc_dir(&encap_ctx, &missing_misses).is_err());
        let reach_ctx = super::ReachCollectCtx {
            root: &solo,
            doc_dir: &solo,
            graph: &empty_graph,
            all_files: &empty_files,
            rustc_ver: "1",
            cache_dir: &solo,
            no_cache: true,
        };
        assert!(super::collect_reach_from_doc_dir(&reach_ctx, &missing_misses).is_err());
        let _ = fs::remove_dir_all(&solo);
    }

    #[test]
    fn regression_reachability_unclosed_brace_eof_does_not_panic() {
        let mut root_refs = BTreeSet::new();
        let mut fn_callees = std::collections::BTreeMap::new();
        collect_rust_call_graph_from_src("fn foo() {", true, &mut root_refs, &mut fn_callees);
        assert!(root_refs.contains("foo"));
        collect_rust_call_graph_from_src(
            "fn bar() { baz()",
            false,
            &mut root_refs,
            &mut fn_callees,
        );
        assert!(fn_callees.get("bar").is_some_and(|s| s.contains("baz")));
    }

    #[test]
    fn regression_encapsulation_attached_attrs_cfg_attr_and_multiline_derive() {
        let dir = temp_dir("encap-regress");
        let mut src = String::new();
        src.push_str("#[derive(Deserialize)]\n");
        src.push_str("#[serde(try_from = \"Raw\")]\n");
        src.push_str("pub struct GoodStruct(i64);\n\n");
        src.push_str("#[derive(Deserialize)]\n");
        src.push_str("pub struct BadAfterGood(i64);\n\n");
        src.push_str("#[cfg_attr(feature = \"serde\", derive(serde::Deserialize))]\n");
        src.push_str("pub struct CfgAttrBad(i64);\n\n");
        src.push_str("#[derive(\n");
        src.push_str("    Debug,\n");
        src.push_str("    Deserialize,\n");
        src.push_str(")]\n");
        src.push_str("/* block\n   comment */\n");
        for n in 1..=15 {
            let _ = std::fmt::Write::write_fmt(&mut src, format_args!("/// doc line {n}\n"));
        }
        src.push_str("pub struct LongDocBad(i64);\n");
        write_rel(&dir, "src/lib.rs", &src);

        let doc_json = r#"{
  "root": 0,
  "index": {
    "0": {"id": 0, "crate_id": 0, "name": "demo", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [1, 1], "end": [1, 1]}, "inner": {"module": {"is_crate": true, "items": []}}},
    "1": {"id": 1, "crate_id": 0, "name": "GoodStruct", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [3, 1], "end": [3, 28]}, "inner": {"struct": {"kind": {"tuple": [10]}, "impls": [11, 12]}}},
    "2": {"id": 2, "crate_id": 0, "name": "BadAfterGood", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [6, 1], "end": [6, 30]}, "inner": {"struct": {"kind": {"tuple": [10]}, "impls": [11, 13]}}},
    "3": {"id": 3, "crate_id": 0, "name": "CfgAttrBad", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [9, 1], "end": [9, 28]}, "inner": {"struct": {"kind": {"tuple": [10]}, "impls": [11, 14]}}},
    "4": {"id": 4, "crate_id": 0, "name": "LongDocBad", "visibility": "public", "span": {"filename": "src/lib.rs", "begin": [32, 1], "end": [32, 28]}, "inner": {"struct": {"kind": {"tuple": [10]}, "impls": [11, 15]}}},
    "10": {"id": 10, "crate_id": 0, "visibility": "default", "inner": {"struct_field": {}}},
    "11": {"id": 11, "crate_id": 0, "inner": {"impl": {"trait": null, "items": [20]}}},
    "20": {"id": 20, "crate_id": 0, "name": "try_new", "visibility": "public", "inner": {"function": {}}},
    "12": {"id": 12, "crate_id": 0, "span": {"filename": "src/lib.rs", "begin": [1, 10], "end": [1, 21]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}},
    "13": {"id": 13, "crate_id": 0, "span": {"filename": "src/lib.rs", "begin": [5, 10], "end": [5, 21]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}},
    "14": {"id": 14, "crate_id": 0, "span": {"filename": "src/lib.rs", "begin": [8, 34], "end": [8, 52]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}},
    "15": {"id": 15, "crate_id": 0, "span": {"filename": "src/lib.rs", "begin": [13, 5], "end": [13, 16]}, "inner": {"impl": {"trait": {"path": "serde::Deserialize"}, "blanket_impl": null, "items": []}}}
  }
}"#;
        let viols = analyze_encapsulation_json(&dir, "demo", "", doc_json, &BTreeSet::new(), false)
            .unwrap_or_default();
        let flagged: Vec<&str> = viols.iter().map(|v| v.symbol.as_str()).collect();
        assert_eq!(flagged, vec!["BadAfterGood", "CfgAttrBad", "LongDocBad"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_discover_cargo_targets_filters_nested_standalone_workspaces() {
        let dir = temp_dir("nested-ws");
        write_rel(
            &dir,
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/excluded\"]\n",
        );
        write_rel(
            &dir,
            "crates/dom/Cargo.toml",
            "[package]\nname = \"dom\"\nversion = \"0.1.0\"\n",
        );
        write_rel(&dir, "crates/dom/src/lib.rs", "pub fn ok() {}\n");
        write_rel(
            &dir,
            "crates/excluded/Cargo.toml",
            "[package]\nname = \"excluded\"\nversion = \"0.1.0\"\n",
        );
        write_rel(&dir, "crates/excluded/src/lib.rs", "pub fn nope() {}\n");
        write_rel(
            &dir,
            "wasm/calc/Cargo.toml",
            "[workspace]\n[package]\nname = \"calc-wasm\"\nversion = \"0.1.0\"\n",
        );
        write_rel(&dir, "wasm/calc/src/lib.rs", "pub fn wasm_fn() {}\n");
        write_rel(
            &dir,
            "extra/standalone/Cargo.toml",
            "[package]\nname = \"extra-standalone\"\nversion = \"0.1.0\"\n",
        );
        write_rel(&dir, "extra/standalone/src/lib.rs", "pub fn extra() {}\n");

        let files = crate::workspace::list_workspace_files(&dir);
        let graph = crate::workspace::WorkspaceGraph::discover_from_files(&dir, &files);
        let targets = discover_cargo_targets(&dir, &graph);
        let names: Vec<&str> = targets.iter().map(|t| t.package.as_str()).collect();
        assert_eq!(names, vec!["dom"]);

        write_rel(
            &dir,
            "Cargo.toml",
            "[workspace]\nexclude = [\"crates/excluded\"]\n",
        );
        let targets_no_members = discover_cargo_targets(&dir, &graph);
        let names_no_members: Vec<&str> = targets_no_members
            .iter()
            .map(|t| t.package.as_str())
            .collect();
        assert_eq!(names_no_members, vec!["dom", "extra-standalone"]);

        write_rel(
            &dir,
            "Cargo.toml",
            "[package]\nname = \"root-only\"\nversion = \"0.1.0\"\n",
        );
        write_rel(&dir, "src/lib.rs", "pub fn root_fn() {}\n");
        let files_root = crate::workspace::list_workspace_files(&dir);
        let graph_root = crate::workspace::WorkspaceGraph::discover_from_files(&dir, &files_root);
        let targets_root = discover_cargo_targets(&dir, &graph_root);
        let names_root: Vec<&str> = targets_root.iter().map(|t| t.package.as_str()).collect();
        assert_eq!(names_root, vec!["root-only"]);

        let _ = fs::remove_file(dir.join("Cargo.toml"));
        let targets_unrestricted = discover_cargo_targets(&dir, &graph);
        assert_eq!(targets_unrestricted.len(), 4);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reachability_marks_serde_codec_impls_and_macro_delegations() {
        let src = r#"
#[derive(Deserialize)]
struct Cfg {
    #[serde(default = "mod_a::default_port", deserialize_with = "parse_port")]
    port: u16,
}

impl Serialize for Cfg {
    fn serialize(&self) { encode_inner(self); }
}

impl sqlx::Encode for Cfg {
    fn encode_by_ref(&self) { write_wire(self); }
}

delegate_store!(delegated_get, delegated_put);
delegate_braced! { braced_sym }
delegate_bracketed![bracketed_sym];
macro_rules! ignored_macro { () => { hidden_macro_sym } }
not_a_macro_delim! x;
trait Ignored;
impl Ignored for Cfg;
"#;
        let mut root_refs = BTreeSet::new();
        let mut callees = std::collections::BTreeMap::new();
        super::collect_rust_call_graph_from_src(src, false, &mut root_refs, &mut callees);
        for expected in [
            "default_port",
            "parse_port",
            "encode_inner",
            "write_wire",
            "delegated_get",
            "delegated_put",
            "braced_sym",
            "bracketed_sym",
        ] {
            assert!(
                root_refs.contains(expected),
                "missing {expected} in {root_refs:?}"
            );
        }
        assert!(!root_refs.contains("hidden_macro_sym"));
        let mut roots_only = BTreeSet::new();
        let impl_no_brace = "impl Serialize for Cfg";
        let toks =
            crate::quality_ops::lex_source(crate::quality_ops::SourceLang::Rust, impl_no_brace);
        assert!(super::is_codec_trait_impl(&toks, 0).is_none());
        let serde_other = crate::quality_ops::lex_source(
            crate::quality_ops::SourceLang::Rust,
            "#[allow(dead_code)]",
        );
        super::extract_serde_attr_refs(&serde_other, 1, &mut roots_only);
        assert_eq!(roots_only.len(), 0);
    }
}
