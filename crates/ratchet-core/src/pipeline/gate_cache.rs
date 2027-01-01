use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::crypto::sha256_hex;
use crate::json::{JsonValue, parse_json};
use crate::pipeline::git_trimmed;
use crate::telemetry::measure_child_cpu;
use crate::verdict_cache::{
    ToolDigest, VERDICT_SCHEMA_VERSION, VerdictKeyInput, VerdictRecord, VerdictStore,
    check_shadow_contradiction, compute_verdict_key, default_cache_root, now_epoch_secs,
};
use crate::workspace::{
    TRACKED_COMPILATION_ENV_VARS, resolve_local_or_path_tool, resolve_node_tool_binary,
};

pub const DEFAULT_CACHE_DIR: &str = ".ratchet/gate-cache";
const RACY_NS: u128 = 2_000_000_000;
const MAX_CACHED_BYTES: usize = 256 * 1024;
const SKIP_DIRS: [&str; 13] = [
    ".git",
    "__pycache__",
    "node_modules",
    ".venv",
    ".venv-floor",
    "target",
    "dist",
    "build",
    ".next",
    ".ratchet",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
];

#[derive(Debug, Clone)]
pub struct GateCacheOptions {
    pub root: PathBuf,
    pub cache_dir: PathBuf,
    pub key: String,
    pub inputs: Vec<String>,
    pub env_vars: Vec<String>,
    pub version_cmds: Vec<String>,
    pub tools: Vec<String>,
    pub required_outputs: Vec<PathBuf>,
    pub write_ok: Option<PathBuf>,
    pub report: Option<PathBuf>,
    pub command: Vec<String>,
    pub verdict_shadow: bool,
}

fn parse_truthy_env(val: Option<&str>) -> bool {
    val.is_some_and(|raw| {
        !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no"
        )
    })
}

#[must_use]
pub fn gate_cache_bypassed() -> bool {
    ["CI", "RATCHET_NO_GATE_CACHE"]
        .iter()
        .any(|name| parse_truthy_env(std::env::var(name).ok().as_deref()))
}

#[must_use]
pub fn default_gate_cache_dir(_root: &Path) -> PathBuf {
    default_cache_root()
}

#[must_use]
pub fn parse_input_spec(spec: &str) -> (&str, Vec<String>) {
    let Some((path_part, ext_part)) = spec.split_once(':') else {
        return (spec, Vec::new());
    };
    let exts = ext_part
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    (path_part, exts)
}

#[must_use]
pub fn safe_cache_filename(key: &str) -> String {
    let mut out = String::new();
    let mut prev_bad = false;
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
            out.push(ch);
            prev_bad = false;
        } else if !prev_bad {
            out.push('_');
            prev_bad = true;
        }
    }
    let trimmed = out.trim_matches(['.', '_']);
    if trimmed.is_empty() {
        String::from("gate.json")
    } else {
        format!("{trimmed}.json")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStatEntry {
    ino: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
    digest: String,
}

fn lstat_tuple(meta: &fs::Metadata) -> (u64, u64, i128, i128) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mtime_ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        let ctime_ns = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
        (meta.ino(), meta.size(), mtime_ns, ctime_ns)
    }
    #[cfg(not(unix))]
    {
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(0));
        (0, meta.len(), mtime_ns, mtime_ns)
    }
}

fn walk_input_spec(root: &Path, rel_base: &str, exts: &[String]) -> Vec<(String, PathBuf)> {
    let target = root.join(rel_base);
    let Ok(meta) = fs::symlink_metadata(&target) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || meta.is_file() {
        let rel = rel_base.replace('\\', "/");
        return vec![(rel, target)];
    }
    let mut found = Vec::new();
    let mut stack = vec![target];
    while let Some(dir) = stack.pop() {
        let mut subdirs = Vec::new();
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let is_dir = entry
                .file_type()
                .is_ok_and(|ft| ft.is_dir() && !ft.is_symlink());
            if is_dir {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    subdirs.push((name, path));
                }
            } else {
                files.push((name, path));
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, full) in files {
            if !exts.is_empty() && !exts.iter().any(|ext| name.ends_with(ext)) {
                continue;
            }
            let rel = full
                .strip_prefix(root)
                .unwrap_or(&full)
                .to_string_lossy()
                .replace('\\', "/");
            found.push((rel, full));
        }
        subdirs.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, sub) in subdirs {
            stack.push(sub);
        }
    }
    found
}

fn load_prior_stat(cached: &JsonValue) -> BTreeMap<String, FileStatEntry> {
    let mut out = BTreeMap::new();
    let Some(pairs) = cached.get("stat").and_then(JsonValue::as_object) else {
        return out;
    };
    for (rel, val) in pairs {
        let Some(arr) = val.as_array() else {
            continue;
        };
        if arr.len() < 5 {
            continue;
        }
        let (Some(ino), Some(size), Some(mtime), Some(ctime), Some(digest)) = (
            arr[0].as_u64(),
            arr[1].as_u64(),
            arr[2].as_i64(),
            arr[3].as_i64(),
            arr[4].as_str(),
        ) else {
            continue;
        };
        out.insert(
            rel.clone(),
            FileStatEntry {
                ino,
                size,
                mtime_ns: i128::from(mtime),
                ctime_ns: i128::from(ctime),
                digest: digest.to_owned(),
            },
        );
    }
    out
}

fn compute_inputs_cone(
    root: &Path,
    specs: &[String],
    prior_stat: &BTreeMap<String, FileStatEntry>,
) -> (Vec<(String, String)>, BTreeMap<String, FileStatEntry>) {
    let now_ns = i128::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    )
    .unwrap_or(0);
    compute_inputs_cone_at(root, specs, prior_stat, now_ns)
}

#[cfg(test)]
fn compute_inputs_digest(
    root: &Path,
    specs: &[String],
    prior_stat: &BTreeMap<String, FileStatEntry>,
) -> (String, BTreeMap<String, FileStatEntry>) {
    let now_ns = i128::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    )
    .unwrap_or(0);
    compute_inputs_digest_at(root, specs, prior_stat, now_ns)
}

fn digest_entry(
    rel: &str,
    full: &Path,
    prior_stat: &BTreeMap<String, FileStatEntry>,
    next_stat: &mut BTreeMap<String, FileStatEntry>,
    now_ns: i128,
    racy_i128: i128,
) -> Option<String> {
    let meta = fs::symlink_metadata(full).ok()?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(full).unwrap_or_default();
        return Some(format!(
            "L:{}",
            sha256_hex(target.to_string_lossy().as_bytes())
        ));
    }
    let (ino, size, mtime_ns, ctime_ns) = lstat_tuple(&meta);
    if let Some(hit) = prior_stat.get(rel)
        && hit.ino == ino
        && hit.size == size
        && hit.mtime_ns == mtime_ns
        && hit.ctime_ns == ctime_ns
    {
        next_stat.insert(rel.to_owned(), hit.clone());
        return Some(format!("F:{}", hit.digest));
    }
    let bytes = fs::read(full).unwrap_or_default();
    let digest = sha256_hex(&bytes);
    if now_ns - mtime_ns >= racy_i128 && now_ns - ctime_ns >= racy_i128 {
        next_stat.insert(
            rel.to_owned(),
            FileStatEntry {
                ino,
                size,
                mtime_ns,
                ctime_ns,
                digest: digest.clone(),
            },
        );
    }
    Some(format!("F:{digest}"))
}

fn append_entries_cone(
    entries: &[(String, PathBuf)],
    prior_stat: &BTreeMap<String, FileStatEntry>,
    next_stat: &mut BTreeMap<String, FileStatEntry>,
    now_ns: i128,
    racy_i128: i128,
    cone: &mut Vec<(String, String)>,
) {
    for (rel, full) in entries {
        if let Some(token) = digest_entry(rel, full, prior_stat, next_stat, now_ns, racy_i128) {
            cone.push((rel.clone(), token));
        }
    }
}

#[must_use]
pub fn expand_input_specs(root: &Path, specs: &[String]) -> Vec<String> {
    let mut expanded = Vec::new();
    for spec in specs {
        match spec.as_str() {
            "@rust-workspace" => {
                expanded.push(String::from("Cargo.toml"));
                expanded.push(String::from("Cargo.lock"));
                for opt_file in ["clippy.toml", "rust-toolchain.toml", ".cargo/config.toml"] {
                    if root.join(opt_file).is_file() {
                        expanded.push(String::from(opt_file));
                    }
                }
                if root.join("crates").is_dir() {
                    expanded.push(String::from("crates:.rs,.toml"));
                }
                if root.join("src").is_dir() {
                    expanded.push(String::from("src:.rs"));
                }
                if root.join("tools").is_dir() {
                    expanded.push(String::from("tools:.rs,.toml"));
                }
                if root.join(".sqlx").is_dir() {
                    expanded.push(String::from(".sqlx"));
                }
                if root.join("contracts").is_dir() {
                    expanded.push(String::from("contracts:.json"));
                }
            }
            "@ts-check" => {
                expanded.push(String::from("package.json"));
                expanded.push(String::from("tsconfig.json"));
                if root.join("src").is_dir() {
                    expanded.push(String::from("src:.ts,.tsx"));
                }
                if root.join("tests").is_dir() {
                    expanded.push(String::from("tests:.ts,.tsx"));
                }
            }
            _ => expanded.push(spec.clone()),
        }
    }
    expanded
}

fn compute_inputs_cone_at(
    root: &Path,
    specs: &[String],
    prior_stat: &BTreeMap<String, FileStatEntry>,
    now_ns: i128,
) -> (Vec<(String, String)>, BTreeMap<String, FileStatEntry>) {
    let racy_i128 = i128::try_from(RACY_NS).unwrap_or(2_000_000_000);
    let mut next_stat = BTreeMap::new();
    let mut cone = Vec::new();
    let expanded = expand_input_specs(root, specs);
    for spec in &expanded {
        let (rel_base, exts) = parse_input_spec(spec);
        let entries = walk_input_spec(root, rel_base, &exts);
        if entries.is_empty() {
            cone.push((format!("spec:{spec}"), String::from("M")));
            continue;
        }
        append_entries_cone(
            &entries,
            prior_stat,
            &mut next_stat,
            now_ns,
            racy_i128,
            &mut cone,
        );
    }
    (cone, next_stat)
}

#[cfg(test)]
fn compute_inputs_digest_at(
    root: &Path,
    specs: &[String],
    prior_stat: &BTreeMap<String, FileStatEntry>,
    now_ns: i128,
) -> (String, BTreeMap<String, FileStatEntry>) {
    let (cone, next_stat) = compute_inputs_cone_at(root, specs, prior_stat, now_ns);
    let mut buf = Vec::new();
    for (rel, token) in cone {
        buf.extend_from_slice(rel.as_bytes());
        buf.push(0);
        buf.extend_from_slice(token.as_bytes());
        buf.push(0);
    }
    (sha256_hex(&buf), next_stat)
}

fn resolve_under_root(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn resolve_tool_path(root: &Path, name: &str) -> Option<PathBuf> {
    resolve_local_or_path_tool(root, name)
}

#[must_use]
pub fn resolve_direct_command(cwd: &Path, command: &[String]) -> Vec<String> {
    let (tool_idx, args_idx) = match command {
        [p, e, tool, ..]
            if (p == "pnpm" || p.ends_with("/pnpm")) && e == "exec" && !tool.starts_with('-') =>
        {
            (2, 3)
        }
        [p, flag, e, tool, ..]
            if (p == "pnpm" || p.ends_with("/pnpm"))
                && matches!(flag.as_str(), "-s" | "--silent")
                && e == "exec"
                && !tool.starts_with('-') =>
        {
            (3, 4)
        }
        _ => return command.to_vec(),
    };
    if let Some(bin) = resolve_node_tool_binary(cwd, &command[tool_idx]) {
        let mut out = Vec::with_capacity(1 + command.len() - args_idx);
        out.push(bin.to_string_lossy().into_owned());
        out.extend_from_slice(&command[args_idx..]);
        return out;
    }
    command.to_vec()
}

fn tool_digests(root: &Path, tools: &[String]) -> Vec<(String, ToolDigest)> {
    let mut out = Vec::with_capacity(tools.len());
    for spec in tools {
        let name = spec.strip_prefix('@').unwrap_or(spec).trim();
        let Some(resolved) = resolve_tool_path(root, name) else {
            out.push((spec.clone(), ToolDigest::Missing));
            continue;
        };
        let bytes = fs::read(&resolved).unwrap_or_default();
        let digest = sha256_hex(&bytes);
        out.push((spec.clone(), ToolDigest::Hash(digest)));
    }
    out
}

fn split_simple_cmd(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(str::to_owned).collect()
}

fn version_stamps(root: &Path, cmds: &[String]) -> Vec<JsonValue> {
    let mut stamps = Vec::new();
    for raw in cmds {
        let argv = split_simple_cmd(raw);
        let Some((prog, rest)) = argv.split_first() else {
            continue;
        };
        match Command::new(prog).args(rest).current_dir(root).output() {
            Ok(out) => stamps.push(JsonValue::Array(vec![
                JsonValue::Str(raw.clone()),
                JsonValue::I64(i64::from(out.status.code().unwrap_or(1))),
                JsonValue::Str(String::from_utf8_lossy(&out.stdout).into_owned()),
                JsonValue::Str(String::from_utf8_lossy(&out.stderr).into_owned()),
            ])),
            Err(err) => stamps.push(JsonValue::Array(vec![
                JsonValue::Str(raw.clone()),
                JsonValue::Null,
                JsonValue::Str(String::new()),
                JsonValue::Str(err.to_string()),
            ])),
        }
    }
    stamps
}

fn compute_verdict_key_for_opts(
    opts: &GateCacheOptions,
    mut input_cone: Vec<(String, String)>,
    versions: Vec<JsonValue>,
    tools: &[(String, ToolDigest)],
) -> String {
    if !versions.is_empty() {
        let ver_json = JsonValue::Array(versions).to_json();
        input_cone.push((
            String::from("versions:all"),
            sha256_hex(ver_json.as_bytes()),
        ));
    }
    let mut all_names: Vec<&str> = opts.env_vars.iter().map(String::as_str).collect();
    all_names.extend(TRACKED_COMPILATION_ENV_VARS);
    all_names.sort_unstable();
    all_names.dedup();
    let env_vars: Vec<(String, Option<String>)> = all_names
        .into_iter()
        .map(|name| (name.to_owned(), std::env::var(name).ok()))
        .collect();
    compute_verdict_key(&VerdictKeyInput {
        gate_id: &opts.key,
        command: &opts.command,
        tool_digests: tools,
        env_vars: &env_vars,
        input_cone: &input_cone,
    })
}

fn run_streaming_capture(
    command: &[String],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> (i32, Vec<u8>, Vec<u8>) {
    let resolved = resolve_direct_command(cwd, command);
    let Some((prog, rest)) = resolved.split_first() else {
        return (2, Vec::new(), Vec::new());
    };
    let mut child = match Command::new(prog)
        .args(rest)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            let msg = format!("gate_cache: cannot run {prog}: {err}\n");
            let _ = stderr.write_all(msg.as_bytes());
            return (127, Vec::new(), msg.into_bytes());
        }
    };
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let t_out = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.as_mut().map(|r| r.read_to_end(&mut buf));
        buf
    });
    let t_err = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.as_mut().map(|r| r.read_to_end(&mut buf));
        buf
    });
    let out_all = t_out.join().unwrap_or_default();
    let err_all = t_err.join().unwrap_or_default();
    let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
    let _ = stdout.write_all(&out_all);
    let _ = stdout.flush();
    let _ = stderr.write_all(&err_all);
    let _ = stderr.flush();
    let out_keep = out_all[..out_all.len().min(MAX_CACHED_BYTES)].to_vec();
    let err_keep = err_all[..err_all.len().min(MAX_CACHED_BYTES)].to_vec();
    (code, out_keep, err_keep)
}

fn write_cache_atomic(path: &Path, payload: &JsonValue) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    if fs::write(&tmp, payload.to_json()).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn record_timing(opts: &GateCacheOptions, outcome: &str, seconds: f64, cpu_s: f64, status: i32) {
    let Some(report) = &opts.report else {
        return;
    };
    if let Some(parent) = report.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    let branch =
        git_trimmed(&opts.root, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let rec = JsonValue::Object(vec![
        (
            String::from("kind"),
            JsonValue::Str(String::from("gate-cache")),
        ),
        (String::from("key"), JsonValue::Str(opts.key.clone())),
        (String::from("outcome"), JsonValue::Str(outcome.to_owned())),
        (
            String::from("seconds"),
            JsonValue::Float(format!("{seconds:.3}")),
        ),
        (String::from("cpu"), JsonValue::Float(format!("{cpu_s:.3}"))),
        (String::from("status"), JsonValue::I64(i64::from(status))),
        (String::from("branch"), JsonValue::Str(branch)),
    ]);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(report) {
        let _ = writeln!(f, "{}", rec.to_json());
    }
}

#[must_use]
pub fn run_gate_cache(
    opts: &GateCacheOptions,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let bypass = gate_cache_bypassed() && !opts.verdict_shadow;
    run_gate_cache_with_bypass(opts, bypass, stdout, stderr)
}

fn serialize_stat_entries(stat_map: BTreeMap<String, FileStatEntry>) -> Vec<(String, JsonValue)> {
    stat_map
        .into_iter()
        .map(|(rel, st)| {
            (
                rel,
                JsonValue::Array(vec![
                    JsonValue::U64(st.ino),
                    JsonValue::U64(st.size),
                    JsonValue::I64(i64::try_from(st.mtime_ns).unwrap_or(0)),
                    JsonValue::I64(i64::try_from(st.ctime_ns).unwrap_or(0)),
                    JsonValue::Str(st.digest),
                ]),
            )
        })
        .collect()
}

fn write_ok_marker(root: &Path, write_ok: Option<&Path>) {
    let Some(path) = write_ok else {
        return;
    };
    let target = resolve_under_root(root, path);
    let _ = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(fs::create_dir_all);
    let _ = fs::write(&target, "ok\n");
}

#[must_use]
pub fn run_gate_cache_with_bypass(
    opts: &GateCacheOptions,
    bypass: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32 {
    let started = Instant::now();
    if bypass {
        let ((code, _, _), cpu_s) =
            measure_child_cpu(|| run_streaming_capture(&opts.command, &opts.root, stdout, stderr));
        if code == 0 {
            write_ok_marker(&opts.root, opts.write_ok.as_deref());
        }
        record_timing(opts, "bypass", started.elapsed().as_secs_f64(), cpu_s, code);
        return code;
    }
    let stat_path = opts
        .cache_dir
        .join("stat")
        .join(safe_cache_filename(&opts.key));
    let prior_json = fs::read_to_string(&stat_path)
        .ok()
        .and_then(|t| parse_json(&t).ok())
        .unwrap_or(JsonValue::Object(Vec::new()));
    let prior_stat = load_prior_stat(&prior_json);
    let (input_cone, next_stat) = compute_inputs_cone(&opts.root, &opts.inputs, &prior_stat);
    let versions = version_stamps(&opts.root, &opts.version_cmds);
    let tools = tool_digests(&opts.root, &opts.tools);
    let verdict_key = compute_verdict_key_for_opts(opts, input_cone, versions, &tools);
    let store = VerdictStore::new(opts.cache_dir.clone());
    let outputs_present = opts
        .required_outputs
        .iter()
        .all(|p| resolve_under_root(&opts.root, p).exists());
    if let Some(cached) = store.get(&verdict_key)
        && outputs_present
    {
        if opts.verdict_shadow {
            let ((live_code, _, _), cpu_s) = measure_child_cpu(|| {
                run_streaming_capture(&opts.command, &opts.root, stdout, stderr)
            });
            let outcome = check_shadow_contradiction(&store, &cached, live_code);
            if let Some(report_msg) = outcome.report {
                let _ = writeln!(stderr, "{report_msg}");
                let _ = stderr.flush();
                let _ = fs::remove_file(&stat_path);
                record_timing(
                    opts,
                    "contradiction",
                    started.elapsed().as_secs_f64(),
                    cpu_s,
                    2,
                );
                return 2;
            }
            write_ok_marker(&opts.root, opts.write_ok.as_deref());
            record_timing(opts, "shadow-ok", started.elapsed().as_secs_f64(), cpu_s, 0);
            return 0;
        }
        if !cached.stdout.is_empty() {
            let _ = stdout.write_all(cached.stdout.as_bytes());
            let _ = stdout.flush();
        }
        if !cached.stderr.is_empty() {
            let _ = stderr.write_all(cached.stderr.as_bytes());
            let _ = stderr.flush();
        }
        write_ok_marker(&opts.root, opts.write_ok.as_deref());
        record_timing(opts, "hit", started.elapsed().as_secs_f64(), 0.0, 0);
        return 0;
    }
    let ((code, out_bytes, err_bytes), cpu_s) =
        measure_child_cpu(|| run_streaming_capture(&opts.command, &opts.root, stdout, stderr));
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if code == 0 {
        let record = VerdictRecord {
            schema_version: VERDICT_SCHEMA_VERSION,
            key: verdict_key,
            gate_id: opts.key.clone(),
            command: opts.command.join(" "),
            passed: true,
            exit_code: 0,
            duration_ms: elapsed_ms,
            stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
            stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
            recorded_at_secs: now_epoch_secs(),
        };
        let _ = store.record_pass(&record);
        let stat_pairs = serialize_stat_entries(next_stat);
        let stat_payload =
            JsonValue::Object(vec![(String::from("stat"), JsonValue::Object(stat_pairs))]);
        write_cache_atomic(&stat_path, &stat_payload);
        write_ok_marker(&opts.root, opts.write_ok.as_deref());
    } else {
        let _ = store.revoke(&verdict_key);
        let _ = fs::remove_file(&stat_path);
    }
    record_timing(opts, "miss", started.elapsed().as_secs_f64(), cpu_s, code);
    code
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static GC_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = GC_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-gc-{label}-{}-{seq}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn gate_cache_helpers_and_hit_miss_bypass_work() {
        assert_eq!(parse_input_spec("src"), ("src", Vec::<String>::new()));
        assert_eq!(
            parse_input_spec("src:.rs,.toml"),
            ("src", vec![String::from(".rs"), String::from(".toml")])
        );
        assert_eq!(safe_cache_filename("lint/fast"), "lint_fast.json");
        assert_eq!(safe_cache_filename("a//b"), "a_b.json");
        assert_eq!(safe_cache_filename("..."), "gate.json");
        write_cache_atomic(Path::new("/"), &JsonValue::Null);
        assert!(!parse_truthy_env(None));
        assert!(!parse_truthy_env(Some("0")));
        assert!(parse_truthy_env(Some("1")));
        let _ = gate_cache_bypassed();

        let dir = temp_dir("flow");
        let _ = fs::create_dir_all(dir.join("src/sub"));
        let _ = fs::create_dir_all(dir.join("src/sub2"));
        let _ = fs::create_dir_all(dir.join("src/target"));
        let _ = fs::write(dir.join("src/a.rs"), "fn a() {}\n");
        let _ = fs::write(dir.join("src/sub/c.rs"), "fn c() {}\n");
        let _ = fs::write(dir.join("src/sub2/d.rs"), "fn d() {}\n");
        let _ = fs::write(dir.join("src/b.txt"), "skip\n");
        let _ = fs::write(dir.join("src/target/ign.rs"), "ign\n");
        #[cfg(unix)]
        {
            let _ = std::os::unix::fs::symlink(dir.join("src/a.rs"), dir.join("src/link.rs"));
        }

        let report = dir.join("timing.jsonl");
        let opts = GateCacheOptions {
            root: dir.clone(),
            cache_dir: dir.join(DEFAULT_CACHE_DIR),
            key: String::from("lint"),
            inputs: vec![
                String::from("src:.rs"),
                String::from("src/b.txt"),
                String::from("missing_path"),
            ],
            env_vars: vec![String::from("PATH")],
            version_cmds: vec![
                String::from("true"),
                String::from("__ratchet_no_such_ver__"),
                String::new(),
            ],
            tools: Vec::new(),
            required_outputs: Vec::new(),
            write_ok: None,
            report: Some(report.clone()),
            command: vec![
                String::from("sh"),
                String::from("-c"),
                String::from("echo ok-out; echo ok-err >&2"),
            ],
            verdict_shadow: false,
        };

        // Bypass mode
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_gate_cache_with_bypass(&opts, true, &mut out, &mut err),
            0
        );
        assert_eq!(String::from_utf8_lossy(&out).trim(), "ok-out");
        assert_eq!(String::from_utf8_lossy(&err).trim(), "ok-err");

        // Miss then hit
        out.clear();
        err.clear();
        assert_eq!(
            run_gate_cache_with_bypass(&opts, false, &mut out, &mut err),
            0
        );
        assert!(dir.join(DEFAULT_CACHE_DIR).join("v1/verdicts").is_dir());

        let mut empty_cone = Vec::new();
        append_entries_cone(
            &[(String::from("missing"), dir.join("missing"))],
            &BTreeMap::new(),
            &mut BTreeMap::new(),
            0,
            0,
            &mut empty_cone,
        );
        assert_eq!(empty_cone, Vec::<(String, String)>::new());
        // Seed a valid stat entry so load_prior_stat, serialize_stat_entries, and stat-hit path are covered
        assert!(
            fs::symlink_metadata(dir.join("src/a.rs")).is_ok_and(|meta| {
                let (ino, size, mtime_ns, ctime_ns) = lstat_tuple(&meta);
                let future_ns = mtime_ns.max(ctime_ns) + 5_000_000_000;
                let (d0, next0) = compute_inputs_digest_at(
                    &dir,
                    &[String::from("src/a.rs")],
                    &BTreeMap::new(),
                    future_ns,
                );
                assert_ne!(d0, "");
                assert!(next0.contains_key("src/a.rs"));
                let serialized = serialize_stat_entries(next0);
                assert_eq!(serialized.len(), 1);
                let mut prior = BTreeMap::new();
                prior.insert(
                    String::from("src/a.rs"),
                    FileStatEntry {
                        ino,
                        size,
                        mtime_ns,
                        ctime_ns,
                        digest: sha256_hex(b"fn a() {}\n"),
                    },
                );
                let (d1, next1) = compute_inputs_digest(&dir, &[String::from("src/a.rs")], &prior);
                assert_ne!(d1, "");
                assert!(next1.contains_key("src/a.rs"));
                let stat_json = JsonValue::Object(vec![(
                    String::from("stat"),
                    JsonValue::Object(vec![
                        (
                            String::from("src/a.rs"),
                            JsonValue::Array(vec![
                                JsonValue::U64(ino),
                                JsonValue::U64(size),
                                JsonValue::I64(i64::try_from(mtime_ns).unwrap_or(0)),
                                JsonValue::I64(i64::try_from(ctime_ns).unwrap_or(0)),
                                JsonValue::Str(sha256_hex(b"fn a() {}\n")),
                            ]),
                        ),
                        (String::from("bad1"), JsonValue::Null),
                        (
                            String::from("bad2"),
                            JsonValue::Array(vec![JsonValue::U64(1)]),
                        ),
                        (
                            String::from("bad3"),
                            JsonValue::Array(vec![
                                JsonValue::Null,
                                JsonValue::Null,
                                JsonValue::Null,
                                JsonValue::Null,
                                JsonValue::Null,
                            ]),
                        ),
                    ]),
                )]);
                assert_eq!(load_prior_stat(&stat_json).len(), 1);
                true
            })
        );

        // Hit replays stdout & stderr
        out.clear();
        err.clear();
        assert_eq!(
            run_gate_cache_with_bypass(&opts, false, &mut out, &mut err),
            0
        );
        assert_eq!(String::from_utf8_lossy(&out).trim(), "ok-out");
        assert_eq!(String::from_utf8_lossy(&err).trim(), "ok-err");

        // Hit with empty stdout & stderr and unwritable report path
        let mut quiet_opts = opts.clone();
        quiet_opts.key = String::from("quiet");
        quiet_opts.command = vec![String::from("true")];
        quiet_opts.report = Some(PathBuf::from("/"));
        assert_eq!(
            run_gate_cache_with_bypass(&quiet_opts, false, &mut out, &mut err),
            0
        );
        assert_eq!(
            run_gate_cache_with_bypass(&quiet_opts, false, &mut out, &mut err),
            0
        );

        // Failing command removes cache
        let mut bad_opts = opts.clone();
        bad_opts.command = vec![String::from("false")];
        assert_eq!(
            run_gate_cache_with_bypass(&bad_opts, false, &mut out, &mut err),
            1
        );
        assert!(!dir.join(DEFAULT_CACHE_DIR).join("stat/lint.json").exists());

        // Shadow mode agrees when live passes and reports CONTRADICTION (exit 2) when poisoned
        let mut shadow_opts = opts.clone();
        shadow_opts.key = String::from("shadow-gate");
        shadow_opts.verdict_shadow = true;
        shadow_opts.command = vec![
            String::from("sh"),
            String::from("-c"),
            String::from("if [ -f fail.flag ]; then exit 1; else echo ok; fi"),
        ];
        out.clear();
        err.clear();
        assert_eq!(
            run_gate_cache_with_bypass(&shadow_opts, false, &mut out, &mut err),
            0
        );
        assert_eq!(
            run_gate_cache_with_bypass(&shadow_opts, false, &mut out, &mut err),
            0
        );
        let _ = fs::write(dir.join("fail.flag"), "boom\n");
        out.clear();
        err.clear();
        assert_eq!(
            run_gate_cache_with_bypass(&shadow_opts, false, &mut out, &mut err),
            2
        );
        assert!(String::from_utf8_lossy(&err).contains("CONTRADICTION:"));
        let _ = fs::remove_file(dir.join("fail.flag"));

        // Missing binary and empty command
        let mut miss_opts = opts.clone();
        miss_opts.command = vec![String::from("__ratchet_no_such_bin__")];
        miss_opts.report = None;
        assert_eq!(run_gate_cache(&miss_opts, &mut out, &mut err), 127);

        let mut empty_opts = opts;
        empty_opts.command = Vec::new();
        assert_eq!(
            run_gate_cache_with_bypass(&empty_opts, true, &mut out, &mut err),
            2
        );

        let timing = fs::read_to_string(&report).unwrap_or_default();
        assert!(timing.contains("\"outcome\":\"bypass\""));
        assert!(timing.contains("\"outcome\":\"miss\""));
        assert!(timing.contains("\"outcome\":\"hit\""));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_cache_input_macros_and_tool_stamps() {
        let dir = temp_dir("macros-tools");
        let _ = fs::create_dir_all(dir.join("crates/demo/src"));
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::create_dir_all(dir.join("tests"));
        let _ = fs::write(dir.join("Cargo.toml"), "[workspace]\n");
        let _ = fs::write(dir.join("Cargo.lock"), "version = 3\n");
        let _ = fs::write(dir.join("crates/demo/Cargo.toml"), "[package]\n");
        let _ = fs::write(
            dir.join("crates/demo/src/lib.rs"),
            "pub fn v() -> i32 { 1 }\n",
        );
        let _ = fs::write(dir.join("src/main.rs"), "fn main() {}\n");
        let _ = fs::write(dir.join("package.json"), "{}\n");
        let _ = fs::write(dir.join("tsconfig.json"), "{}\n");
        let _ = fs::write(dir.join("src/app.ts"), "export const x = 1;\n");
        let _ = fs::write(dir.join("tests/app.test.tsx"), "export const t = 1;\n");

        assert_eq!(
            expand_input_specs(
                &dir,
                &[
                    String::from("@rust-workspace"),
                    String::from("@ts-check"),
                    String::from("README.md"),
                ]
            ),
            vec![
                String::from("Cargo.toml"),
                String::from("Cargo.lock"),
                String::from("crates:.rs,.toml"),
                String::from("src:.rs"),
                String::from("package.json"),
                String::from("tsconfig.json"),
                String::from("src:.ts,.tsx"),
                String::from("tests:.ts,.tsx"),
                String::from("README.md"),
            ]
        );
        let empty_dir = temp_dir("macros-empty");
        assert_eq!(
            expand_input_specs(
                &empty_dir,
                &[String::from("@rust-workspace"), String::from("@ts-check")]
            ),
            vec![
                String::from("Cargo.toml"),
                String::from("Cargo.lock"),
                String::from("package.json"),
                String::from("tsconfig.json"),
            ]
        );
        let _ = fs::remove_dir_all(&empty_dir);

        let (d1, _) =
            compute_inputs_digest(&dir, &[String::from("@rust-workspace")], &BTreeMap::new());
        let _ = fs::write(
            dir.join("crates/demo/src/lib.rs"),
            "pub fn v() -> i32 { 2 }\n",
        );
        let (d2, _) =
            compute_inputs_digest(&dir, &[String::from("@rust-workspace")], &BTreeMap::new());
        assert_ne!(d1, d2);

        let (ts1, _) = compute_inputs_digest(&dir, &[String::from("@ts-check")], &BTreeMap::new());
        let _ = fs::write(dir.join("tests/app.test.tsx"), "export const t = 2;\n");
        let (ts2, _) = compute_inputs_digest(&dir, &[String::from("@ts-check")], &BTreeMap::new());
        assert_ne!(ts1, ts2);

        let tool_script = dir.join("bin/mytool.sh");
        write_exec_script(&tool_script, "#!/bin/sh\necho mytool 1.0\n");

        let dir_tool = dir.join("dir-tool");
        let _ = fs::create_dir_all(&dir_tool);
        let dir_tool_s = dir_tool.to_string_lossy().into_owned();
        let specs = [
            String::from("@sh"),
            String::from("bin/mytool.sh"),
            tool_script.to_string_lossy().into_owned(),
            String::from("@__ratchet_no_such_tool__"),
            dir_tool_s,
            String::new(),
        ];
        let stamps_v1 = tool_digests(&dir, &specs);
        assert_eq!(stamps_v1.len(), 6);
        write_exec_script(&tool_script, "#!/bin/sh\necho mytool 2.0-upgraded\n");
        let stamps_v2 = tool_digests(&dir, &specs);
        assert_ne!(stamps_v1, stamps_v2);
        let _ = fs::remove_dir_all(&dir);
    }

    fn write_exec_script(path: &Path, body: &str) {
        let _ = path.parent().map(fs::create_dir_all);
        let seq = GC_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("sh.tmp.{}.{seq}", std::process::id()));
        let _ = fs::write(&tmp, body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
        }
        let _ = fs::rename(&tmp, path);
    }

    #[test]
    fn shared_common_dir_and_expanded_rust_workspace_work() {
        let dir = temp_dir("common-and-rust-ws");
        assert!(!default_gate_cache_dir(&dir).starts_with(&dir));

        let run_git = |cwd: &Path, args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status();
            assert!(status.is_ok_and(|s| s.success()));
        };
        run_git(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::write(dir.join("Cargo.toml"), "[workspace]\n");
        let _ = fs::write(dir.join("Cargo.lock"), "version = 3\n");
        let _ = fs::write(dir.join("clippy.toml"), "msrv = \"1.85\"\n");
        let _ = fs::write(dir.join("rust-toolchain.toml"), "[toolchain]\n");
        let _ = fs::create_dir_all(dir.join(".cargo"));
        let _ = fs::write(dir.join(".cargo/config.toml"), "[build]\n");
        let _ = fs::create_dir_all(dir.join("crates/a/src"));
        let _ = fs::write(dir.join("crates/a/clippy.toml"), "msrv = \"1.85\"\n");
        let _ = fs::write(dir.join("crates/a/src/lib.rs"), "pub fn a() {}\n");
        let _ = fs::create_dir_all(dir.join("tools/xtask/src"));
        let _ = fs::write(dir.join("tools/xtask/src/main.rs"), "fn main() {}\n");
        let _ = fs::create_dir_all(dir.join(".sqlx"));
        let _ = fs::write(dir.join(".sqlx/query-1.json"), "{}\n");
        let _ = fs::create_dir_all(dir.join("contracts"));
        let _ = fs::write(dir.join("contracts/openapi.v1.json"), "{\"v\":1}\n");
        run_git(&dir, &["add", "."]);
        run_git(&dir, &["commit", "-q", "-m", "init"]);

        let expanded = expand_input_specs(&dir, &[String::from("@rust-workspace")]);
        for expected in [
            "clippy.toml",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            "crates:.rs,.toml",
            "tools:.rs,.toml",
            ".sqlx",
            "contracts:.json",
        ] {
            assert!(expanded.contains(&String::from(expected)), "{expected}");
        }

        let (base_digest, _) =
            compute_inputs_digest(&dir, &[String::from("@rust-workspace")], &BTreeMap::new());
        let _ = fs::write(dir.join("contracts/openapi.v1.json"), "{\"v\":2}\n");
        let (after_contract, _) =
            compute_inputs_digest(&dir, &[String::from("@rust-workspace")], &BTreeMap::new());
        assert_ne!(base_digest, after_contract);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn direct_pnpm_exec_resolution_and_cross_worktree_cache_hit_work() {
        let dir = temp_dir("pnpm-and-wt-cache");
        let run_git = |cwd: &Path, args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(cwd)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .status();
            assert!(status.is_ok_and(|s| s.success()));
        };
        run_git(&dir, &["init", "-q", "-b", "main"]);
        let _ = fs::write(dir.join("Cargo.toml"), "[workspace]\n");
        run_git(&dir, &["add", "."]);
        run_git(&dir, &["commit", "-q", "-m", "init"]);

        let wt = temp_dir("common-wt");
        let _ = fs::remove_dir_all(&wt);
        run_git(
            &dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/wt",
                &wt.to_string_lossy(),
            ],
        );
        let shared_dir_a = default_gate_cache_dir(&dir);
        let shared_dir_b = default_gate_cache_dir(&wt);
        assert_eq!(shared_dir_a, shared_dir_b);
        assert!(!shared_dir_a.starts_with(&dir));

        let direct_tool = dir.join("node_modules/.bin/fast-lint");
        write_exec_script(&direct_tool, "#!/bin/sh\necho direct:$1\n");
        let words = |s: &str| -> Vec<String> { s.split_whitespace().map(str::to_owned).collect() };
        assert_eq!(
            resolve_direct_command(&dir, &words("pnpm exec fast-lint ok"))[0],
            direct_tool.to_string_lossy()
        );
        assert_eq!(
            resolve_direct_command(&dir, &words("pnpm --silent exec fast-lint"))[0],
            direct_tool.to_string_lossy()
        );
        assert_eq!(
            resolve_direct_command(&dir, &words("pnpm exec no-such-local-tool"))[0],
            "pnpm"
        );

        let counter = dir.join("shared-runs.txt");
        let opts_a = GateCacheOptions {
            root: dir.clone(),
            cache_dir: temp_dir("shared-wt-cache"),
            key: String::from("shared-rust"),
            inputs: vec![String::from("Cargo.toml")],
            env_vars: Vec::new(),
            version_cmds: Vec::new(),
            tools: vec![String::from("@sh")],
            required_outputs: Vec::new(),
            write_ok: None,
            report: None,
            command: vec![
                String::from("sh"),
                String::from("-c"),
                format!("echo run >> '{}'", counter.display()),
            ],
            verdict_shadow: false,
        };
        let mut opts_b = opts_a.clone();
        opts_b.root = wt.clone();
        let shared_cleanup = opts_a.cache_dir.clone();

        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_gate_cache_with_bypass(&opts_a, false, &mut out, &mut err),
            0
        );
        assert_eq!(
            run_gate_cache_with_bypass(&opts_b, false, &mut out, &mut err),
            0
        );
        assert_eq!(
            fs::read_to_string(&counter)
                .unwrap_or_default()
                .lines()
                .count(),
            1
        );

        let _ = fs::remove_dir_all(&shared_cleanup);
        let _ = fs::remove_dir_all(&wt);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gate_cache_required_outputs_write_ok_and_tool_invalidation() {
        let dir = temp_dir("ext-flow");
        let tool_script = dir.join("bin/mytool.sh");
        write_exec_script(&tool_script, "#!/bin/sh\necho mytool 1.0\n");

        let report = dir.join("ext-timing.jsonl");
        let counter_file = dir.join("runs.txt");
        let req_rel = PathBuf::from("dist/out.txt");
        let req_abs = dir.join("abs-out.txt");
        let ok_rel = PathBuf::from("markers/pass.ok");
        let opts = GateCacheOptions {
            root: dir.clone(),
            cache_dir: dir.join(DEFAULT_CACHE_DIR),
            key: String::from("ext-gate"),
            inputs: vec![String::from("@rust-workspace")],
            env_vars: Vec::new(),
            version_cmds: Vec::new(),
            tools: vec![String::from("bin/mytool.sh")],
            required_outputs: vec![req_rel.clone(), req_abs.clone()],
            write_ok: Some(ok_rel.clone()),
            report: Some(report),
            command: vec![
                String::from("sh"),
                String::from("-c"),
                format!(
                    "mkdir -p dist && echo built > dist/out.txt && echo built > '{}' && echo run >> '{}'",
                    req_abs.display(),
                    counter_file.display()
                ),
            ],
            verdict_shadow: false,
        };

        let run_count = || {
            fs::read_to_string(&counter_file)
                .unwrap_or_default()
                .lines()
                .count()
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            run_gate_cache_with_bypass(&opts, false, &mut out, &mut err),
            0
        );
        assert_eq!(
            fs::read_to_string(dir.join(&ok_rel)).unwrap_or_default(),
            "ok\n"
        );
        assert_eq!(run_count(), 1);

        let _ = fs::remove_file(dir.join(&ok_rel));
        assert_eq!(
            run_gate_cache_with_bypass(&opts, false, &mut out, &mut err),
            0
        );
        assert_eq!(
            fs::read_to_string(dir.join(&ok_rel)).unwrap_or_default(),
            "ok\n"
        );
        assert_eq!(run_count(), 1);

        let _ = fs::remove_file(dir.join(&req_rel));
        assert_eq!(
            run_gate_cache_with_bypass(&opts, false, &mut out, &mut err),
            0
        );
        assert!(dir.join(&req_rel).is_file());
        assert_eq!(run_count(), 2);

        write_exec_script(&tool_script, "#!/bin/sh\necho mytool 3.0-next\n");
        assert_eq!(
            run_gate_cache_with_bypass(&opts, false, &mut out, &mut err),
            0
        );
        assert_eq!(run_count(), 3);

        let ok_abs = dir.join("abs-bypass.ok");
        let mut bypass_opts = opts;
        bypass_opts.write_ok = Some(ok_abs.clone());
        assert_eq!(
            run_gate_cache_with_bypass(&bypass_opts, true, &mut out, &mut err),
            0
        );
        assert_eq!(fs::read_to_string(&ok_abs).unwrap_or_default(), "ok\n");
        let missing_stamps = tool_digests(
            Path::new("/nonexistent/ratchet-gc-test"),
            &[String::from("missing_tool_xyz")],
        );
        assert_eq!(missing_stamps.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
