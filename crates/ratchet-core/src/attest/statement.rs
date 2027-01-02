use super::metrics::{
    BiteMetrics, CoverageMetrics, FormalMetrics, MutationMetrics, SecurityMetrics,
};
use super::{
    AttestError, OidcEnvelope, ReviewAttestation, json_to_string_map, req_str, string_map_to_json,
};
use crate::json::{JsonValue, parse_json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct AssurancePredicate {
    pub commit_sha: String,
    pub tree_hash: String,
    pub artifact_sha256: String,
    pub ratchet_version: String,
    pub issued_at: String,
    pub guard_digests: BTreeMap<String, String>,
    pub holdout_digests: BTreeMap<String, String>,
    pub ground_truth_digests: BTreeMap<String, String>,
    pub coverage: CoverageMetrics,
    pub mutation: MutationMetrics,
    pub bites: BiteMetrics,
    pub formal: FormalMetrics,
    pub security: SecurityMetrics,
    pub review_attestation: Option<ReviewAttestation>,
}

impl AssurancePredicate {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("artifact_sha256"),
                JsonValue::Str(self.artifact_sha256.clone()),
            ),
            (String::from("bites"), self.bites.to_json_value()),
            (
                String::from("commit_sha"),
                JsonValue::Str(self.commit_sha.clone()),
            ),
            (String::from("coverage"), self.coverage.to_json_value()),
            (String::from("formal"), self.formal.to_json_value()),
            (
                String::from("ground_truth_digests"),
                string_map_to_json(&self.ground_truth_digests),
            ),
            (
                String::from("guard_digests"),
                string_map_to_json(&self.guard_digests),
            ),
            (
                String::from("holdout_digests"),
                string_map_to_json(&self.holdout_digests),
            ),
            (
                String::from("issued_at"),
                JsonValue::Str(self.issued_at.clone()),
            ),
            (String::from("mutation"), self.mutation.to_json_value()),
            (
                String::from("ratchet_version"),
                JsonValue::Str(self.ratchet_version.clone()),
            ),
            (
                String::from("review_attestation"),
                self.review_attestation
                    .as_ref()
                    .map_or(JsonValue::Null, ReviewAttestation::to_json_value),
            ),
            (String::from("security"), self.security.to_json_value()),
            (
                String::from("tree_hash"),
                JsonValue::Str(self.tree_hash.clone()),
            ),
        ])
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_json_value(val: &JsonValue) -> Result<Self, AttestError> {
        let review_attestation = match val.get("review_attestation") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(ReviewAttestation::from_json_value(v)?),
        };
        Ok(Self {
            commit_sha: req_str(val, "commit_sha")?,
            tree_hash: req_str(val, "tree_hash")?,
            artifact_sha256: req_str(val, "artifact_sha256")?,
            ratchet_version: req_str(val, "ratchet_version")?,
            issued_at: req_str(val, "issued_at")?,
            guard_digests: val
                .get("guard_digests")
                .map(json_to_string_map)
                .unwrap_or_default(),
            holdout_digests: val
                .get("holdout_digests")
                .map(json_to_string_map)
                .unwrap_or_default(),
            ground_truth_digests: val
                .get("ground_truth_digests")
                .map(json_to_string_map)
                .unwrap_or_default(),
            coverage: val
                .get("coverage")
                .map(CoverageMetrics::from_json_value)
                .unwrap_or_default(),
            mutation: val
                .get("mutation")
                .map(MutationMetrics::from_json_value)
                .unwrap_or_default(),
            bites: val
                .get("bites")
                .map(BiteMetrics::from_json_value)
                .unwrap_or_default(),
            formal: val
                .get("formal")
                .map(FormalMetrics::from_json_value)
                .unwrap_or_default(),
            security: val
                .get("security")
                .map(SecurityMetrics::from_json_value)
                .unwrap_or_default(),
            review_attestation,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssuranceSubject {
    pub name: String,
    pub sha256: String,
}

impl AssuranceSubject {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("digest"),
                JsonValue::Object(vec![(
                    String::from("sha256"),
                    JsonValue::Str(self.sha256.clone()),
                )]),
            ),
            (String::from("name"), JsonValue::Str(self.name.clone())),
        ])
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_json_value(val: &JsonValue) -> Result<Self, AttestError> {
        let name = req_str(val, "name")?;
        let digest = val
            .get("digest")
            .ok_or_else(|| AttestError::Invalid(String::from("subject missing 'digest'")))?;
        let sha256 = req_str(digest, "sha256")?;
        Ok(Self { name, sha256 })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssuranceStatement {
    pub statement_type: String,
    pub subject: Vec<AssuranceSubject>,
    pub predicate_type: String,
    pub predicate: AssurancePredicate,
}

impl AssuranceStatement {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("_type"),
                JsonValue::Str(self.statement_type.clone()),
            ),
            (String::from("predicate"), self.predicate.to_json_value()),
            (
                String::from("predicateType"),
                JsonValue::Str(self.predicate_type.clone()),
            ),
            (
                String::from("subject"),
                JsonValue::Array(
                    self.subject
                        .iter()
                        .map(AssuranceSubject::to_json_value)
                        .collect(),
                ),
            ),
        ])
    }

    #[must_use]
    pub fn canonical_json(&self) -> String {
        self.to_json_value().to_json()
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_json_value(val: &JsonValue) -> Result<Self, AttestError> {
        let statement_type = req_str(val, "_type")?;
        let predicate_type = req_str(val, "predicateType")?;
        let subj_arr = val
            .get("subject")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| AttestError::Invalid(String::from("statement missing 'subject'")))?;
        let mut subject = Vec::with_capacity(subj_arr.len());
        for item in subj_arr {
            subject.push(AssuranceSubject::from_json_value(item)?);
        }
        let pred_val = val
            .get("predicate")
            .ok_or_else(|| AttestError::Invalid(String::from("statement missing 'predicate'")))?;
        let predicate = AssurancePredicate::from_json_value(pred_val)?;
        Ok(Self {
            statement_type,
            subject,
            predicate_type,
            predicate,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssuranceBundle {
    pub envelope_type: String,
    pub scheme: String,
    pub signer_key_id: String,
    pub public_key_hex: String,
    pub oidc: Option<OidcEnvelope>,
    pub statement: AssuranceStatement,
    pub signature_hex: String,
}

impl AssuranceBundle {
    #[must_use]
    pub fn canonical_body_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("envelope_type"),
                JsonValue::Str(self.envelope_type.clone()),
            ),
            (
                String::from("oidc"),
                self.oidc
                    .as_ref()
                    .map_or(JsonValue::Null, OidcEnvelope::to_json_value),
            ),
            (
                String::from("public_key_hex"),
                JsonValue::Str(self.public_key_hex.clone()),
            ),
            (String::from("scheme"), JsonValue::Str(self.scheme.clone())),
            (
                String::from("signer_key_id"),
                JsonValue::Str(self.signer_key_id.clone()),
            ),
            (String::from("statement"), self.statement.to_json_value()),
        ])
        .to_json()
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("envelope_type"),
                JsonValue::Str(self.envelope_type.clone()),
            ),
            (
                String::from("oidc"),
                self.oidc
                    .as_ref()
                    .map_or(JsonValue::Null, OidcEnvelope::to_json_value),
            ),
            (
                String::from("public_key_hex"),
                JsonValue::Str(self.public_key_hex.clone()),
            ),
            (String::from("scheme"), JsonValue::Str(self.scheme.clone())),
            (
                String::from("signature_hex"),
                JsonValue::Str(self.signature_hex.clone()),
            ),
            (
                String::from("signer_key_id"),
                JsonValue::Str(self.signer_key_id.clone()),
            ),
            (String::from("statement"), self.statement.to_json_value()),
        ])
        .to_json()
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn parse_json(raw: &str) -> Result<Self, AttestError> {
        let val = parse_json(raw).map_err(|e| AttestError::Json(e.to_string()))?;
        let oidc = match val.get("oidc") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(OidcEnvelope::from_json_value(v)?),
        };
        let stmt_val = val
            .get("statement")
            .ok_or_else(|| AttestError::Invalid(String::from("bundle missing 'statement'")))?;
        Ok(Self {
            envelope_type: req_str(&val, "envelope_type")?,
            scheme: req_str(&val, "scheme")?,
            signer_key_id: req_str(&val, "signer_key_id")?,
            public_key_hex: req_str(&val, "public_key_hex")?,
            oidc,
            statement: AssuranceStatement::from_json_value(stmt_val)?,
            signature_hex: req_str(&val, "signature_hex")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationReport {
    pub valid: bool,
    pub checks: Vec<String>,
    pub errors: Vec<String>,
}

impl VerificationReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (
                String::from("checks"),
                JsonValue::Array(self.checks.iter().cloned().map(JsonValue::Str).collect()),
            ),
            (
                String::from("errors"),
                JsonValue::Array(self.errors.iter().cloned().map(JsonValue::Str).collect()),
            ),
            (String::from("valid"), JsonValue::Bool(self.valid)),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let status = if self.valid { "VALID" } else { "INVALID" };
        let _ = writeln!(out, "ratchet attest verify: {status}");
        for check in &self.checks {
            let _ = writeln!(out, "  [ok] {check}");
        }
        for err in &self.errors {
            let _ = writeln!(out, "  [fail] {err}");
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct VerifyBundleOptions {
    pub trusted_pubkey: Option<[u8; 32]>,
    pub review_pubkey: Option<[u8; 32]>,
    pub repo_root: Option<PathBuf>,
    pub expected_issuer: Option<String>,
    pub expected_subject: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GenerateBundleOptions {
    pub repo_root: PathBuf,
    pub artifact_path: PathBuf,
    pub seed: [u8; 32],
    pub signer_key_id: String,
    pub scheme: String,
    pub oidc_issuer: Option<String>,
    pub oidc_subject: Option<String>,
    pub oidc_workflow_ref: Option<String>,
    pub commit_override: Option<String>,
    pub tree_override: Option<String>,
    pub issued_at_override: Option<String>,
    pub review_attestation: Option<ReviewAttestation>,
    pub metrics_json: Option<PathBuf>,
    pub security_scans: BTreeMap<String, PathBuf>,
}
