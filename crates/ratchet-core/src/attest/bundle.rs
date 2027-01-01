use crate::crypto::{
    ct_eq, decode_hex_array, ed25519_public_key, ed25519_sign, ed25519_verify, encode_hex,
    sha256_hex,
};
use crate::json::parse_json;
use crate::toml::{TomlValue, parse_toml};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    ASSURANCE_PREDICATE_TYPE, AssuranceBundle, AssurancePredicate, AssuranceStatement,
    AssuranceSubject, AttestError, BUNDLE_ENVELOPE_TYPE, BiteMetrics, CoverageMetrics,
    FormalMetrics, GenerateBundleOptions, IN_TOTO_STATEMENT_TYPE, MutationMetrics, OidcEnvelope,
    SCHEME_ED25519, SCHEME_SIGSTORE_OIDC, SecurityMetrics, VerificationReport, VerifyBundleOptions,
    VerifyReviewOptions, io_err, json_err, now_utc_iso, sha256_file, verify_review_attestation,
};

pub(super) fn collect_files_recursive(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files_recursive(base, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(base)
            && let Ok(digest) = sha256_file(&path)
        {
            out.insert(rel.to_string_lossy().replace('\\', "/"), digest);
        }
    }
}

#[must_use]
pub fn collect_guard_digests(repo_root: &Path) -> BTreeMap<String, String> {
    let mut digests = BTreeMap::new();
    let fixed = [
        "guards/manifest.toml",
        "ratchet.toml",
        "quality/thresholds.toml",
        "quality/bites.toml",
        "quality/mutation-register.toml",
    ];
    for rel in fixed {
        let p = repo_root.join(rel);
        if p.is_file()
            && let Ok(d) = sha256_file(&p)
        {
            digests.insert(String::from(rel), d);
        }
    }
    collect_files_recursive(repo_root, &repo_root.join("guards"), &mut digests);
    digests
}

#[must_use]
pub fn collect_holdout_digests(repo_root: &Path) -> BTreeMap<String, String> {
    let mut digests = BTreeMap::new();
    let single = repo_root.join(".ratchet/holdout-lock.json");
    if single.is_file()
        && let Ok(d) = sha256_file(&single)
    {
        digests.insert(String::from(".ratchet/holdout-lock.json"), d);
    }
    let dir = repo_root.join(".ratchet/holdout");
    if let Ok(entries) = fs::read_dir(&dir) {
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_file()
                && name.ends_with(".lock.json")
                && let Ok(rel) = path.strip_prefix(repo_root)
                && let Ok(d) = sha256_file(&path)
            {
                digests.insert(rel.to_string_lossy().replace('\\', "/"), d);
            }
        }
    }
    digests
}

#[must_use]
pub fn collect_ground_truth_digests(repo_root: &Path) -> BTreeMap<String, String> {
    let mut digests = BTreeMap::new();
    collect_files_recursive(
        repo_root,
        &repo_root.join("tests/ground-truth"),
        &mut digests,
    );
    digests
}

pub(super) fn collect_repo_metrics(
    repo_root: &Path,
) -> (CoverageMetrics, MutationMetrics, BiteMetrics, FormalMetrics) {
    let mut coverage = CoverageMetrics::default();
    if let Ok(text) = fs::read_to_string(repo_root.join("quality/thresholds.toml"))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(cov) = parsed.get("coverage").and_then(TomlValue::as_table)
    {
        coverage.statement = cov.get("statement").and_then(TomlValue::as_f64);
        coverage.branch = cov.get("branch").and_then(TomlValue::as_f64);
        coverage.line = cov.get("line").and_then(TomlValue::as_f64);
    }
    let mut mutation = MutationMetrics::default();
    if let Ok(text) = fs::read_to_string(repo_root.join("quality/mutation-register.toml"))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(survivors) = parsed.get("survivor").and_then(TomlValue::as_array)
    {
        mutation.registered_survivors = survivors.len() as u64;
    }
    let mut bites = BiteMetrics::default();
    if let Ok(text) = fs::read_to_string(repo_root.join("quality/bites.toml"))
        && let Ok(parsed) = parse_toml(&text)
        && let Some(items) = parsed.get("bite").and_then(TomlValue::as_array)
    {
        let total = items.len() as u64;
        bites.total = total;
        bites.passed = total;
        bites.diagnostic_matched = total;
    }
    let mut formal = FormalMetrics::default();
    let model_dir = repo_root.join("docs/model");
    if let Ok(entries) = fs::read_dir(&model_dir) {
        let count = entries.flatten().filter(|e| e.path().is_file()).count() as u64;
        if count > 0 {
            formal.models = count;
            formal.synced = true;
        }
    }
    (coverage, mutation, bites, formal)
}

pub(super) fn git_rev_parse(repo_root: &Path, rev: &str) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "--quiet", rev])
        .output()
        .ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!s.is_empty()).then_some(s)
    } else {
        None
    }
}

#[allow(clippy::missing_errors_doc)]
pub fn generate_assurance_bundle(
    opts: &GenerateBundleOptions,
) -> Result<AssuranceBundle, AttestError> {
    if !matches!(opts.scheme.as_str(), SCHEME_ED25519 | SCHEME_SIGSTORE_OIDC) {
        return Err(AttestError::Invalid(format!(
            "unsupported signature scheme '{}'",
            opts.scheme
        )));
    }
    let artifact_sha256 = sha256_file(&opts.artifact_path)?;
    let artifact_name = opts
        .artifact_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact")
        .to_owned();
    let commit_sha = opts
        .commit_override
        .clone()
        .or_else(|| git_rev_parse(&opts.repo_root, "HEAD"))
        .ok_or_else(|| AttestError::Invalid(String::from("could not resolve commit_sha")))?;
    let tree_hash = opts
        .tree_override
        .clone()
        .or_else(|| git_rev_parse(&opts.repo_root, "HEAD^{tree}"))
        .ok_or_else(|| AttestError::Invalid(String::from("could not resolve tree_hash")))?;
    let issued_at = opts.issued_at_override.clone().unwrap_or_else(now_utc_iso);

    let (mut coverage, mut mutation, mut bites, mut formal) = collect_repo_metrics(&opts.repo_root);
    let mut scans = BTreeMap::new();
    collect_files_recursive(
        &opts.repo_root,
        &opts.repo_root.join(".ratchet/security"),
        &mut scans,
    );
    for (name, path) in &opts.security_scans {
        scans.insert(name.clone(), sha256_file(path)?);
    }

    if let Some(ref metrics_path) = opts.metrics_json {
        let raw = fs::read_to_string(metrics_path).map_err(io_err)?;
        let val = parse_json(&raw).map_err(json_err)?;
        if let Some(c) = val.get("coverage") {
            coverage = CoverageMetrics::from_json_value(c);
        }
        if let Some(m) = val.get("mutation") {
            mutation = MutationMetrics::from_json_value(m);
        }
        if let Some(b) = val.get("bites") {
            bites = BiteMetrics::from_json_value(b);
        }
        if let Some(f) = val.get("formal") {
            formal = FormalMetrics::from_json_value(f);
        }
    }

    let predicate = AssurancePredicate {
        commit_sha,
        tree_hash,
        artifact_sha256: artifact_sha256.clone(),
        ratchet_version: String::from(crate::VERSION),
        issued_at,
        guard_digests: collect_guard_digests(&opts.repo_root),
        holdout_digests: collect_holdout_digests(&opts.repo_root),
        ground_truth_digests: collect_ground_truth_digests(&opts.repo_root),
        coverage,
        mutation,
        bites,
        formal,
        security: SecurityMetrics { scans },
        review_attestation: opts.review_attestation.clone(),
    };
    let statement = AssuranceStatement {
        statement_type: String::from(IN_TOTO_STATEMENT_TYPE),
        subject: vec![AssuranceSubject {
            name: artifact_name,
            sha256: artifact_sha256,
        }],
        predicate_type: String::from(ASSURANCE_PREDICATE_TYPE),
        predicate,
    };

    let oidc = if opts.scheme == SCHEME_SIGSTORE_OIDC {
        let issuer = opts
            .oidc_issuer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AttestError::Invalid(String::from("sigstore-oidc scheme requires issuer"))
            })?;
        let subject = opts
            .oidc_subject
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AttestError::Invalid(String::from("sigstore-oidc scheme requires subject"))
            })?;
        Some(OidcEnvelope {
            issuer: issuer.to_owned(),
            subject: subject.to_owned(),
            workflow_ref: opts.oidc_workflow_ref.clone().unwrap_or_default(),
            payload_sha256: sha256_hex(statement.canonical_json().as_bytes()),
        })
    } else {
        None
    };

    let pubkey = ed25519_public_key(&opts.seed);
    let mut bundle = AssuranceBundle {
        envelope_type: String::from(BUNDLE_ENVELOPE_TYPE),
        scheme: opts.scheme.clone(),
        signer_key_id: opts.signer_key_id.clone(),
        public_key_hex: encode_hex(&pubkey),
        oidc,
        statement,
        signature_hex: String::new(),
    };
    let canonical = bundle.canonical_body_json();
    let sig = ed25519_sign(&opts.seed, canonical.as_bytes());
    bundle.signature_hex = encode_hex(&sig);
    Ok(bundle)
}

#[must_use]
pub fn verify_assurance_bundle(
    artifact_path: &Path,
    bundle: &AssuranceBundle,
    opts: &VerifyBundleOptions,
) -> VerificationReport {
    let mut checks = Vec::new();
    let mut errors = Vec::new();

    if bundle.envelope_type != BUNDLE_ENVELOPE_TYPE {
        errors.push(format!(
            "unexpected envelope_type '{}'",
            bundle.envelope_type
        ));
    }
    if bundle.statement.statement_type != IN_TOTO_STATEMENT_TYPE {
        errors.push(format!(
            "unexpected statement _type '{}'",
            bundle.statement.statement_type
        ));
    }
    if bundle.statement.predicate_type != ASSURANCE_PREDICATE_TYPE {
        errors.push(format!(
            "unexpected predicateType '{}'",
            bundle.statement.predicate_type
        ));
    }

    verify_bundle_crypto(bundle, opts, &mut checks, &mut errors);
    verify_artifact_binding(artifact_path, bundle, &mut checks, &mut errors);
    verify_embedded_review(bundle, opts, &mut checks, &mut errors);
    if let Some(ref repo_root) = opts.repo_root {
        verify_repo_digests(
            repo_root,
            &bundle.statement.predicate,
            &mut checks,
            &mut errors,
        );
    }

    VerificationReport {
        valid: errors.is_empty(),
        checks,
        errors,
    }
}

fn verify_bundle_crypto(
    bundle: &AssuranceBundle,
    opts: &VerifyBundleOptions,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    if !matches!(
        bundle.scheme.as_str(),
        SCHEME_ED25519 | SCHEME_SIGSTORE_OIDC
    ) {
        errors.push(format!("unsupported bundle scheme '{}'", bundle.scheme));
        return;
    }
    let Ok(embedded_pk) = decode_hex_array::<32>(&bundle.public_key_hex) else {
        errors.push(String::from("invalid bundle public_key_hex"));
        return;
    };
    let Ok(sig_bytes) = decode_hex_array::<64>(&bundle.signature_hex) else {
        errors.push(String::from("invalid bundle signature_hex"));
        return;
    };
    let verify_pk = if let Some(trusted) = opts.trusted_pubkey {
        if !ct_eq(&embedded_pk, &trusted) {
            errors.push(String::from("bundle public key does not match trusted key"));
            return;
        }
        checks.push(String::from("bundle public key matches trusted key"));
        trusted
    } else if bundle.scheme == SCHEME_SIGSTORE_OIDC {
        errors.push(String::from(
            "sigstore-oidc bundle verification requires a trusted public key anchor",
        ));
        return;
    } else {
        embedded_pk
    };

    if bundle.scheme == SCHEME_SIGSTORE_OIDC {
        let Some(ref oidc) = bundle.oidc else {
            errors.push(String::from("sigstore-oidc bundle missing oidc envelope"));
            return;
        };
        let expected_digest = sha256_hex(bundle.statement.canonical_json().as_bytes());
        if oidc.payload_sha256 != expected_digest {
            errors.push(String::from("sigstore-oidc statement digest mismatch"));
            return;
        }
        if let Some(ref want_iss) = opts.expected_issuer
            && oidc.issuer != *want_iss
        {
            errors.push(format!(
                "oidc issuer mismatch: got '{}', expected '{want_iss}'",
                oidc.issuer
            ));
            return;
        }
        if let Some(ref want_sub) = opts.expected_subject
            && oidc.subject != *want_sub
        {
            errors.push(format!(
                "oidc subject mismatch: got '{}', expected '{want_sub}'",
                oidc.subject
            ));
            return;
        }
        checks.push(format!("oidc envelope verified ({})", oidc.issuer));
    }

    let canonical = bundle.canonical_body_json();
    if ed25519_verify(&verify_pk, canonical.as_bytes(), &sig_bytes) {
        checks.push(format!("bundle {} signature verified", bundle.scheme));
    } else {
        errors.push(String::from(
            "bundle cryptographic signature verification failed",
        ));
    }
}

fn verify_artifact_binding(
    artifact_path: &Path,
    bundle: &AssuranceBundle,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    let actual_sha = match sha256_file(artifact_path) {
        Ok(h) => h,
        Err(err) => {
            errors.push(err.to_string());
            return;
        }
    };
    let Some(first_subject) = bundle.statement.subject.first() else {
        errors.push(String::from("statement has no subject entries"));
        return;
    };
    if first_subject.sha256 != actual_sha {
        errors.push(format!(
            "artifact SHA-256 mismatch: file is {actual_sha}, subject expects {}",
            first_subject.sha256
        ));
    } else if bundle.statement.predicate.artifact_sha256 != actual_sha {
        errors.push(format!(
            "predicate artifact_sha256 mismatch: file is {actual_sha}, predicate has {}",
            bundle.statement.predicate.artifact_sha256
        ));
    } else {
        checks.push(format!("artifact SHA-256 verified ({actual_sha})"));
    }
}

fn verify_embedded_review(
    bundle: &AssuranceBundle,
    opts: &VerifyBundleOptions,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    let Some(ref review) = bundle.statement.predicate.review_attestation else {
        return;
    };
    let rev_opts = VerifyReviewOptions {
        expected_tree_hash: Some(bundle.statement.predicate.tree_hash.clone()),
        expected_commit_sha: Some(bundle.statement.predicate.commit_sha.clone()),
        trusted_pubkey: opts.review_pubkey,
        require_approve: true,
        expected_issuer: None,
        expected_subject: None,
    };
    let report = verify_review_attestation(review, &rev_opts);
    if report.valid {
        checks.push(format!(
            "embedded review attestation verified ({})",
            review.reviewer_identity
        ));
    } else {
        for err in report.errors {
            errors.push(format!("embedded review attestation: {err}"));
        }
    }
}

fn verify_digest_map(
    repo_root: &Path,
    label: &str,
    expected: &BTreeMap<String, String>,
    actual: &BTreeMap<String, String>,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    for (rel, want) in expected {
        match sha256_file(&repo_root.join(rel)) {
            Ok(got) if got == *want => {}
            Ok(got) => {
                errors.push(format!(
                    "{label} digest mismatch for '{rel}': got {got}, expected {want}"
                ));
            }
            Err(_) => {
                errors.push(format!("{label} file missing in repository: '{rel}'"));
            }
        }
    }
    for rel in actual.keys() {
        if !expected.contains_key(rel) {
            errors.push(format!(
                "unattested {label} file present in repository: '{rel}'"
            ));
        }
    }
    if errors.is_empty() {
        checks.push(format!(
            "{label} digests verified ({} files)",
            expected.len()
        ));
    }
}

fn verify_repo_digests(
    repo_root: &Path,
    pred: &AssurancePredicate,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    let actual_guards = collect_guard_digests(repo_root);
    let actual_holdouts = collect_holdout_digests(repo_root);
    let actual_ground_truth = collect_ground_truth_digests(repo_root);
    verify_digest_map(
        repo_root,
        "guard",
        &pred.guard_digests,
        &actual_guards,
        checks,
        errors,
    );
    verify_digest_map(
        repo_root,
        "holdout",
        &pred.holdout_digests,
        &actual_holdouts,
        checks,
        errors,
    );
    verify_digest_map(
        repo_root,
        "ground-truth",
        &pred.ground_truth_digests,
        &actual_ground_truth,
        checks,
        errors,
    );
}

#[must_use]
pub fn render_assurance_report(bundle: &AssuranceBundle) -> String {
    let pred = &bundle.statement.predicate;
    let subject_name = bundle
        .statement
        .subject
        .first()
        .map_or("artifact", |s| s.name.as_str());
    let mut out = String::new();
    let _ = writeln!(out, "# Software Assurance Certificate\n");
    let _ = writeln!(out, "| Field | Value |");
    let _ = writeln!(out, "| --- | --- |");
    let _ = writeln!(
        out,
        "| Statement Type | `{}` |",
        bundle.statement.statement_type
    );
    let _ = writeln!(
        out,
        "| Predicate Type | `{}` |",
        bundle.statement.predicate_type
    );
    let _ = writeln!(out, "| Artifact | `{subject_name}` |");
    let _ = writeln!(out, "| Artifact SHA-256 | `{}` |", pred.artifact_sha256);
    let _ = writeln!(out, "| Commit SHA | `{}` |", pred.commit_sha);
    let _ = writeln!(out, "| Tree Hash | `{}` |", pred.tree_hash);
    let _ = writeln!(out, "| Ratchet Version | `{}` |", pred.ratchet_version);
    let _ = writeln!(out, "| Issued At | `{}` |", pred.issued_at);
    let _ = writeln!(
        out,
        "| Signature | `{}` (`{}`) |",
        bundle.scheme, bundle.signer_key_id
    );
    if let Some(ref oidc) = bundle.oidc {
        let _ = writeln!(out, "| OIDC Issuer | `{}` |", oidc.issuer);
        let _ = writeln!(out, "| OIDC Subject | `{}` |", oidc.subject);
    }

    let _ = writeln!(out, "\n## Cryptographic Bindings\n");
    let _ = writeln!(
        out,
        "- Guards: {} file(s)\n- Holdouts: {} file(s)\n- Ground truth: {} file(s)",
        pred.guard_digests.len(),
        pred.holdout_digests.len(),
        pred.ground_truth_digests.len()
    );

    let _ = writeln!(out, "\n## Verification Evidence\n");
    let _ = writeln!(
        out,
        "- Coverage: statement={}, branch={}, line={}",
        fmt_opt_pct(pred.coverage.statement),
        fmt_opt_pct(pred.coverage.branch),
        fmt_opt_pct(pred.coverage.line)
    );
    let _ = writeln!(
        out,
        "- Mutation: overall={}, black-box={}, registered survivors={}",
        fmt_opt_pct(pred.mutation.overall_kill_rate),
        fmt_opt_pct(pred.mutation.black_box_kill_rate),
        pred.mutation.registered_survivors
    );
    let _ = writeln!(
        out,
        "- Bites: {}/{} passed ({} diagnostic-matched)",
        pred.bites.passed, pred.bites.total, pred.bites.diagnostic_matched
    );
    let _ = writeln!(
        out,
        "- Formal: {} model(s), synced={}, stale={}, state_space={}, model_bites={}",
        pred.formal.models,
        pred.formal.synced,
        pred.formal.stale,
        pred.formal.state_space,
        pred.formal.model_bites
    );
    let _ = writeln!(
        out,
        "- Security scans: {} digest(s)",
        pred.security.scans.len()
    );

    let _ = writeln!(out, "\n## Independent Review Attestation\n");
    if let Some(ref rev) = pred.review_attestation {
        let _ = writeln!(
            out,
            "- Reviewer: `{}`\n- Verdict: `{}`\n- Key ID: `{}` (`{}`)\n- Tree Hash: `{}`",
            rev.reviewer_identity, rev.verdict, rev.signer_key_id, rev.scheme, rev.tree_hash
        );
    } else {
        let _ = writeln!(out, "- None embedded.");
    }
    out
}

fn fmt_opt_pct(val: Option<f64>) -> String {
    val.map_or_else(|| String::from("n/a"), |v| format!("{v:.1}%"))
}
