use crate::runner::CommandOutput;
use crate::workspace::{resolve_local_or_path_tool, resolve_node_tool_binary};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::{CACHE_SAVE_SEQ, execute_program_streaming};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DirtyCommandPlan {
    Full,
    Direct {
        bin: PathBuf,
        args: Vec<String>,
        narrowed: bool,
    },
    StagedGitleaks {
        bin: PathBuf,
        prefix_args: Vec<String>,
        use_source_flag: bool,
        files: Vec<String>,
    },
}

impl DirtyCommandPlan {
    pub(super) const fn is_narrowed(&self) -> bool {
        match self {
            Self::Full => false,
            Self::Direct { narrowed, .. } => *narrowed,
            Self::StagedGitleaks { .. } => true,
        }
    }
}

pub(super) struct StagedDirtyDir {
    pub(super) path: PathBuf,
}

impl Drop for StagedDirtyDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn has_shell_metachars(command: &str) -> bool {
    command.bytes().any(|b| {
        matches!(
            b,
            b';' | b'&' | b'|' | b'>' | b'<' | b'$' | b'`' | b'\n' | b'\'' | b'"'
        )
    })
}

fn safe_existing_rel_files(cwd: &Path, changed: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in changed {
        let norm = raw.trim().trim_start_matches("./").replace('\\', "/");
        if norm.is_empty() || norm.starts_with('/') || norm.split('/').any(|seg| seg == "..") {
            continue;
        }
        if cwd.join(&norm).is_file() {
            out.push(norm);
        }
    }
    out
}

fn safe_cli_rel_path(rel: &str) -> String {
    if rel.starts_with('-') {
        format!("./{rel}")
    } else {
        rel.to_owned()
    }
}

pub(super) fn normalize_rust_edition(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "2024" => Some("2024"),
        "2021" => Some("2021"),
        "2018" => Some("2018"),
        "2015" => Some("2015"),
        _ => None,
    }
}

fn cargo_toml_workspace_edition(path: &Path) -> Option<&'static str> {
    let raw = fs::read_to_string(path).ok()?;
    let parsed = crate::toml::parse_toml(&raw).ok()?;
    let ed = parsed
        .get("workspace")
        .and_then(crate::toml::TomlValue::as_table)
        .and_then(|w| w.get("package"))
        .and_then(crate::toml::TomlValue::as_table)
        .and_then(|p| p.get("edition"))
        .and_then(crate::toml::TomlValue::as_str)?;
    normalize_rust_edition(ed)
}

fn cargo_toml_manifest_edition(cwd: &Path, manifest: &Path) -> Option<&'static str> {
    let raw = fs::read_to_string(manifest).ok()?;
    let parsed = crate::toml::parse_toml(&raw).ok()?;
    if let Some(ed_val) = parsed
        .get("package")
        .and_then(crate::toml::TomlValue::as_table)
        .and_then(|pkg| pkg.get("edition"))
    {
        return ed_val
            .as_str()
            .and_then(normalize_rust_edition)
            .or_else(|| {
                (ed_val
                    .as_table()
                    .and_then(|t| t.get("workspace"))
                    .and_then(crate::toml::TomlValue::as_bool)
                    == Some(true))
                .then(|| cargo_toml_workspace_edition(&cwd.join("Cargo.toml")).unwrap_or("2021"))
            });
    }
    cargo_toml_workspace_edition(manifest)
}

pub(super) fn detect_rust_edition_for_file(cwd: &Path, rel_file: &str) -> &'static str {
    let mut cur = cwd.join(rel_file).parent().map(Path::to_path_buf);
    while let Some(dir) = cur {
        let manifest = dir.join("Cargo.toml");
        if manifest.is_file()
            && let Some(ed) = cargo_toml_manifest_edition(cwd, &manifest)
        {
            return ed;
        }
        if dir == cwd {
            break;
        }
        cur = dir
            .parent()
            .filter(|p| p.starts_with(cwd))
            .map(Path::to_path_buf);
    }
    cargo_toml_workspace_edition(&cwd.join("Cargo.toml")).unwrap_or("2021")
}

pub(super) fn detect_uniform_rust_edition(cwd: &Path, rs_files: &[String]) -> Option<&'static str> {
    let first = rs_files.first()?;
    let edition = detect_rust_edition_for_file(cwd, first);
    if rs_files
        .iter()
        .skip(1)
        .all(|f| detect_rust_edition_for_file(cwd, f) == edition)
    {
        Some(edition)
    } else {
        None
    }
}

pub(super) fn link_or_copy(src: &Path, dst: &Path) {
    let is_symlink = fs::symlink_metadata(src).is_ok_and(|m| m.file_type().is_symlink());
    if is_symlink || fs::hard_link(src, dst).is_err() {
        let _ = fs::copy(src, dst);
    }
}

pub(super) fn stage_hardlinked_files(cwd: &Path, files: &[String]) -> StagedDirtyDir {
    let seq = CACHE_SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage = std::env::temp_dir().join(format!(
        "ratchet-gitleaks-stage-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&stage);
    for cfg_name in [".gitleaks.toml", ".gitleaksignore"] {
        let src = cwd.join(cfg_name);
        if src.is_file() {
            let _ = fs::copy(&src, stage.join(cfg_name));
        }
    }
    for rel in files {
        let src = cwd.join(rel);
        let dst = stage.join(rel);
        let _ = dst.parent().map(fs::create_dir_all);
        link_or_copy(&src, &dst);
    }
    StagedDirtyDir { path: stage }
}

fn is_biome_batchable_ext(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "css" | "json" | "jsonc"
            )
        })
}

fn path_matches_target_scope(rel: &str, targets: &[String]) -> bool {
    if targets.is_empty() {
        return true;
    }
    targets.iter().any(|target| {
        let norm = target.trim().trim_start_matches("./").trim_end_matches('/');
        norm.is_empty() || norm == "." || rel == norm || rel.starts_with(&format!("{norm}/"))
    })
}

fn norm_watched_rel(raw: &str) -> String {
    raw.trim().trim_start_matches("./").replace('\\', "/")
}

fn parse_biome_check_rest(rest: &[&str]) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let mut flags = Vec::new();
    let mut targets = Vec::new();
    let mut watched_cfg = Vec::new();
    let mut i = 0;
    let mut after_sep = false;
    while let Some(&tok) = rest.get(i) {
        if after_sep {
            targets.push(tok.to_owned());
            i += 1;
            continue;
        }
        if tok == "--" {
            after_sep = true;
            i += 1;
            continue;
        }
        if !tok.starts_with('-') {
            targets.push(tok.to_owned());
            i += 1;
            continue;
        }
        if let Some((key, val)) = tok.split_once('=') {
            if matches!(
                key,
                "--stdin-file-path" | "--since" | "--staged" | "--changed"
            ) {
                return None;
            }
            if key == "--config-path" {
                watched_cfg.push(norm_watched_rel(val));
            }
            flags.push(tok.to_owned());
            i += 1;
            continue;
        }
        if matches!(
            tok,
            "--config-path"
                | "--diagnostic-level"
                | "--max-diagnostics"
                | "--reporter"
                | "--colors"
                | "--indent-style"
                | "--indent-width"
                | "--line-ending"
                | "--line-width"
                | "--log-level"
                | "--log-kind"
        ) {
            let val = *rest.get(i + 1)?;
            if tok == "--config-path" {
                watched_cfg.push(norm_watched_rel(val));
            }
            flags.push(tok.to_owned());
            flags.push(val.to_owned());
            i += 2;
            continue;
        }
        if matches!(
            tok,
            "--write"
                | "--unsafe"
                | "--no-errors-on-unmatched"
                | "--error-on-warnings"
                | "--formatter-enabled"
                | "--linter-enabled"
                | "--assist-enabled"
                | "--files-ignore-unknown"
                | "--verbose"
        ) {
            flags.push(tok.to_owned());
            i += 1;
            continue;
        }
        return None;
    }
    Some((flags, targets, watched_cfg))
}

fn parse_gitleaks_rest(rest: &[&str]) -> Option<(Vec<String>, Vec<String>, Vec<String>)> {
    let mut flags = Vec::new();
    let mut targets = Vec::new();
    let mut watched_cfg = Vec::new();
    let mut i = 0;
    while let Some(&tok) = rest.get(i) {
        if !tok.starts_with('-') {
            targets.push(tok.to_owned());
            i += 1;
            continue;
        }
        if matches!(tok, "-s" | "--source") {
            let val = *rest.get(i + 1)?;
            targets.push(val.to_owned());
            i += 2;
            continue;
        }
        if let Some((key, val)) = tok.split_once('=') {
            if matches!(key, "-s" | "--source") {
                targets.push(val.to_owned());
                i += 1;
                continue;
            }
            if matches!(
                key,
                "-c" | "--config"
                    | "-b"
                    | "--baseline-path"
                    | "--gitleaks-ignore-path"
                    | "-f"
                    | "--report-format"
                    | "-r"
                    | "--report-path"
                    | "--exit-code"
                    | "--log-level"
                    | "--max-target-megabytes"
                    | "--redact"
            ) {
                if matches!(
                    key,
                    "-c" | "--config" | "-b" | "--baseline-path" | "--gitleaks-ignore-path"
                ) {
                    watched_cfg.push(norm_watched_rel(val));
                }
                flags.push(tok.to_owned());
                i += 1;
                continue;
            }
            return None;
        }
        if matches!(
            tok,
            "-c" | "--config"
                | "-b"
                | "--baseline-path"
                | "--gitleaks-ignore-path"
                | "-f"
                | "--report-format"
                | "-r"
                | "--report-path"
                | "--exit-code"
                | "--log-level"
                | "--max-target-megabytes"
        ) {
            let val = *rest.get(i + 1)?;
            if matches!(
                tok,
                "-c" | "--config" | "-b" | "--baseline-path" | "--gitleaks-ignore-path"
            ) {
                watched_cfg.push(norm_watched_rel(val));
            }
            flags.push(tok.to_owned());
            flags.push(val.to_owned());
            i += 2;
            continue;
        }
        if matches!(
            tok,
            "--no-git"
                | "-v"
                | "--verbose"
                | "--redact"
                | "--no-banner"
                | "--no-color"
                | "--follow-symlinks"
                | "--ignore-gitleaks-allow"
        ) {
            flags.push(tok.to_owned());
            i += 1;
            continue;
        }
        return None;
    }
    Some((flags, targets, watched_cfg))
}

fn try_direct_pnpm_exec(command: &str, cwd: &Path) -> Option<(PathBuf, Vec<String>)> {
    let parts: Vec<&str> = command.split_whitespace().collect();
    let (tool, rest) = match parts.as_slice() {
        ["pnpm", "exec", tool, rest @ ..] if !tool.starts_with('-') => (*tool, rest),
        ["pnpm", "-s" | "--silent", "exec", tool, rest @ ..] if !tool.starts_with('-') => {
            (*tool, rest)
        }
        _ => return None,
    };
    let bin = resolve_node_tool_binary(cwd, tool)?;
    Some((bin, rest.iter().map(|s| (*s).to_owned()).collect()))
}

fn any_watched_changed(changed: &[String], exact_names: &[&str], extra_rel: &[String]) -> bool {
    changed.iter().any(|raw| {
        let norm = norm_watched_rel(raw);
        Path::new(&norm)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| exact_names.contains(&name))
            || extra_rel.iter().any(|cfg| cfg == &norm)
    })
}

fn try_plan_dirty_rustfmt(
    parts: &[&str],
    cwd: &Path,
    changed: &[String],
    existing: &[String],
) -> Option<DirtyCommandPlan> {
    let ["cargo", "fmt", rest @ ..] = parts else {
        return None;
    };
    if !rest.contains(&"--check")
        || !rest
            .iter()
            .all(|tok| matches!(*tok, "--all" | "--check" | "--"))
        || any_watched_changed(
            changed,
            &["Cargo.toml", "rustfmt.toml", ".rustfmt.toml"],
            &[],
        )
    {
        return None;
    }
    let rs_files: Vec<String> = existing
        .iter()
        .filter(|p| Path::new(p).extension().is_some_and(|e| e == "rs"))
        .cloned()
        .collect();
    let edition = detect_uniform_rust_edition(cwd, &rs_files)?;
    let bin = resolve_local_or_path_tool(cwd, "rustfmt")?;
    let mut args = vec![
        String::from("--edition"),
        String::from(edition),
        String::from("--check"),
        String::from("--"),
    ];
    args.extend(rs_files.iter().map(|f| safe_cli_rel_path(f)));
    Some(DirtyCommandPlan::Direct {
        bin,
        args,
        narrowed: true,
    })
}

fn try_plan_dirty_biome(
    parts: &[&str],
    cwd: &Path,
    changed: &[String],
    existing: &[String],
) -> Option<DirtyCommandPlan> {
    let (["biome", "check", rest @ ..]
    | ["pnpm", "exec", "biome", "check", rest @ ..]
    | [
        "pnpm",
        "-s" | "--silent",
        "exec",
        "biome",
        "check",
        rest @ ..,
    ]) = parts
    else {
        return None;
    };
    let (extra_flags, targets, watched_cfg) = parse_biome_check_rest(rest)?;
    if any_watched_changed(
        changed,
        &["biome.json", "biome.jsonc", "package.json"],
        &watched_cfg,
    ) {
        return None;
    }
    let web_files: Vec<String> = existing
        .iter()
        .filter(|p| is_biome_batchable_ext(p) && path_matches_target_scope(p, &targets))
        .cloned()
        .collect();
    if web_files.is_empty() {
        return None;
    }
    let bin = resolve_local_or_path_tool(cwd, "biome")?;
    let mut args = vec![String::from("check")];
    args.extend(extra_flags);
    args.push(String::from("--"));
    args.extend(web_files.iter().map(|f| safe_cli_rel_path(f)));
    Some(DirtyCommandPlan::Direct {
        bin,
        args,
        narrowed: true,
    })
}

fn try_plan_dirty_gitleaks(
    parts: &[&str],
    cwd: &Path,
    changed: &[String],
    existing: &[String],
) -> Option<DirtyCommandPlan> {
    let (use_source_flag, rest) = match parts {
        ["gitleaks", "dir", rest @ ..] => (false, rest),
        ["gitleaks", "detect", rest @ ..] if rest.contains(&"--no-git") => (true, rest),
        _ => return None,
    };
    let (extra_flags, targets, watched_cfg) = parse_gitleaks_rest(rest)?;
    if any_watched_changed(
        changed,
        &[".gitleaks.toml", ".gitleaksignore"],
        &watched_cfg,
    ) {
        return None;
    }
    let scoped_files: Vec<String> = existing
        .iter()
        .filter(|p| path_matches_target_scope(p, &targets))
        .cloned()
        .collect();
    if scoped_files.is_empty() {
        return None;
    }
    let bin = resolve_local_or_path_tool(cwd, "gitleaks")?;
    let mut prefix_args = vec![String::from(if use_source_flag { "detect" } else { "dir" })];
    prefix_args.extend(extra_flags);
    Some(DirtyCommandPlan::StagedGitleaks {
        bin,
        prefix_args,
        use_source_flag,
        files: scoped_files,
    })
}

pub(super) fn plan_dirty_command(
    command: &str,
    cwd: &Path,
    changed: &[String],
) -> DirtyCommandPlan {
    if has_shell_metachars(command) {
        return DirtyCommandPlan::Full;
    }
    let parts: Vec<&str> = command.split_whitespace().collect();
    let existing = safe_existing_rel_files(cwd, changed);
    if !existing.is_empty()
        && let Some(plan) = try_plan_dirty_rustfmt(&parts, cwd, changed, &existing)
            .or_else(|| try_plan_dirty_biome(&parts, cwd, changed, &existing))
            .or_else(|| try_plan_dirty_gitleaks(&parts, cwd, changed, &existing))
    {
        return plan;
    }
    if let Some((bin, args)) = try_direct_pnpm_exec(command, cwd) {
        return DirtyCommandPlan::Direct {
            bin,
            args,
            narrowed: false,
        };
    }
    DirtyCommandPlan::Full
}

pub(super) fn execute_planned_gate_streaming(
    plan: DirtyCommandPlan,
    command: &str,
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    match plan {
        DirtyCommandPlan::Direct { bin, args, .. } => {
            let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let prog = bin.to_string_lossy();
            execute_program_streaming(&prog, &arg_refs, cwd, on_chunk)
        }
        DirtyCommandPlan::StagedGitleaks {
            bin,
            mut prefix_args,
            use_source_flag,
            files,
        } => {
            let staged = stage_hardlinked_files(cwd, &files);
            let staged_str = staged.path.to_string_lossy().into_owned();
            if use_source_flag {
                prefix_args.push(String::from("--source"));
            }
            prefix_args.push(staged_str);
            let arg_refs: Vec<&str> = prefix_args.iter().map(String::as_str).collect();
            let prog = bin.to_string_lossy();
            execute_program_streaming(&prog, &arg_refs, cwd, on_chunk)
        }
        DirtyCommandPlan::Full => {
            execute_program_streaming("bash", &["-euo", "pipefail", "-c", command], cwd, on_chunk)
        }
    }
}

pub fn execute_gate_streaming_with_changed(
    command: &str,
    cwd: &Path,
    changed: &[String],
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    let plan = plan_dirty_command(command, cwd, changed);
    execute_planned_gate_streaming(plan, command, cwd, on_chunk)
}

pub fn execute_gate_streaming(
    command: &str,
    cwd: &Path,
    on_chunk: &mut dyn FnMut(&str, &str),
) -> CommandOutput {
    execute_gate_streaming_with_changed(command, cwd, &[], on_chunk)
}
