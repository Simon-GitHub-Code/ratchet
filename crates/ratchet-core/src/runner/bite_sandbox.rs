use crate::config::glob_matches;
use crate::crypto::sha256_hex;
use crate::git::git_dirs;
use crate::json::{JsonValue, parse_json};
use std::collections::BTreeSet;
use std::fs;
#[cfg(unix)]
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use super::CommandExecutor;
use super::bite::{
    BiteFault, BiteSpec, build_bite_shell_command, format_bite_output_tail, io_err,
    mini_regex_replace_first,
};

const SLOT_ORIGIN_MARKER: &str = ".ratchet-slot-origin";

fn should_skip_sandbox_entry(rel: &str, name: &str) -> bool {
    matches!(
        name,
        ".git" | "target" | ".venv" | "venv" | "node_modules" | SLOT_ORIGIN_MARKER
    ) || matches!(rel, ".ratchet/ratchetd.sock" | ".ratchet/ratchetd.pid")
        || (rel.starts_with(".ratchet/")
            && Path::new(name).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("lock") || ext.eq_ignore_ascii_case("jsonl")
            }))
}

fn remove_any_path(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_dir() {
            let _ = fs::remove_dir_all(path);
        } else {
            let _ = fs::remove_file(path);
        }
    }
}

fn sync_tree_rel(root: &Path, src: &Path, dst: &Path) -> Result<(), String> {
    if !dst.is_dir() {
        remove_any_path(dst);
    }
    fs::create_dir_all(dst).map_err(io_err)?;
    let entries = fs::read_dir(src).map_err(io_err)?;
    let mut keep_names = BTreeSet::new();
    let mut pairs = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy().into_owned();
        let from = entry.path();
        let rel = from
            .strip_prefix(root)
            .unwrap_or(&from)
            .to_string_lossy()
            .replace('\\', "/");
        if should_skip_sandbox_entry(&rel, &name) {
            continue;
        }
        keep_names.insert(name);
        pairs.push((from, dst.join(&file_name)));
    }
    for existing in fs::read_dir(dst).into_iter().flatten().flatten() {
        let file_name = existing.file_name();
        let name = file_name.to_string_lossy();
        let path = existing.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if !keep_names.contains(name.as_ref()) && !should_skip_sandbox_entry(&rel, &name) {
            remove_any_path(&path);
        }
    }
    for (from, to) in pairs {
        let meta = fs::symlink_metadata(&from).map_err(io_err)?;
        let ft = meta.file_type();
        if ft.is_dir() {
            sync_tree_rel(root, &from, &to)?;
        } else if ft.is_file() {
            let same = fs::symlink_metadata(&to)
                .ok()
                .filter(|m| m.file_type().is_file() && m.len() == meta.len())
                .and_then(|_| fs::read(&from).ok().zip(fs::read(&to).ok()))
                .is_some_and(|(a, b)| a == b);
            if !same {
                remove_any_path(&to);
                fs::copy(&from, &to).map_err(io_err)?;
            }
        } else if ft.is_symlink() {
            #[cfg(unix)]
            {
                let target = fs::read_link(&from).map_err(io_err)?;
                ensure_unix_symlink(&target, &to);
            }
        } else {
            remove_any_path(&to);
        }
    }
    Ok(())
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    sync_tree_rel(src, src, dst)
}

#[cfg(unix)]
fn ensure_unix_symlink(target: &Path, to: &Path) {
    if fs::symlink_metadata(to).is_ok_and(|m| m.file_type().is_symlink())
        && fs::read_link(to).ok().as_deref() == Some(target)
    {
        return;
    }
    remove_any_path(to);
    let _ = std::os::unix::fs::symlink(target, to);
}

#[cfg(unix)]
fn copy_regular_overwrite(from: &Path, to: &Path) {
    remove_any_path(to);
    let _ = fs::copy(from, to);
}

#[cfg(unix)]
fn copy_isolated_bin_dir(src_dir: &Path, dst_dir: &Path) {
    let _ = fs::create_dir_all(dst_dir);
    for entry in fs::read_dir(src_dir).into_iter().flatten().flatten() {
        let from = src_dir.join(entry.file_name());
        let to = dst_dir.join(entry.file_name());
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            let _ = fs::read_link(&from).map(|target| ensure_unix_symlink(&target, &to));
        } else {
            copy_regular_overwrite(&from, &to);
        }
    }
}

#[cfg(unix)]
fn isolate_pnpm_dir(src_dir: &Path, dst_dir: &Path) {
    let _ = fs::create_dir_all(dst_dir);
    for entry in fs::read_dir(src_dir).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let from = src_dir.join(&file_name);
        let to = dst_dir.join(&file_name);
        let ft = entry.file_type().ok();
        if file_name == "node_modules" && ft.is_some_and(|t| t.is_dir()) {
            link_dir_entries(from, &to, true);
        } else if ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn link_dir_entries(src_dir: PathBuf, dst_dir: &Path, recurse_scoped: bool) {
    let abs_src = fs::canonicalize(&src_dir).unwrap_or(src_dir);
    if !dst_dir.is_dir() {
        remove_any_path(dst_dir);
    }
    let _ = fs::create_dir_all(dst_dir);
    for entry in fs::read_dir(&abs_src).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let from = abs_src.join(&file_name);
        let to = dst_dir.join(&file_name);
        let ft = entry.file_type().ok();
        if recurse_scoped && name == ".bin" && ft.is_some_and(|t| t.is_dir()) {
            copy_isolated_bin_dir(&from, &to);
        } else if recurse_scoped && name == ".pnpm" && ft.is_some_and(|t| t.is_dir()) {
            isolate_pnpm_dir(&from, &to);
        } else if recurse_scoped && name.starts_with('.') && ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
        } else if recurse_scoped && name.starts_with('@') && ft.is_some_and(|t| t.is_dir()) {
            link_dir_entries(from, &to, false);
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn file_starts_with_shebang(path: &Path) -> bool {
    let mut buf = [0u8; 2];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok_and(|()| buf == *b"#!")
}

#[cfg(unix)]
pub(super) fn rewrite_venv_shebang(
    bytes: &[u8],
    src_raw: &str,
    src_abs: &str,
    dst_abs: &str,
) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"#!") {
        return None;
    }
    let split = bytes
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(bytes.len());
    let first_line = std::str::from_utf8(&bytes[..split]).ok()?;
    let rewritten = if first_line.contains(src_abs) {
        first_line.replacen(src_abs, dst_abs, 1)
    } else if first_line.contains(src_raw) {
        first_line.replacen(src_raw, dst_abs, 1)
    } else {
        return None;
    };
    let mut out = Vec::with_capacity(rewritten.len() + bytes.len() - split);
    out.extend_from_slice(rewritten.as_bytes());
    out.extend_from_slice(&bytes[split..]);
    Some(out)
}

#[cfg(unix)]
fn copy_venv_bin_file(from: &Path, to: &Path, src_raw: &str, src_abs: &str, dst_abs: &str) {
    copy_regular_overwrite(from, to);
    if file_starts_with_shebang(from) {
        let rewritten = fs::read(from)
            .ok()
            .and_then(|bytes| rewrite_venv_shebang(&bytes, src_raw, src_abs, dst_abs));
        if let Some(updated) = rewritten {
            let _ = fs::write(to, updated);
        }
    }
}

#[cfg(unix)]
fn isolate_venv_bin(src_bin: &Path, dst_bin: &Path, src_raw: &str, src_abs: &str, dst_abs: &str) {
    let _ = fs::create_dir_all(dst_bin);
    for entry in fs::read_dir(src_bin).into_iter().flatten().flatten() {
        let from = src_bin.join(entry.file_name());
        let to = dst_bin.join(entry.file_name());
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            let _ = fs::read_link(&from).map(|target| ensure_unix_symlink(&target, &to));
        } else {
            copy_venv_bin_file(&from, &to, src_raw, src_abs, dst_abs);
        }
    }
}

#[cfg(unix)]
pub(super) fn rewrite_repo_paths_in_file(
    path: &Path,
    repo_raw: &str,
    repo_abs: &str,
    sandbox_abs: &str,
) {
    if let Ok(text) = fs::read_to_string(path) {
        let updated = text
            .replace(repo_abs, sandbox_abs)
            .replace(repo_raw, sandbox_abs);
        if updated != text {
            let _ = fs::write(path, updated);
        }
    }
}

#[cfg(unix)]
fn isolate_site_packages(
    src_sp: &Path,
    dst_sp: &Path,
    repo_raw: &str,
    repo_abs: &str,
    sandbox_abs: &str,
) {
    let _ = fs::create_dir_all(dst_sp);
    for entry in fs::read_dir(src_sp).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let from = src_sp.join(&file_name);
        let to = dst_sp.join(&file_name);
        let ft = entry.file_type().ok();
        if ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
            if Path::new(&file_name).extension().is_some_and(|e| {
                e.eq_ignore_ascii_case("pth") || e.eq_ignore_ascii_case("egg-link")
            }) {
                rewrite_repo_paths_in_file(&to, repo_raw, repo_abs, sandbox_abs);
            }
        } else if ft.is_some_and(|t| t.is_dir())
            && file_name.to_string_lossy().ends_with(".dist-info")
        {
            let _ = copy_tree(&from, &to);
            rewrite_repo_paths_in_file(
                &to.join("direct_url.json"),
                repo_raw,
                repo_abs,
                sandbox_abs,
            );
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn isolate_venv_lib(
    src_lib: &Path,
    dst_lib: &Path,
    repo_raw: &str,
    repo_abs: &str,
    sandbox_abs: &str,
) {
    let _ = fs::create_dir_all(dst_lib);
    for entry in fs::read_dir(src_lib).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let from = src_lib.join(&file_name);
        let to = dst_lib.join(&file_name);
        let is_py_dir =
            entry.file_type().is_ok_and(|ft| ft.is_dir()) && from.join("site-packages").is_dir();
        if is_py_dir {
            let _ = fs::create_dir_all(&to);
            for child in fs::read_dir(&from).into_iter().flatten().flatten() {
                let cname = child.file_name();
                let cfrom = from.join(&cname);
                let cto = to.join(&cname);
                if cname == "site-packages" && child.file_type().is_ok_and(|ft| ft.is_dir()) {
                    isolate_site_packages(&cfrom, &cto, repo_raw, repo_abs, sandbox_abs);
                } else {
                    ensure_unix_symlink(&cfrom, &cto);
                }
            }
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

#[cfg(unix)]
fn isolate_sandbox_venv(
    repo_root: &Path,
    sandbox_root: &Path,
    src_venv: PathBuf,
    dst_venv: PathBuf,
) {
    let repo_raw = repo_root.to_string_lossy().into_owned();
    let canon_repo = fs::canonicalize(repo_root).ok();
    let canon_sandbox = fs::canonicalize(sandbox_root).ok();
    let repo_abs = canon_repo.as_deref().unwrap_or(repo_root).to_string_lossy();
    let sandbox_abs = canon_sandbox
        .as_deref()
        .unwrap_or(sandbox_root)
        .to_string_lossy();
    let src_raw = src_venv.to_string_lossy().into_owned();
    let abs_src = fs::canonicalize(&src_venv).unwrap_or(src_venv);
    let _ = fs::create_dir_all(&dst_venv);
    let abs_dst = fs::canonicalize(&dst_venv).unwrap_or(dst_venv);
    let src_abs = abs_src.to_string_lossy();
    let dst_abs = abs_dst.to_string_lossy();
    for entry in fs::read_dir(&abs_src).into_iter().flatten().flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let from = abs_src.join(&file_name);
        let to = abs_dst.join(&file_name);
        let ft = entry.file_type().ok();
        if ft.is_some_and(|t| t.is_symlink()) {
            let _ = fs::read_link(&from).map(|target| ensure_unix_symlink(&target, &to));
        } else if ft.is_some_and(|t| t.is_file()) {
            copy_regular_overwrite(&from, &to);
        } else if matches!(name.as_ref(), "bin" | "Scripts") && ft.is_some_and(|t| t.is_dir()) {
            isolate_venv_bin(&from, &to, &src_raw, &src_abs, &dst_abs);
        } else if matches!(name.as_ref(), "lib" | "lib64") && ft.is_some_and(|t| t.is_dir()) {
            isolate_venv_lib(&from, &to, &repo_raw, &repo_abs, &sandbox_abs);
        } else {
            ensure_unix_symlink(&from, &to);
        }
    }
}

fn link_sandbox_env_dirs(root: &Path, sandbox: &Path) {
    #[cfg(unix)]
    {
        let src_nm = root.join("node_modules");
        if src_nm.is_dir() {
            link_dir_entries(src_nm, &sandbox.join("node_modules"), true);
        }
        for dir_name in [".venv", "venv"] {
            let src = root.join(dir_name);
            if src.is_dir() {
                isolate_sandbox_venv(root, sandbox, src, sandbox.join(dir_name));
            }
        }
    }
}

fn run_sandbox_git(sandbox: &Path, args: &[&str]) -> Result<(), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(args)
        .output()
        .map_err(io_err)?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(format!("git {} failed: {}", args.join(" "), stderr.trim()))
}

fn append_sandbox_git_excludes(sandbox: &Path) -> Result<(), String> {
    let info_dir = sandbox.join(".git/info");
    fs::create_dir_all(&info_dir).map_err(io_err)?;
    let exclude = info_dir.join("exclude");
    let mut text = fs::read_to_string(&exclude).unwrap_or_default();
    if !text.contains(SLOT_ORIGIN_MARKER) {
        text.push_str("\nnode_modules\n.venv\nvenv\ntarget\n.ratchet-slot-origin\n");
        fs::write(&exclude, text).map_err(io_err)?;
    }
    Ok(())
}

fn git_head_oid(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn hash_root_tree_meta(root: &Path, dir: &Path, buf: &mut Vec<u8>) {
    let mut items: Vec<(PathBuf, fs::Metadata)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            fs::symlink_metadata(&p).ok().map(|m| (p, m))
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, meta) in items {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if should_skip_sandbox_entry(&rel, &name) {
            continue;
        }
        let ft = meta.file_type();
        if ft.is_dir() {
            buf.extend_from_slice(b"D:");
            buf.extend_from_slice(rel.as_bytes());
            buf.push(0);
            hash_root_tree_meta(root, &path, buf);
        } else if ft.is_file() {
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0u128, |d| d.as_nanos());
            buf.extend_from_slice(b"F:");
            buf.extend_from_slice(rel.as_bytes());
            buf.push(b':');
            buf.extend_from_slice(&meta.len().to_le_bytes());
            buf.extend_from_slice(&mtime_ns.to_le_bytes());
        } else if ft.is_symlink() {
            buf.extend_from_slice(b"L:");
            buf.extend_from_slice(rel.as_bytes());
            let _ = fs::read_link(&path)
                .map(|target| buf.extend_from_slice(target.to_string_lossy().as_bytes()));
            buf.push(0);
        }
    }
}

pub(super) fn compute_root_slot_stamp(root: &Path) -> String {
    let mut buf = Vec::with_capacity(4096);
    if let Some(oid) = git_head_oid(root) {
        buf.extend_from_slice(b"HEAD:");
        buf.extend_from_slice(oid.as_bytes());
        buf.push(b'\n');
    }
    hash_root_tree_meta(root, root, &mut buf);
    sha256_hex(&buf)
}

pub(super) fn canonicalize_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn bite_repo_hash(root: &Path) -> String {
    let key_path = crate::workspace::resolve_git_common_dir(root)
        .unwrap_or_else(|| canonicalize_or_self(root));
    let digest = sha256_hex(key_path.to_string_lossy().as_bytes());
    digest[..16].to_owned()
}

static SLOT_LOCK_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) struct BiteSlotLease {
    pub(super) path: PathBuf,
    pub(super) lock_path: Option<PathBuf>,
    lock_owner: Option<String>,
    pub(super) ephemeral: bool,
}

impl Drop for BiteSlotLease {
    fn drop(&mut self) {
        if let (Some(lp), Some(owner)) = (&self.lock_path, &self.lock_owner)
            && fs::read_to_string(lp).ok().as_deref() == Some(owner.as_str())
        {
            let _ = fs::remove_file(lp);
        }
        if self.ephemeral {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

pub(super) fn is_stale_slot_lock(lock_path: &Path) -> bool {
    if crate::fleet::pid_file_is_alive(lock_path) {
        return false;
    }
    if let Ok(meta) = fs::metadata(lock_path)
        && meta.len() == 0
        && meta
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < std::time::Duration::from_secs(5))
    {
        return false;
    }
    true
}

pub(super) fn try_lock_slot_file(lock_path: &Path) -> Option<String> {
    let seq = SLOT_LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    let owner = format!("{} {seq}\n", std::process::id());
    let tmp = lock_path.with_extension(format!("lock.tmp.{}.{seq}", std::process::id()));
    if fs::write(&tmp, &owner).is_err() {
        return None;
    }
    let mut acquired = fs::hard_link(&tmp, lock_path).is_ok();
    if !acquired && is_stale_slot_lock(lock_path) {
        let _ = fs::remove_file(lock_path);
        acquired = fs::hard_link(&tmp, lock_path).is_ok();
    }
    let _ = fs::remove_file(&tmp);
    acquired.then_some(owner)
}

pub(super) fn prune_dead_origin_bite_slots() {
    let temp = std::env::temp_dir();
    for entry in fs::read_dir(&temp).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("ratchet-bite-slot-")
            || Path::new(name_str.as_ref())
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
        {
            continue;
        }
        let slot_dir = entry.path();
        let lock_path = temp.join(format!("{name_str}.lock"));
        if crate::fleet::pid_file_is_alive(&lock_path) {
            continue;
        }
        let origin_dead = fs::read_to_string(slot_dir.join(SLOT_ORIGIN_MARKER))
            .ok()
            .map(|s| s.trim().to_owned())
            .is_some_and(|o| !o.is_empty() && !Path::new(&o).exists());
        if origin_dead {
            let _ = fs::remove_file(&lock_path);
            let _ = fs::remove_dir_all(&slot_dir);
        }
    }
}

pub(super) fn acquire_bite_slot(root: &Path, slot: usize) -> BiteSlotLease {
    let (slot_dir, lock_path) =
        if let Some(common_dir) = crate::workspace::resolve_git_common_dir(root) {
            let slots_root = common_dir.join("ratchet-bite-slots");
            let _ = fs::create_dir_all(&slots_root);
            (
                slots_root.join(format!("slot-{slot}")),
                slots_root.join(format!("slot-{slot}.lock")),
            )
        } else {
            let temp = std::env::temp_dir();
            let repo_hash = bite_repo_hash(root);
            (
                temp.join(format!("ratchet-bite-slot-{repo_hash}-{slot}")),
                temp.join(format!("ratchet-bite-slot-{repo_hash}-{slot}.lock")),
            )
        };
    if let Some(owner) = try_lock_slot_file(&lock_path) {
        let _ = fs::create_dir_all(&slot_dir);
        let canon = canonicalize_or_self(root);
        let _ = fs::write(
            slot_dir.join(SLOT_ORIGIN_MARKER),
            format!("{}\n", canon.display()),
        );
        return BiteSlotLease {
            path: slot_dir,
            lock_path: Some(lock_path),
            lock_owner: Some(owner),
            ephemeral: false,
        };
    }
    BiteSlotLease {
        path: make_temp_sandbox(&format!("ephemeral-{slot}")),
        lock_path: None,
        lock_owner: None,
        ephemeral: true,
    }
}

fn reset_git_bite_slot(sandbox: &Path) -> Result<(), String> {
    for args in [
        &[
            "checkout",
            "-q",
            "-f",
            "-B",
            "bite-fault",
            "refs/ratchet/base",
        ][..],
        &[
            "clean",
            "-ffdx",
            "-q",
            "-e",
            "node_modules",
            "-e",
            ".venv",
            "-e",
            "venv",
            "-e",
            "target",
            "-e",
            SLOT_ORIGIN_MARKER,
        ],
        &["branch", "-f", "main", "refs/ratchet/base"],
        &[
            "update-ref",
            "refs/remotes/origin/main",
            "refs/ratchet/base",
        ],
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    ] {
        run_sandbox_git(sandbox, args)?;
    }
    Ok(())
}

pub(super) fn ensure_slot_git_base(
    root: &Path,
    common_dir: &Path,
    sandbox: &Path,
    head_oid: &str,
    root_stamp: &str,
) -> Result<(), String> {
    let stamp_file = sandbox.join(".git/ratchet-base-stamp");
    let has_base_ref = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(["rev-parse", "--verify", "--quiet", "refs/ratchet/base"])
        .output()
        .is_ok_and(|o| o.status.success());
    if has_base_ref && fs::read_to_string(&stamp_file).ok().as_deref() == Some(root_stamp) {
        return Ok(());
    }
    if !sandbox.join(".git/HEAD").is_file() {
        fs::create_dir_all(sandbox).map_err(io_err)?;
        run_sandbox_git(sandbox, &["init", "-q", "-b", "main"])?;
        for args in [
            &["config", "user.email", "bite@example.invalid"][..],
            &["config", "user.name", "bite"],
        ] {
            run_sandbox_git(sandbox, args)?;
        }
    }
    append_sandbox_git_excludes(sandbox)?;
    let abs_common = canonicalize_or_self(common_dir);
    let info_dir = sandbox.join(".git/objects/info");
    fs::create_dir_all(&info_dir).map_err(io_err)?;
    fs::write(
        info_dir.join("alternates"),
        format!("{}\n", abs_common.join("objects").display()),
    )
    .map_err(io_err)?;
    for args in [
        &["checkout", "-q", "-f", "-B", "bite-base", head_oid][..],
        &[
            "clean",
            "-ffdx",
            "-q",
            "-e",
            "node_modules",
            "-e",
            ".venv",
            "-e",
            "venv",
            "-e",
            "target",
            "-e",
            SLOT_ORIGIN_MARKER,
        ],
    ] {
        run_sandbox_git(sandbox, args)?;
    }
    copy_tree(root, sandbox)?;
    let status = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(["status", "--porcelain"])
        .output()
        .map_err(io_err)?;
    if !status.stdout.is_empty() {
        for args in [
            &["add", "-A"][..],
            &[
                "commit",
                "-q",
                "--allow-empty",
                "--no-verify",
                "--no-gpg-sign",
                "-m",
                "bite-base",
            ],
        ] {
            run_sandbox_git(sandbox, args)?;
        }
    }
    run_sandbox_git(sandbox, &["update-ref", "refs/ratchet/base", "HEAD"])?;
    let _ = fs::write(&stamp_file, root_stamp);
    Ok(())
}

fn init_sandbox_git(sandbox: &Path) -> Result<(), String> {
    run_sandbox_git(sandbox, &["init", "-q", "-b", "main"])?;
    append_sandbox_git_excludes(sandbox)?;
    for args in [
        &["config", "user.email", "bite@example.invalid"][..],
        &["config", "user.name", "bite"],
        &["add", "-A"],
        &[
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "--no-gpg-sign",
            "-m",
            "bite-base",
        ],
        &["checkout", "-q", "-b", "bite-fault"],
    ] {
        run_sandbox_git(sandbox, args)?;
    }
    Ok(())
}

pub(super) fn prepare_bite_sandbox(
    root: &Path,
    sandbox: &Path,
    root_stamp: &str,
) -> Result<(), String> {
    if let Some(dirs) = git_dirs(root) {
        if let Some(head_oid) = git_head_oid(root) {
            ensure_slot_git_base(root, &dirs.common_dir, sandbox, &head_oid, root_stamp)?;
            reset_git_bite_slot(sandbox)?;
        } else {
            let _ = fs::remove_dir_all(sandbox.join(".git"));
            copy_tree(root, sandbox)?;
            init_sandbox_git(sandbox)?;
        }
    } else {
        if sandbox.join(".git").exists() {
            let _ = fs::remove_dir_all(sandbox.join(".git"));
        }
        copy_tree(root, sandbox)?;
    }
    link_sandbox_env_dirs(root, sandbox);
    Ok(())
}

pub(super) fn run_bite_setup(
    cargo_target: &Path,
    sandbox: &Path,
    setup: &[String],
    executor: &dyn CommandExecutor,
) -> Result<(), String> {
    for setup_cmd in setup {
        let shell_cmd = build_bite_shell_command(cargo_target, setup_cmd, &[]);
        let res = executor.run_shell(&shell_cmd, sandbox);
        if res.exit_code != 0 {
            let combined = format!("{}\n{}", res.stdout, res.stderr);
            let tail = format_bite_output_tail(&combined);
            return Err(format!(
                "setup command '{setup_cmd}' failed with exit code {}{tail}",
                res.exit_code
            ));
        }
    }
    Ok(())
}

pub(super) fn plant_bite_fault(sandbox: &Path, bite: &BiteSpec) -> Result<(), String> {
    apply_fault(sandbox, &bite.fault)?;
    if (bite.stage || bite.commit) && sandbox.join(".git").exists() {
        run_sandbox_git(sandbox, &["add", "-A"])?;
    }
    if bite.commit && sandbox.join(".git").exists() {
        let msg = format!("test(bite): {}", bite.name);
        let commit_args = [
            "commit",
            "-q",
            "--allow-empty",
            "--no-verify",
            "--no-gpg-sign",
            "-m",
            &msg,
        ];
        run_sandbox_git(sandbox, &commit_args)?;
    }
    Ok(())
}

fn collect_sandbox_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let mut items: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(io_err)?
        .flatten()
        .map(|e| e.path())
        .collect();
    items.sort();
    for path in items {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if matches!(
            name.as_str(),
            ".git" | "node_modules" | ".venv" | "venv" | "target" | SLOT_ORIGIN_MARKER
        ) {
            continue;
        }
        let meta = fs::symlink_metadata(&path).map_err(io_err)?;
        if meta.file_type().is_dir() {
            collect_sandbox_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

pub(super) fn protected_remove_dirs(sandbox: &Path, patterns: &[String]) -> BTreeSet<PathBuf> {
    let mut protected = BTreeSet::new();
    for pat in patterns {
        let norm = pat.trim_start_matches("./").trim_end_matches('/');
        let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
        let prefix_len = parts
            .iter()
            .position(|part| part.contains(['*', '?', '[']))
            .unwrap_or(parts.len().saturating_sub(1));
        let mut cur = sandbox.to_path_buf();
        for part in &parts[..prefix_len] {
            cur.push(part);
            protected.insert(cur.clone());
        }
    }
    protected
}

fn prune_empty_parents(sandbox: &Path, file: &Path, protected: &BTreeSet<PathBuf>) {
    let mut cur = file.parent();
    while let Some(dir) = cur {
        if dir == sandbox || protected.contains(dir) || fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

fn unescape_json_pointer_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

fn mutate_json_pointer_tokens(
    cur: &mut JsonValue,
    tokens: &[String],
    pointer: &str,
    value: JsonValue,
) -> Result<(), String> {
    let Some((head, tail)) = tokens.split_first() else {
        *cur = value;
        return Ok(());
    };
    match cur {
        JsonValue::Object(entries) => {
            let Some((_, child)) = entries.iter_mut().rev().find(|(k, _)| k == head) else {
                return Err(format!("JSON pointer '{pointer}' missing key '{head}'"));
            };
            mutate_json_pointer_tokens(child, tail, pointer, value)
        }
        JsonValue::Array(items) => {
            let idx = head
                .parse::<usize>()
                .map_err(|_| format!("JSON pointer '{pointer}' invalid array index '{head}'"))?;
            let Some(child) = items.get_mut(idx) else {
                return Err(format!(
                    "JSON pointer '{pointer}' array index {idx} out of bounds"
                ));
            };
            mutate_json_pointer_tokens(child, tail, pointer, value)
        }
        _ => Err(format!(
            "JSON pointer '{pointer}' cannot traverse scalar at '{head}'"
        )),
    }
}

pub(super) fn mutate_json_pointer(
    doc: &mut JsonValue,
    pointer: &str,
    value: JsonValue,
) -> Result<(), String> {
    if pointer.is_empty() {
        *doc = value;
        return Ok(());
    }
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(format!(
            "invalid JSON pointer '{pointer}': must start with '/'"
        ));
    };
    let tokens: Vec<String> = rest.split('/').map(unescape_json_pointer_token).collect();
    mutate_json_pointer_tokens(doc, &tokens, pointer, value)
}

pub(super) fn apply_fault(sandbox: &Path, fault: &BiteFault) -> Result<(), String> {
    match fault {
        BiteFault::Write { path, content } => {
            let target = sandbox.join(path);
            let parent = target.parent().unwrap_or(sandbox);
            fs::create_dir_all(parent).map_err(io_err)?;
            fs::write(&target, content).map_err(io_err)?;
            if sandbox.join(".git").exists() {
                run_sandbox_git(sandbox, &["add", "-N", "-f", "--", path])?;
            }
            Ok(())
        }
        BiteFault::Replace(swaps) => {
            for (path, old, new) in swaps {
                let target = sandbox.join(path);
                let text = fs::read_to_string(&target).map_err(io_err)?;
                if !text.contains(old.as_str()) {
                    return Err(format!("replace target not found in {path}"));
                }
                fs::write(&target, text.replacen(old.as_str(), new, 1)).map_err(io_err)?;
            }
            Ok(())
        }
        BiteFault::RegexReplace(swaps) => {
            for (path, pattern, replacement) in swaps {
                let target = sandbox.join(path);
                let text = fs::read_to_string(&target).map_err(io_err)?;
                let updated = mini_regex_replace_first(&text, pattern, replacement)
                    .map_err(|e| format!("{path}: {e}"))?;
                fs::write(&target, updated).map_err(io_err)?;
            }
            Ok(())
        }
        BiteFault::JsonPointer(edits) => {
            for (path, pointer, value) in edits {
                let target = sandbox.join(path);
                let text = fs::read_to_string(&target).map_err(io_err)?;
                let mut doc = parse_json(&text).map_err(|e| format!("{path}: {e}"))?;
                mutate_json_pointer(&mut doc, pointer, value.clone())
                    .map_err(|e| format!("{path}: {e}"))?;
                fs::write(&target, format!("{}\n", doc.to_json())).map_err(io_err)?;
            }
            Ok(())
        }
        BiteFault::Remove(paths) => {
            let mut all_files = Vec::new();
            collect_sandbox_files(sandbox, &mut all_files)?;
            let matched: Vec<PathBuf> = all_files
                .into_iter()
                .filter(|path| {
                    let rel = path
                        .strip_prefix(sandbox)
                        .unwrap_or(path)
                        .to_string_lossy()
                        .replace('\\', "/");
                    paths.iter().any(|pat| {
                        let norm_pat = pat.trim_start_matches("./");
                        norm_pat == rel || glob_matches(norm_pat, &rel)
                    })
                })
                .collect();
            if matched.is_empty() {
                return Err(format!("no file matches {}", paths.join(", ")));
            }
            let protected = protected_remove_dirs(sandbox, paths);
            for file in matched {
                fs::remove_file(&file).map_err(io_err)?;
                prune_empty_parents(sandbox, &file, &protected);
            }
            Ok(())
        }
        BiteFault::Patch(patch_rel) => {
            let patch_path = sandbox.join(patch_rel);
            if !patch_path.is_file() {
                return Err(format!("missing patch file {patch_rel}"));
            }
            if sandbox.join(".git").exists() {
                run_sandbox_git(sandbox, &["apply", "--intent-to-add", patch_rel])?;
            }
            Ok(())
        }
    }
}

pub(super) fn make_temp_sandbox(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let seq = SLOT_LOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ratchet-bite-{tag}-{}-{nanos}-{seq}",
        std::process::id()
    ))
}
