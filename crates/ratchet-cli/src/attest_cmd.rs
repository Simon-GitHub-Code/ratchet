use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ratchet_core::attest::{
    AssuranceBundle, DEFAULT_REVIEW_KEY_FILE, DEFAULT_REVIEW_KEY_ID, DEFAULT_REVIEW_PUB_FILE,
    GenerateBundleOptions, IDENTITY_LOCAL_REVIEWER, ReviewAttestation, ReviewSignOptions,
    SCHEME_ED25519, VerifyBundleOptions, default_attestation_dir, ensure_secure_dir,
    generate_assurance_bundle, generate_random_seed, load_key_32, now_utc_iso,
    render_assurance_report, review_attestation_path, sign_review_attestation,
    verify_assurance_bundle, write_keypair,
};
use ratchet_core::crypto::encode_hex;
use ratchet_core::runner::CommandExecutor;
use ratchet_core::{ExitCode, JsonValue};

fn take_val<'a>(
    args: &[&'a str],
    idx: usize,
    flag: &str,
    cmd: &str,
    stderr: &mut dyn Write,
) -> Option<&'a str> {
    if let Some(val) = args.get(idx + 1) {
        Some(*val)
    } else {
        let _ = writeln!(stderr, "ratchet attest {cmd}: {flag} requires a value");
        None
    }
}

#[allow(clippy::needless_pass_by_value)]
fn err_to_string(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn write_file_ensuring_parent(path: &Path, content: &str, secure: bool) -> Result<(), String> {
    let parent = path.parent().unwrap_or(Path::new("."));
    if secure {
        ensure_secure_dir(parent).map_err(err_to_string)?;
    } else {
        fs::create_dir_all(parent).map_err(err_to_string)?;
    }
    fs::write(path, content).map_err(err_to_string)
}

fn run_keygen(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut dir: Option<PathBuf> = None;
    let mut key_path: Option<PathBuf> = None;
    let mut pub_path: Option<PathBuf> = None;
    let mut force = false;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--dir" => {
                let Some(val) = take_val(args, i, "--dir", "keygen", stderr) else {
                    return ExitCode::Usage;
                };
                dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--key" => {
                let Some(val) = take_val(args, i, "--key", "keygen", stderr) else {
                    return ExitCode::Usage;
                };
                key_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--pubkey" => {
                let Some(val) = take_val(args, i, "--pubkey", "keygen", stderr) else {
                    return ExitCode::Usage;
                };
                pub_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet attest keygen: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let base = dir.unwrap_or_else(default_attestation_dir);
    let priv_dest = key_path.unwrap_or_else(|| base.join(DEFAULT_REVIEW_KEY_FILE));
    let pub_dest = pub_path.unwrap_or_else(|| base.join(DEFAULT_REVIEW_PUB_FILE));
    let pubkey = match generate_random_seed()
        .and_then(|seed| write_keypair(&priv_dest, &pub_dest, &seed, force))
    {
        Ok(pk) => pk,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest keygen: {err}");
            return ExitCode::Error;
        }
    };
    let pub_hex = encode_hex(&pubkey);
    if json_mode {
        let obj = JsonValue::Object(vec![
            (
                String::from("key_path"),
                JsonValue::Str(priv_dest.to_string_lossy().into_owned()),
            ),
            (
                String::from("pubkey_path"),
                JsonValue::Str(pub_dest.to_string_lossy().into_owned()),
            ),
            (String::from("public_key_hex"), JsonValue::Str(pub_hex)),
        ]);
        let _ = writeln!(stdout, "{}", obj.to_json());
    } else {
        let _ = writeln!(
            stdout,
            "generated keypair: key={} pubkey={} public_key_hex={pub_hex}",
            priv_dest.display(),
            pub_dest.display()
        );
    }
    ExitCode::Ok
}

#[allow(clippy::too_many_lines)]
fn run_review_sign(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut repo_dir = cwd.to_path_buf();
    let mut repo_name: Option<String> = None;
    let mut commit_sha: Option<String> = None;
    let mut tree_hash: Option<String> = None;
    let mut head_ref = String::from("HEAD");
    let mut pr_number: Option<u64> = None;
    let mut verdict = String::from("approve");
    let mut identity = String::from(IDENTITY_LOCAL_REVIEWER);
    let mut scheme = String::from(SCHEME_ED25519);
    let mut key_spec: Option<String> = None;
    let mut key_id = String::from(DEFAULT_REVIEW_KEY_ID);
    let mut issuer: Option<String> = None;
    let mut subject: Option<String> = None;
    let mut workflow_ref: Option<String> = None;
    let mut issued_at: Option<String> = None;
    let mut att_dir: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo-dir" => {
                let Some(val) = take_val(args, i, "--repo-dir", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                repo_dir = PathBuf::from(val);
                i += 2;
            }
            "--repo" => {
                let Some(val) = take_val(args, i, "--repo", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                repo_name = Some(val.to_owned());
                i += 2;
            }
            "--commit" => {
                let Some(val) = take_val(args, i, "--commit", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                commit_sha = Some(val.to_owned());
                i += 2;
            }
            "--tree" => {
                let Some(val) = take_val(args, i, "--tree", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                tree_hash = Some(val.to_owned());
                i += 2;
            }
            "--head" => {
                let Some(val) = take_val(args, i, "--head", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut head_ref);
                i += 2;
            }
            "--pr" => {
                let Some(val) = take_val(args, i, "--pr", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                let Ok(num) = val.parse::<u64>() else {
                    let _ = writeln!(stderr, "ratchet attest review-sign: invalid --pr '{val}'");
                    return ExitCode::Usage;
                };
                pr_number = Some(num);
                i += 2;
            }
            "--verdict" => {
                let Some(val) = take_val(args, i, "--verdict", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut verdict);
                i += 2;
            }
            "--identity" => {
                let Some(val) = take_val(args, i, "--identity", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut identity);
                i += 2;
            }
            "--scheme" => {
                let Some(val) = take_val(args, i, "--scheme", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut scheme);
                i += 2;
            }
            "--key" => {
                let Some(val) = take_val(args, i, "--key", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                key_spec = Some(val.to_owned());
                i += 2;
            }
            "--key-id" => {
                let Some(val) = take_val(args, i, "--key-id", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut key_id);
                i += 2;
            }
            "--issuer" => {
                let Some(val) = take_val(args, i, "--issuer", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                issuer = Some(val.to_owned());
                i += 2;
            }
            "--subject" => {
                let Some(val) = take_val(args, i, "--subject", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                subject = Some(val.to_owned());
                i += 2;
            }
            "--workflow-ref" => {
                let Some(val) = take_val(args, i, "--workflow-ref", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                workflow_ref = Some(val.to_owned());
                i += 2;
            }
            "--issued-at" => {
                let Some(val) = take_val(args, i, "--issued-at", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                issued_at = Some(val.to_owned());
                i += 2;
            }
            "--dir" => {
                let Some(val) = take_val(args, i, "--dir", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                att_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--output" => {
                let Some(val) = take_val(args, i, "--output", "review-sign", stderr) else {
                    return ExitCode::Usage;
                };
                output = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet attest review-sign: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }

    let resolved_commit = if let Some(c) = commit_sha {
        c
    } else {
        let out = executor.run_program(
            "git",
            &["rev-parse", "--verify", "--quiet", &head_ref],
            &repo_dir,
        );
        let s = out.stdout.trim().to_owned();
        if out.exit_code != 0 || s.is_empty() {
            let _ = writeln!(
                stderr,
                "ratchet attest review-sign: failed to resolve commit SHA"
            );
            return ExitCode::Error;
        }
        s
    };
    let resolved_tree = if let Some(t) = tree_hash {
        t
    } else {
        let tree_ref = format!("{head_ref}^{{tree}}");
        let out = executor.run_program(
            "git",
            &["rev-parse", "--verify", "--quiet", &tree_ref],
            &repo_dir,
        );
        let s = out.stdout.trim().to_owned();
        if out.exit_code != 0 || s.is_empty() {
            let _ = writeln!(
                stderr,
                "ratchet attest review-sign: failed to resolve tree hash"
            );
            return ExitCode::Error;
        }
        s
    };
    let resolved_dir = att_dir.unwrap_or_else(default_attestation_dir);
    let resolved_key = key_spec.unwrap_or_else(|| {
        resolved_dir
            .join(DEFAULT_REVIEW_KEY_FILE)
            .to_string_lossy()
            .into_owned()
    });
    let seed = match load_key_32(&resolved_key) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest review-sign: {err}");
            return ExitCode::Error;
        }
    };
    let resolved_repo = repo_name.unwrap_or_else(|| {
        repo_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("repo")
            .to_owned()
    });
    let signed = match sign_review_attestation(&ReviewSignOptions {
        repo: resolved_repo.clone(),
        commit_sha: resolved_commit,
        tree_hash: resolved_tree.clone(),
        pr_number,
        reviewer_identity: identity,
        verdict,
        issued_at: issued_at.unwrap_or_else(now_utc_iso),
        signer_key_id: key_id,
        scheme,
        seed,
        oidc_issuer: issuer,
        oidc_subject: subject,
        oidc_workflow_ref: workflow_ref,
    }) {
        Ok(att) => att,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest review-sign: {err}");
            return ExitCode::Error;
        }
    };
    let dest = output
        .unwrap_or_else(|| review_attestation_path(&resolved_dir, &resolved_repo, &resolved_tree));
    let rendered = signed.to_json();
    if let Err(err) = write_file_ensuring_parent(&dest, &format!("{rendered}\n"), true) {
        let _ = writeln!(stderr, "ratchet attest review-sign: {err}");
        return ExitCode::Error;
    }
    if json_mode {
        let _ = writeln!(stdout, "{rendered}");
    } else {
        let _ = writeln!(stdout, "wrote review attestation to {}", dest.display());
    }
    ExitCode::Ok
}

#[allow(clippy::too_many_lines)]
fn run_generate(
    args: &[&str],
    cwd: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    let mut artifact: Option<PathBuf> = None;
    let mut repo = cwd.to_path_buf();
    let mut key_spec: Option<String> = None;
    let mut key_id = String::from(DEFAULT_REVIEW_KEY_ID);
    let mut scheme = String::from(SCHEME_ED25519);
    let mut issuer: Option<String> = None;
    let mut subject: Option<String> = None;
    let mut workflow_ref: Option<String> = None;
    let mut commit_override: Option<String> = None;
    let mut tree_override: Option<String> = None;
    let mut issued_at_override: Option<String> = None;
    let mut review_path: Option<PathBuf> = None;
    let mut metrics_json: Option<PathBuf> = None;
    let mut security_scans: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut output: Option<PathBuf> = None;
    let mut report_out: Option<PathBuf> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--repo" => {
                let Some(val) = take_val(args, i, "--repo", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                repo = PathBuf::from(val);
                i += 2;
            }
            "--key" => {
                let Some(val) = take_val(args, i, "--key", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                key_spec = Some(val.to_owned());
                i += 2;
            }
            "--key-id" => {
                let Some(val) = take_val(args, i, "--key-id", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut key_id);
                i += 2;
            }
            "--scheme" => {
                let Some(val) = take_val(args, i, "--scheme", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                val.clone_into(&mut scheme);
                i += 2;
            }
            "--issuer" => {
                let Some(val) = take_val(args, i, "--issuer", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                issuer = Some(val.to_owned());
                i += 2;
            }
            "--subject" => {
                let Some(val) = take_val(args, i, "--subject", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                subject = Some(val.to_owned());
                i += 2;
            }
            "--workflow-ref" => {
                let Some(val) = take_val(args, i, "--workflow-ref", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                workflow_ref = Some(val.to_owned());
                i += 2;
            }
            "--commit" => {
                let Some(val) = take_val(args, i, "--commit", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                commit_override = Some(val.to_owned());
                i += 2;
            }
            "--tree" => {
                let Some(val) = take_val(args, i, "--tree", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                tree_override = Some(val.to_owned());
                i += 2;
            }
            "--issued-at" => {
                let Some(val) = take_val(args, i, "--issued-at", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                issued_at_override = Some(val.to_owned());
                i += 2;
            }
            "--review-attestation" => {
                let Some(val) = take_val(args, i, "--review-attestation", "generate", stderr)
                else {
                    return ExitCode::Usage;
                };
                review_path = Some(PathBuf::from(val));
                i += 2;
            }
            "--metrics" => {
                let Some(val) = take_val(args, i, "--metrics", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                metrics_json = Some(PathBuf::from(val));
                i += 2;
            }
            "--security-scan" => {
                let Some(val) = take_val(args, i, "--security-scan", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                let Some((name, path)) = val.split_once('=') else {
                    let _ = writeln!(
                        stderr,
                        "ratchet attest generate: --security-scan expects name=path"
                    );
                    return ExitCode::Usage;
                };
                security_scans.insert(name.to_owned(), PathBuf::from(path));
                i += 2;
            }
            "--output" => {
                let Some(val) = take_val(args, i, "--output", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                output = Some(PathBuf::from(val));
                i += 2;
            }
            "--report" => {
                let Some(val) = take_val(args, i, "--report", "generate", stderr) else {
                    return ExitCode::Usage;
                };
                report_out = Some(PathBuf::from(val));
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other if !other.starts_with('-') && artifact.is_none() => {
                artifact = Some(PathBuf::from(other));
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet attest generate: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(artifact_path) = artifact else {
        let _ = writeln!(stderr, "ratchet attest generate: missing <artifact> path");
        return ExitCode::Usage;
    };
    let resolved_key = key_spec.unwrap_or_else(|| {
        default_attestation_dir()
            .join(DEFAULT_REVIEW_KEY_FILE)
            .to_string_lossy()
            .into_owned()
    });
    let seed = match load_key_32(&resolved_key) {
        Ok(s) => s,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest generate: {err}");
            return ExitCode::Error;
        }
    };
    let review_attestation = if let Some(path) = review_path {
        let raw = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => {
                let _ = writeln!(stderr, "ratchet attest generate: {err}");
                return ExitCode::Error;
            }
        };
        match ReviewAttestation::parse_json(&raw) {
            Ok(att) => Some(att),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet attest generate: {err}");
                return ExitCode::Error;
            }
        }
    } else {
        None
    };

    let bundle = match generate_assurance_bundle(&GenerateBundleOptions {
        repo_root: repo,
        artifact_path,
        seed,
        signer_key_id: key_id,
        scheme,
        oidc_issuer: issuer,
        oidc_subject: subject,
        oidc_workflow_ref: workflow_ref,
        commit_override,
        tree_override,
        issued_at_override,
        review_attestation,
        metrics_json,
        security_scans,
    }) {
        Ok(b) => b,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest generate: {err}");
            return ExitCode::Error;
        }
    };

    let rendered = bundle.to_json();
    if let Some(ref dest) = output
        && let Err(err) = write_file_ensuring_parent(dest, &format!("{rendered}\n"), false)
    {
        let _ = writeln!(stderr, "ratchet attest generate: {err}");
        return ExitCode::Error;
    }
    if let Some(ref report_path) = report_out
        && let Err(err) =
            write_file_ensuring_parent(report_path, &render_assurance_report(&bundle), false)
    {
        let _ = writeln!(stderr, "ratchet attest generate: {err}");
        return ExitCode::Error;
    }
    match output {
        Some(dest) if !json_mode => {
            let _ = writeln!(stdout, "wrote assurance bundle to {}", dest.display());
        }
        _ => {
            let _ = writeln!(stdout, "{rendered}");
        }
    }
    ExitCode::Ok
}

#[allow(clippy::too_many_lines)]
fn run_verify(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut artifact: Option<PathBuf> = None;
    let mut bundle_path: Option<PathBuf> = None;
    let mut pubkey_spec: Option<String> = None;
    let mut review_pubkey_spec: Option<String> = None;
    let mut repo_root: Option<PathBuf> = None;
    let mut expected_issuer: Option<String> = None;
    let mut expected_subject: Option<String> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--pubkey" => {
                let Some(val) = take_val(args, i, "--pubkey", "verify", stderr) else {
                    return ExitCode::Usage;
                };
                pubkey_spec = Some(val.to_owned());
                i += 2;
            }
            "--review-pubkey" => {
                let Some(val) = take_val(args, i, "--review-pubkey", "verify", stderr) else {
                    return ExitCode::Usage;
                };
                review_pubkey_spec = Some(val.to_owned());
                i += 2;
            }
            "--repo" => {
                let Some(val) = take_val(args, i, "--repo", "verify", stderr) else {
                    return ExitCode::Usage;
                };
                repo_root = Some(PathBuf::from(val));
                i += 2;
            }
            "--expected-issuer" => {
                let Some(val) = take_val(args, i, "--expected-issuer", "verify", stderr) else {
                    return ExitCode::Usage;
                };
                expected_issuer = Some(val.to_owned());
                i += 2;
            }
            "--expected-subject" => {
                let Some(val) = take_val(args, i, "--expected-subject", "verify", stderr) else {
                    return ExitCode::Usage;
                };
                expected_subject = Some(val.to_owned());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            other if !other.starts_with('-') && artifact.is_none() => {
                artifact = Some(PathBuf::from(other));
                i += 1;
            }
            other if !other.starts_with('-') && bundle_path.is_none() => {
                bundle_path = Some(PathBuf::from(other));
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet attest verify: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let (Some(art), Some(bun_path)) = (artifact, bundle_path) else {
        let _ = writeln!(
            stderr,
            "ratchet attest verify: requires <artifact> <bundle>"
        );
        return ExitCode::Usage;
    };
    let raw = match fs::read_to_string(&bun_path) {
        Ok(t) => t,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest verify: {err}");
            return ExitCode::Error;
        }
    };
    let bundle = match AssuranceBundle::parse_json(&raw) {
        Ok(b) => b,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest verify: {err}");
            return ExitCode::Error;
        }
    };
    let trusted_pubkey = if let Some(ref spec) = pubkey_spec {
        match load_key_32(spec) {
            Ok(pk) => Some(pk),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet attest verify: {err}");
                return ExitCode::Error;
            }
        }
    } else {
        None
    };
    let review_pubkey = if let Some(ref spec) = review_pubkey_spec {
        match load_key_32(spec) {
            Ok(pk) => Some(pk),
            Err(err) => {
                let _ = writeln!(stderr, "ratchet attest verify: {err}");
                return ExitCode::Error;
            }
        }
    } else {
        None
    };
    let report = verify_assurance_bundle(
        &art,
        &bundle,
        &VerifyBundleOptions {
            trusted_pubkey,
            review_pubkey,
            repo_root,
            expected_issuer,
            expected_subject,
        },
    );
    if json_mode {
        let _ = writeln!(stdout, "{}", report.to_json());
    } else {
        let _ = write!(stdout, "{}", report.format_text());
    }
    if report.valid {
        ExitCode::Ok
    } else {
        ExitCode::Error
    }
}

fn run_report(args: &[&str], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    let mut bundle_path: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--output" => {
                let Some(val) = take_val(args, i, "--output", "report", stderr) else {
                    return ExitCode::Usage;
                };
                output = Some(PathBuf::from(val));
                i += 2;
            }
            other if !other.starts_with('-') && bundle_path.is_none() => {
                bundle_path = Some(PathBuf::from(other));
                i += 1;
            }
            other => {
                let _ = writeln!(
                    stderr,
                    "ratchet attest report: unexpected argument '{other}'"
                );
                return ExitCode::Usage;
            }
        }
    }
    let Some(path) = bundle_path else {
        let _ = writeln!(stderr, "ratchet attest report: missing <bundle> path");
        return ExitCode::Usage;
    };
    let raw = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest report: {err}");
            return ExitCode::Error;
        }
    };
    let bundle = match AssuranceBundle::parse_json(&raw) {
        Ok(b) => b,
        Err(err) => {
            let _ = writeln!(stderr, "ratchet attest report: {err}");
            return ExitCode::Error;
        }
    };
    let md = render_assurance_report(&bundle);
    if let Some(dest) = output {
        if let Err(err) = write_file_ensuring_parent(&dest, &md, false) {
            let _ = writeln!(stderr, "ratchet attest report: {err}");
            return ExitCode::Error;
        }
        let _ = writeln!(stdout, "wrote assurance report to {}", dest.display());
    } else {
        let _ = write!(stdout, "{md}");
    }
    ExitCode::Ok
}

pub fn run_attest_command(
    args: &[&str],
    cwd: &Path,
    executor: &dyn CommandExecutor,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> ExitCode {
    match args {
        ["keygen", rest @ ..] => run_keygen(rest, stdout, stderr),
        ["review-sign", rest @ ..] => run_review_sign(rest, cwd, executor, stdout, stderr),
        ["generate", rest @ ..] => run_generate(rest, cwd, stdout, stderr),
        ["verify", rest @ ..] => run_verify(rest, stdout, stderr),
        ["report", rest @ ..] => run_report(rest, stdout, stderr),
        [] => {
            let _ = writeln!(
                stderr,
                "ratchet attest: missing subcommand (keygen|review-sign|generate|verify|report)"
            );
            ExitCode::Usage
        }
        [other, ..] => {
            let _ = writeln!(stderr, "ratchet attest: unknown subcommand '{other}'");
            ExitCode::Usage
        }
    }
}
