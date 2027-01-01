use std::io::Write;
use std::path::{Path, PathBuf};

use ratchet_core::ExitCode;
use ratchet_core::verdict_cache::{
    DEFAULT_CACHE_MAX_GB, default_cache_root, parse_cache_max_bytes, prune_cache,
};

const GIB: u64 = 1024 * 1024 * 1024;

pub fn run_cache_command(
    args: &[&str],
    _cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        [] => crate::write_line(stdout, &crate::help::usage("cache")),
        ["prune", rest @ ..] => run_cache_prune(rest, stdout, stderr),
        [other, ..] => {
            let _ = writeln!(
                stderr,
                "ratchet cache: unknown subcommand '{other}' (try 'ratchet cache --help')"
            );
            ExitCode::Usage
        }
    }
}

fn take_val<'a>(
    args: &[&'a str],
    i: &mut usize,
    flag: &str,
    stderr: &mut dyn Write,
) -> Option<&'a str> {
    let Some(val) = args.get(*i + 1) else {
        let _ = writeln!(stderr, "ratchet cache prune: {flag} requires a value");
        return None;
    };
    *i += 2;
    Some(*val)
}

fn run_cache_prune(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut cache_dir: Option<PathBuf> = None;
    let mut max_bytes_opt: Option<u64> = None;
    let mut dry_run = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--cache-dir" => {
                let Some(val) = take_val(args, &mut i, "--cache-dir", stderr) else {
                    return ExitCode::Usage;
                };
                cache_dir = Some(PathBuf::from(val));
            }
            "--max-gb" => {
                let Some(val) = take_val(args, &mut i, "--max-gb", stderr) else {
                    return ExitCode::Usage;
                };
                let Ok(gb) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet cache prune: invalid --max-gb '{val}'");
                    return ExitCode::Usage;
                };
                max_bytes_opt = Some(gb.saturating_mul(GIB));
            }
            "--max-bytes" => {
                let Some(val) = take_val(args, &mut i, "--max-bytes", stderr) else {
                    return ExitCode::Usage;
                };
                let Ok(bytes) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet cache prune: invalid --max-bytes '{val}'");
                    return ExitCode::Usage;
                };
                max_bytes_opt = Some(bytes);
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(stderr, "ratchet cache prune: unexpected argument '{other}'");
                return ExitCode::Usage;
            }
        }
    }
    let root = cache_dir.unwrap_or_else(default_cache_root);
    let max_bytes = max_bytes_opt.unwrap_or_else(|| {
        parse_cache_max_bytes(std::env::var("RATCHET_CACHE_MAX_GB").ok().as_deref())
            .unwrap_or(DEFAULT_CACHE_MAX_GB.saturating_mul(GIB))
    });
    let report = prune_cache(&root, max_bytes, dry_run);
    if json_mode {
        crate::write_line(stdout, &report.to_json())
    } else {
        crate::write_text(stdout, &report.format_text())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static CC_SEQ: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn cache_command_prune_and_errors() {
        let seq = CC_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-cache-cmd-{}-{seq}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(dir.join("a.json"), vec![b'x'; 200]);

        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            run_cache_command(&[], &dir, &mut out, &mut err),
            ExitCode::Ok
        );
        assert!(String::from_utf8_lossy(&out).contains("prune"));

        out.clear();
        assert_eq!(
            run_cache_command(&["unknown"], &dir, &mut out, &mut err),
            ExitCode::Usage
        );

        let dir_s = dir.to_string_lossy().into_owned();
        out.clear();
        err.clear();
        assert_eq!(
            run_cache_command(
                &[
                    "prune",
                    "--cache-dir",
                    &dir_s,
                    "--max-bytes",
                    "100",
                    "--dry-run",
                    "--json"
                ],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert!(String::from_utf8_lossy(&out).contains("\"dry_run\":true"));
        assert!(dir.join("a.json").exists());

        out.clear();
        err.clear();
        assert_eq!(
            run_cache_command(
                &["prune", "--cache-dir", &dir_s, "--max-bytes", "100"],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        assert!(!dir.join("a.json").exists());

        out.clear();
        assert_eq!(
            run_cache_command(
                &["prune", "--cache-dir", &dir_s, "--max-gb", "1"],
                &dir,
                &mut out,
                &mut err
            ),
            ExitCode::Ok
        );
        out.clear();
        assert_eq!(
            run_cache_command(&["prune", "--cache-dir", &dir_s], &dir, &mut out, &mut err),
            ExitCode::Ok
        );

        for bad in [
            &["prune", "--cache-dir"][..],
            &["prune", "--max-gb"][..],
            &["prune", "--max-gb", "nope"][..],
            &["prune", "--max-bytes"][..],
            &["prune", "--max-bytes", "nope"][..],
            &["prune", "--bogus"][..],
        ] {
            err.clear();
            assert_eq!(
                run_cache_command(bad, &dir, &mut out, &mut err),
                ExitCode::Usage,
                "{bad:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
