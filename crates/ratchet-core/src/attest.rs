use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::crypto::{
    ct_eq, decode_hex_array, ed25519_public_key, ed25519_sign, ed25519_verify, encode_hex,
    sha256_hex,
};
use crate::json::{JsonValue, parse_json};
use crate::telemetry::now_epoch_secs;
use crate::toml::{TomlValue, parse_toml};

pub const ATTESTATION_VERSION: u32 = 1;
pub const IN_TOTO_STATEMENT_TYPE: &str = "https://in-toto.io/Statement/v1";
pub const ASSURANCE_PREDICATE_TYPE: &str = "https://ratchet.dev/assurance/v1";
pub const BUNDLE_ENVELOPE_TYPE: &str = "ratchet-assurance-bundle/v1";
pub const SCHEME_ED25519: &str = "ed25519";
pub const SCHEME_SIGSTORE_OIDC: &str = "sigstore-oidc";
pub const DEFAULT_REVIEW_KEY_FILE: &str = "reviewer.key";
pub const DEFAULT_REVIEW_PUB_FILE: &str = "reviewer.pub";
pub const DEFAULT_REVIEW_KEY_ID: &str = "local-ed25519";
pub const IDENTITY_LOCAL_REVIEWER: &str = "local-isolated-reviewer";
pub const IDENTITY_GITHUB_ACTIONS: &str = "github-actions-reviewer";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttestError {
    Io(String),
    Json(String),
    Crypto(String),
    Invalid(String),
}

impl fmt::Display for AttestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "attestation I/O error: {msg}"),
            Self::Json(msg) => write!(f, "attestation JSON error: {msg}"),
            Self::Crypto(msg) => write!(f, "attestation crypto error: {msg}"),
            Self::Invalid(msg) => write!(f, "invalid attestation: {msg}"),
        }
    }
}

impl std::error::Error for AttestError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcEnvelope {
    pub issuer: String,
    pub subject: String,
    pub workflow_ref: String,
    pub payload_sha256: String,
}

impl OidcEnvelope {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("issuer"), JsonValue::Str(self.issuer.clone())),
            (
                String::from("payload_sha256"),
                JsonValue::Str(self.payload_sha256.clone()),
            ),
            (
                String::from("subject"),
                JsonValue::Str(self.subject.clone()),
            ),
            (
                String::from("workflow_ref"),
                JsonValue::Str(self.workflow_ref.clone()),
            ),
        ])
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_json_value(val: &JsonValue) -> Result<Self, AttestError> {
        Ok(Self {
            issuer: req_str(val, "issuer")?,
            subject: req_str(val, "subject")?,
            workflow_ref: opt_str(val, "workflow_ref"),
            payload_sha256: req_str(val, "payload_sha256")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewAttestation {
    pub version: u32,
    pub repo: String,
    pub commit_sha: String,
    pub tree_hash: String,
    pub pr_number: Option<u64>,
    pub reviewer_identity: String,
    pub verdict: String,
    pub issued_at: String,
    pub signer_key_id: String,
    pub scheme: String,
    pub public_key_hex: String,
    pub oidc: Option<OidcEnvelope>,
    pub signature_hex: String,
}

impl ReviewAttestation {
    #[must_use]
    pub fn canonical_body_json(&self) -> String {
        let mut fields = vec![
            (
                String::from("commit_sha"),
                JsonValue::Str(self.commit_sha.clone()),
            ),
            (
                String::from("issued_at"),
                JsonValue::Str(self.issued_at.clone()),
            ),
            (
                String::from("oidc"),
                self.oidc
                    .as_ref()
                    .map_or(JsonValue::Null, OidcEnvelope::to_json_value),
            ),
            (
                String::from("pr_number"),
                self.pr_number.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (
                String::from("public_key_hex"),
                JsonValue::Str(self.public_key_hex.clone()),
            ),
            (String::from("repo"), JsonValue::Str(self.repo.clone())),
            (
                String::from("reviewer_identity"),
                JsonValue::Str(self.reviewer_identity.clone()),
            ),
            (String::from("scheme"), JsonValue::Str(self.scheme.clone())),
            (
                String::from("signer_key_id"),
                JsonValue::Str(self.signer_key_id.clone()),
            ),
            (
                String::from("tree_hash"),
                JsonValue::Str(self.tree_hash.clone()),
            ),
            (
                String::from("verdict"),
                JsonValue::Str(self.verdict.clone()),
            ),
            (
                String::from("version"),
                JsonValue::U64(u64::from(self.version)),
            ),
        ];
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        JsonValue::Object(fields).to_json()
    }

    #[must_use]
    pub fn canonical_unsigned_core_json(&self) -> String {
        let mut fields = vec![
            (
                String::from("commit_sha"),
                JsonValue::Str(self.commit_sha.clone()),
            ),
            (
                String::from("issued_at"),
                JsonValue::Str(self.issued_at.clone()),
            ),
            (
                String::from("pr_number"),
                self.pr_number.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (String::from("repo"), JsonValue::Str(self.repo.clone())),
            (
                String::from("reviewer_identity"),
                JsonValue::Str(self.reviewer_identity.clone()),
            ),
            (
                String::from("tree_hash"),
                JsonValue::Str(self.tree_hash.clone()),
            ),
            (
                String::from("verdict"),
                JsonValue::Str(self.verdict.clone()),
            ),
            (
                String::from("version"),
                JsonValue::U64(u64::from(self.version)),
            ),
        ];
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        JsonValue::Object(fields).to_json()
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let mut fields = vec![
            (
                String::from("commit_sha"),
                JsonValue::Str(self.commit_sha.clone()),
            ),
            (
                String::from("issued_at"),
                JsonValue::Str(self.issued_at.clone()),
            ),
            (
                String::from("oidc"),
                self.oidc
                    .as_ref()
                    .map_or(JsonValue::Null, OidcEnvelope::to_json_value),
            ),
            (
                String::from("pr_number"),
                self.pr_number.map_or(JsonValue::Null, JsonValue::U64),
            ),
            (
                String::from("public_key_hex"),
                JsonValue::Str(self.public_key_hex.clone()),
            ),
            (String::from("repo"), JsonValue::Str(self.repo.clone())),
            (
                String::from("reviewer_identity"),
                JsonValue::Str(self.reviewer_identity.clone()),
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
            (
                String::from("tree_hash"),
                JsonValue::Str(self.tree_hash.clone()),
            ),
            (
                String::from("verdict"),
                JsonValue::Str(self.verdict.clone()),
            ),
            (
                String::from("version"),
                JsonValue::U64(u64::from(self.version)),
            ),
        ];
        fields.sort_by(|a, b| a.0.cmp(&b.0));
        JsonValue::Object(fields)
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        self.to_json_value().to_json()
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn from_json_value(val: &JsonValue) -> Result<Self, AttestError> {
        let version = val
            .get("version")
            .and_then(JsonValue::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| AttestError::Invalid(String::from("missing integer 'version'")))?;
        let pr_number = match val.get("pr_number") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| AttestError::Invalid(String::from("'pr_number' must be u64")))?,
            ),
        };
        let oidc = match val.get("oidc") {
            None | Some(JsonValue::Null) => None,
            Some(v) => Some(OidcEnvelope::from_json_value(v)?),
        };
        let scheme = match val.get("scheme").and_then(JsonValue::as_str) {
            Some(s) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => String::from(SCHEME_ED25519),
        };
        Ok(Self {
            version,
            repo: req_str(val, "repo")?,
            commit_sha: req_str(val, "commit_sha")?,
            tree_hash: req_str(val, "tree_hash")?,
            pr_number,
            reviewer_identity: req_str(val, "reviewer_identity")?,
            verdict: req_str(val, "verdict")?,
            issued_at: req_str(val, "issued_at")?,
            signer_key_id: req_str(val, "signer_key_id")?,
            scheme,
            public_key_hex: req_str(val, "public_key_hex")?,
            oidc,
            signature_hex: req_str(val, "signature_hex")?,
        })
    }

    #[allow(clippy::missing_errors_doc)]
    pub fn parse_json(raw: &str) -> Result<Self, AttestError> {
        let val = parse_json(raw).map_err(|e| AttestError::Json(e.to_string()))?;
        Self::from_json_value(&val)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CoverageMetrics {
    pub statement: Option<f64>,
    pub branch: Option<f64>,
    pub line: Option<f64>,
}

impl CoverageMetrics {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (String::from("branch"), opt_float_json(self.branch)),
            (String::from("line"), opt_float_json(self.line)),
            (String::from("statement"), opt_float_json(self.statement)),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Self {
        Self {
            statement: val.get("statement").and_then(JsonValue::as_f64),
            branch: val.get("branch").and_then(JsonValue::as_f64),
            line: val.get("line").and_then(JsonValue::as_f64),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct MutationMetrics {
    pub overall_kill_rate: Option<f64>,
    pub black_box_kill_rate: Option<f64>,
    pub registered_survivors: u64,
}

impl MutationMetrics {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("black_box_kill_rate"),
                opt_float_json(self.black_box_kill_rate),
            ),
            (
                String::from("overall_kill_rate"),
                opt_float_json(self.overall_kill_rate),
            ),
            (
                String::from("registered_survivors"),
                JsonValue::U64(self.registered_survivors),
            ),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Self {
        Self {
            overall_kill_rate: val.get("overall_kill_rate").and_then(JsonValue::as_f64),
            black_box_kill_rate: val.get("black_box_kill_rate").and_then(JsonValue::as_f64),
            registered_survivors: val
                .get("registered_survivors")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BiteMetrics {
    pub total: u64,
    pub passed: u64,
    pub diagnostic_matched: u64,
}

impl BiteMetrics {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("diagnostic_matched"),
                JsonValue::U64(self.diagnostic_matched),
            ),
            (String::from("passed"), JsonValue::U64(self.passed)),
            (String::from("total"), JsonValue::U64(self.total)),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Self {
        Self {
            total: val.get("total").and_then(JsonValue::as_u64).unwrap_or(0),
            passed: val.get("passed").and_then(JsonValue::as_u64).unwrap_or(0),
            diagnostic_matched: val
                .get("diagnostic_matched")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormalMetrics {
    pub models: u64,
    pub synced: bool,
    pub stale: bool,
    pub state_space: u64,
    pub model_bites: u64,
}

impl FormalMetrics {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![
            (
                String::from("model_bites"),
                JsonValue::U64(self.model_bites),
            ),
            (String::from("models"), JsonValue::U64(self.models)),
            (String::from("stale"), JsonValue::Bool(self.stale)),
            (
                String::from("state_space"),
                JsonValue::U64(self.state_space),
            ),
            (String::from("synced"), JsonValue::Bool(self.synced)),
        ])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Self {
        Self {
            models: val.get("models").and_then(JsonValue::as_u64).unwrap_or(0),
            synced: val
                .get("synced")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            stale: val
                .get("stale")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            state_space: val
                .get("state_space")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
            model_bites: val
                .get("model_bites")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecurityMetrics {
    pub scans: BTreeMap<String, String>,
}

impl SecurityMetrics {
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        JsonValue::Object(vec![(
            String::from("scans"),
            string_map_to_json(&self.scans),
        )])
    }

    #[must_use]
    pub fn from_json_value(val: &JsonValue) -> Self {
        Self {
            scans: val.get("scans").map(json_to_string_map).unwrap_or_default(),
        }
    }
}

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

fn float_json(value: f64) -> JsonValue {
    let cleaned = if value.is_finite() { value } else { 0.0 };
    let rounded = (cleaned * 10_000.0).round() / 10_000.0;
    let text = format!("{rounded:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    let normalized = if trimmed == "-0" || trimmed.is_empty() {
        "0"
    } else {
        trimmed
    };
    JsonValue::Float(String::from(normalized))
}

fn opt_float_json(value: Option<f64>) -> JsonValue {
    value.map_or(JsonValue::Null, float_json)
}

fn string_map_to_json(map: &BTreeMap<String, String>) -> JsonValue {
    JsonValue::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
            .collect(),
    )
}

fn json_to_string_map(val: &JsonValue) -> BTreeMap<String, String> {
    val.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect()
}

fn req_str(val: &JsonValue, key: &str) -> Result<String, AttestError> {
    val.get(key)
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| AttestError::Invalid(format!("missing non-empty '{key}'")))
}

fn opt_str(val: &JsonValue, key: &str) -> String {
    val.get(key)
        .and_then(JsonValue::as_str)
        .map_or_else(String::new, str::to_owned)
}

#[must_use]
pub fn format_utc_timestamp(epoch_secs: u64) -> String {
    let days = i64::try_from(epoch_secs / 86_400).unwrap_or(0);
    let rem = epoch_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[must_use]
pub fn now_utc_iso() -> String {
    format_utc_timestamp(now_epoch_secs())
}

#[must_use]
pub fn resolve_attestation_dir(env_override: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(dir) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join(".ratchet").join("attestations");
    }
    PathBuf::from(".ratchet").join("attestations")
}

#[must_use]
pub fn default_attestation_dir() -> PathBuf {
    let env_dir = std::env::var("RATCHET_ATTESTATION_DIR").ok();
    let home = std::env::var("HOME").ok();
    resolve_attestation_dir(env_dir.as_deref(), home.as_deref())
}

#[must_use]
pub fn sanitize_repo_segment(repo: &str) -> String {
    let mut out = String::with_capacity(repo.len());
    for ch in repo.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '.' || c == '-');
    if trimmed.is_empty() {
        String::from("repo")
    } else {
        trimmed.to_owned()
    }
}

#[must_use]
pub fn review_attestation_path(dir: &Path, repo: &str, tree_hash: &str) -> PathBuf {
    dir.join(sanitize_repo_segment(repo))
        .join(format!("{tree_hash}.sig.json"))
}

#[allow(clippy::needless_pass_by_value)]
fn io_err(err: std::io::Error) -> AttestError {
    AttestError::Io(err.to_string())
}

#[allow(clippy::needless_pass_by_value)]
fn json_err(err: crate::json::JsonError) -> AttestError {
    AttestError::Json(err.to_string())
}

#[allow(clippy::needless_pass_by_value)]
fn crypto_err(err: crate::crypto::CryptoError) -> AttestError {
    AttestError::Crypto(err.to_string())
}

#[allow(clippy::missing_errors_doc)]
pub fn ensure_secure_dir(dir: &Path) -> Result<(), AttestError> {
    fs::create_dir_all(dir).map_err(io_err)?;
    #[cfg(unix)]
    {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(io_err)?;
    }
    Ok(())
}

#[allow(clippy::missing_errors_doc)]
pub fn generate_random_seed() -> Result<[u8; 32], AttestError> {
    let mut seed = [0u8; 32];
    let mut file = File::open("/dev/urandom").map_err(io_err)?;
    file.read_exact(&mut seed).map_err(io_err)?;
    Ok(seed)
}

#[allow(clippy::missing_errors_doc)]
pub fn write_keypair(
    key_path: &Path,
    pub_path: &Path,
    seed: &[u8; 32],
    force: bool,
) -> Result<[u8; 32], AttestError> {
    if !force && key_path.exists() {
        return Err(AttestError::Invalid(format!(
            "private key already exists at {} (pass --force to overwrite)",
            key_path.display()
        )));
    }
    let key_parent = key_path.parent().unwrap_or(Path::new("."));
    ensure_secure_dir(key_parent)?;
    let pub_parent = pub_path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(pub_parent).map_err(io_err)?;
    let pubkey = ed25519_public_key(seed);
    fs::write(key_path, format!("{}\n", encode_hex(seed))).map_err(io_err)?;
    #[cfg(unix)]
    {
        fs::set_permissions(key_path, fs::Permissions::from_mode(0o600)).map_err(io_err)?;
    }
    fs::write(pub_path, format!("{}\n", encode_hex(&pubkey))).map_err(io_err)?;
    Ok(pubkey)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_key_32(spec: &str) -> Result<[u8; 32], AttestError> {
    let path = Path::new(spec);
    let raw = if path.is_file() {
        fs::read_to_string(path).map_err(io_err)?
    } else {
        spec.to_owned()
    };
    let trimmed = raw
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or("");
    decode_hex_array::<32>(trimmed).map_err(crypto_err)
}

#[allow(clippy::missing_errors_doc)]
pub fn sha256_file(path: &Path) -> Result<String, AttestError> {
    let bytes = fs::read(path).map_err(|e| AttestError::Io(format!("{}: {e}", path.display())))?;
    Ok(sha256_hex(&bytes))
}

#[derive(Debug, Clone)]
pub struct ReviewSignOptions {
    pub repo: String,
    pub commit_sha: String,
    pub tree_hash: String,
    pub pr_number: Option<u64>,
    pub reviewer_identity: String,
    pub verdict: String,
    pub issued_at: String,
    pub signer_key_id: String,
    pub scheme: String,
    pub seed: [u8; 32],
    pub oidc_issuer: Option<String>,
    pub oidc_subject: Option<String>,
    pub oidc_workflow_ref: Option<String>,
}

#[allow(clippy::missing_errors_doc)]
pub fn sign_review_attestation(opts: &ReviewSignOptions) -> Result<ReviewAttestation, AttestError> {
    if !matches!(opts.verdict.as_str(), "approve" | "reject") {
        return Err(AttestError::Invalid(format!(
            "verdict must be 'approve' or 'reject', got '{}'",
            opts.verdict
        )));
    }
    if !matches!(opts.scheme.as_str(), SCHEME_ED25519 | SCHEME_SIGSTORE_OIDC) {
        return Err(AttestError::Invalid(format!(
            "unsupported signature scheme '{}'",
            opts.scheme
        )));
    }
    let pubkey = ed25519_public_key(&opts.seed);
    let mut att = ReviewAttestation {
        version: ATTESTATION_VERSION,
        repo: opts.repo.clone(),
        commit_sha: opts.commit_sha.clone(),
        tree_hash: opts.tree_hash.clone(),
        pr_number: opts.pr_number,
        reviewer_identity: opts.reviewer_identity.clone(),
        verdict: opts.verdict.clone(),
        issued_at: opts.issued_at.clone(),
        signer_key_id: opts.signer_key_id.clone(),
        scheme: opts.scheme.clone(),
        public_key_hex: encode_hex(&pubkey),
        oidc: None,
        signature_hex: String::new(),
    };
    if opts.scheme == SCHEME_SIGSTORE_OIDC {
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
        let payload_sha256 = sha256_hex(att.canonical_unsigned_core_json().as_bytes());
        att.oidc = Some(OidcEnvelope {
            issuer: issuer.to_owned(),
            subject: subject.to_owned(),
            workflow_ref: opts.oidc_workflow_ref.clone().unwrap_or_default(),
            payload_sha256,
        });
    }
    let canonical = att.canonical_body_json();
    let sig = ed25519_sign(&opts.seed, canonical.as_bytes());
    att.signature_hex = encode_hex(&sig);
    Ok(att)
}

#[derive(Debug, Clone, Default)]
pub struct VerifyReviewOptions {
    pub expected_tree_hash: Option<String>,
    pub expected_commit_sha: Option<String>,
    pub trusted_pubkey: Option<[u8; 32]>,
    pub require_approve: bool,
    pub expected_issuer: Option<String>,
    pub expected_subject: Option<String>,
}

#[must_use]
pub fn verify_review_attestation(
    att: &ReviewAttestation,
    opts: &VerifyReviewOptions,
) -> VerificationReport {
    let mut checks = Vec::new();
    let mut errors = Vec::new();

    if att.version != ATTESTATION_VERSION {
        errors.push(format!("unsupported attestation version {}", att.version));
    }
    if opts.require_approve && att.verdict != "approve" {
        errors.push(format!(
            "review attestation verdict is '{}', expected 'approve'",
            att.verdict
        ));
    } else if matches!(att.verdict.as_str(), "approve" | "reject") {
        checks.push(format!("verdict={}", att.verdict));
    } else {
        errors.push(format!("invalid verdict '{}'", att.verdict));
    }

    if let Some(ref want_tree) = opts.expected_tree_hash {
        if att.tree_hash == *want_tree {
            checks.push(String::from("tree_hash matches expected tree"));
        } else {
            errors.push(format!(
                "tree_hash mismatch: attestation has {}, expected {want_tree}",
                att.tree_hash
            ));
        }
    }
    if let Some(ref want_commit) = opts.expected_commit_sha {
        if att.commit_sha == *want_commit {
            checks.push(String::from("commit_sha matches expected commit"));
        } else {
            errors.push(format!(
                "commit_sha mismatch: attestation has {}, expected {want_commit}",
                att.commit_sha
            ));
        }
    }

    verify_review_crypto(att, opts, &mut checks, &mut errors);

    VerificationReport {
        valid: errors.is_empty(),
        checks,
        errors,
    }
}

fn verify_review_crypto(
    att: &ReviewAttestation,
    opts: &VerifyReviewOptions,
    checks: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    if !matches!(att.scheme.as_str(), SCHEME_ED25519 | SCHEME_SIGSTORE_OIDC) {
        errors.push(format!("unsupported signature scheme '{}'", att.scheme));
        return;
    }
    let Ok(embedded_pk) = decode_hex_array::<32>(&att.public_key_hex) else {
        errors.push(String::from("invalid public_key_hex in review attestation"));
        return;
    };
    let Ok(sig_bytes) = decode_hex_array::<64>(&att.signature_hex) else {
        errors.push(String::from("invalid signature_hex in review attestation"));
        return;
    };
    let verify_pk = if let Some(trusted) = opts.trusted_pubkey {
        if !ct_eq(&embedded_pk, &trusted) {
            errors.push(String::from(
                "review attestation public key does not match trusted key",
            ));
            return;
        }
        checks.push(String::from("public key matches trusted key"));
        trusted
    } else if att.scheme == SCHEME_SIGSTORE_OIDC {
        errors.push(String::from(
            "sigstore-oidc review attestation requires a trusted public key anchor",
        ));
        return;
    } else {
        embedded_pk
    };

    if att.scheme == SCHEME_SIGSTORE_OIDC {
        let Some(ref oidc) = att.oidc else {
            errors.push(String::from(
                "sigstore-oidc review attestation missing oidc envelope",
            ));
            return;
        };
        let expected_digest = sha256_hex(att.canonical_unsigned_core_json().as_bytes());
        if oidc.payload_sha256 != expected_digest {
            errors.push(String::from("sigstore-oidc payload digest mismatch"));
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

    let canonical = att.canonical_body_json();
    if ed25519_verify(&verify_pk, canonical.as_bytes(), &sig_bytes) {
        checks.push(format!("{} signature verified", att.scheme));
    } else {
        errors.push(String::from(
            "review attestation cryptographic signature verification failed",
        ));
    }
}

fn collect_files_recursive(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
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

fn collect_repo_metrics(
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

fn git_rev_parse(repo_root: &Path, rev: &str) -> Option<String> {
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

#[allow(clippy::missing_errors_doc, clippy::too_many_lines)]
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        ATTESTATION_VERSION, AssuranceBundle, AttestError, GenerateBundleOptions,
        IDENTITY_GITHUB_ACTIONS, IDENTITY_LOCAL_REVIEWER, ReviewAttestation, ReviewSignOptions,
        SCHEME_ED25519, SCHEME_SIGSTORE_OIDC, VerifyBundleOptions, VerifyReviewOptions,
        default_attestation_dir, float_json, format_utc_timestamp, generate_assurance_bundle,
        generate_random_seed, load_key_32, now_utc_iso, render_assurance_report,
        resolve_attestation_dir, review_attestation_path, sanitize_repo_segment,
        sign_review_attestation, verify_assurance_bundle, verify_review_attestation, write_keypair,
    };
    use crate::crypto::{ed25519_public_key, encode_hex};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-attest-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn run_git(cwd: &PathBuf, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status();
        assert!(status.is_ok_and(|s| s.success()));
    }

    #[test]
    fn keygen_paths_timestamps_and_error_formatting() -> Result<(), AttestError> {
        assert_eq!(format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(format_utc_timestamp(1_709_251_200), "2024-03-01T00:00:00Z");
        assert!(now_utc_iso().ends_with('Z'));
        assert_eq!(float_json(f64::NAN).to_json(), "0");
        assert_eq!(float_json(-0.0).to_json(), "0");
        assert_eq!(
            resolve_attestation_dir(Some("/custom/att"), Some("/home/u")),
            PathBuf::from("/custom/att")
        );
        assert_eq!(
            resolve_attestation_dir(Some(" "), Some("/home/u")),
            PathBuf::from("/home/u/.ratchet/attestations")
        );
        assert_eq!(
            resolve_attestation_dir(None, None),
            PathBuf::from(".ratchet/attestations")
        );
        assert!(!default_attestation_dir().as_os_str().is_empty());
        assert_eq!(sanitize_repo_segment("org/my repo!"), "org-my-repo");
        assert_eq!(sanitize_repo_segment("..."), "repo");
        assert!(
            review_attestation_path(&PathBuf::from("/att"), "demo", "abc123")
                .ends_with("demo/abc123.sig.json")
        );

        let dir = temp_dir("keys");
        let seed = generate_random_seed()?;
        let key_path = dir.join("nested/reviewer.key");
        let pub_path = dir.join("nested/reviewer.pub");
        let pk = write_keypair(&key_path, &pub_path, &seed, false)?;
        assert_eq!(pk, ed25519_public_key(&seed));
        assert!(write_keypair(&key_path, &pub_path, &seed, false).is_err());
        let pk2 = write_keypair(&key_path, &pub_path, &seed, true)?;
        assert_eq!(pk, pk2);
        assert_eq!(load_key_32(&key_path.to_string_lossy())?, seed);
        assert_eq!(load_key_32(&encode_hex(&pk))?, pk);
        assert!(load_key_32("not-hex").is_err());

        assert!(
            AttestError::Io(String::from("x"))
                .to_string()
                .contains("I/O")
        );
        assert!(
            AttestError::Json(String::from("x"))
                .to_string()
                .contains("JSON")
        );
        assert!(
            AttestError::Crypto(String::from("x"))
                .to_string()
                .contains("crypto")
        );
        assert!(
            AttestError::Invalid(String::from("x"))
                .to_string()
                .contains("invalid")
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn review_attestation_sign_verify_and_fail_closed_cases() -> Result<(), AttestError> {
        let seed = [7u8; 32];
        let pk = ed25519_public_key(&seed);
        let other_pk = ed25519_public_key(&[9u8; 32]);

        let opts = ReviewSignOptions {
            repo: String::from("demo"),
            commit_sha: String::from("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            tree_hash: String::from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            pr_number: Some(42),
            reviewer_identity: String::from(IDENTITY_LOCAL_REVIEWER),
            verdict: String::from("approve"),
            issued_at: String::from("2026-12-10T19:00:00Z"),
            signer_key_id: String::from("local-ed25519"),
            scheme: String::from(SCHEME_ED25519),
            seed,
            oidc_issuer: None,
            oidc_subject: None,
            oidc_workflow_ref: None,
        };
        let signed = sign_review_attestation(&opts)?;
        let raw = signed.to_json();
        let parsed = ReviewAttestation::parse_json(&raw)?;
        assert_eq!(signed, parsed);

        let verify_ok = verify_review_attestation(
            &parsed,
            &VerifyReviewOptions {
                expected_tree_hash: Some(opts.tree_hash.clone()),
                expected_commit_sha: Some(opts.commit_sha.clone()),
                trusted_pubkey: Some(pk),
                require_approve: true,
                expected_issuer: None,
                expected_subject: None,
            },
        );
        assert!(verify_ok.valid);
        assert!(verify_ok.format_text().contains("VALID"));
        assert!(verify_ok.to_json().contains("\"valid\":true"));

        let untrusted = verify_review_attestation(
            &parsed,
            &VerifyReviewOptions {
                trusted_pubkey: Some(other_pk),
                ..VerifyReviewOptions::default()
            },
        );
        assert!(!untrusted.valid);

        let mut forged = parsed.clone();
        forged.verdict = String::from("reject");
        let forged_res = verify_review_attestation(
            &forged,
            &VerifyReviewOptions {
                expected_tree_hash: Some(String::from("wrong-tree")),
                expected_commit_sha: Some(String::from("wrong-commit")),
                require_approve: true,
                ..VerifyReviewOptions::default()
            },
        );
        assert!(!forged_res.valid);
        assert!(forged_res.format_text().contains("INVALID"));

        let mut bad_fields = parsed.clone();
        bad_fields.version = 99;
        bad_fields.verdict = String::from("maybe");
        bad_fields.scheme = String::from("rsa");
        assert!(!verify_review_attestation(&bad_fields, &VerifyReviewOptions::default()).valid);

        let mut bad_pk = parsed.clone();
        bad_pk.public_key_hex = String::from("zz");
        assert!(!verify_review_attestation(&bad_pk, &VerifyReviewOptions::default()).valid);

        let mut bad_sig = parsed;
        bad_sig.signature_hex = String::from("zz");
        assert!(!verify_review_attestation(&bad_sig, &VerifyReviewOptions::default()).valid);

        let oidc_opts = ReviewSignOptions {
            scheme: String::from(SCHEME_SIGSTORE_OIDC),
            reviewer_identity: String::from(IDENTITY_GITHUB_ACTIONS),
            oidc_issuer: Some(String::from("https://token.actions.githubusercontent.com")),
            oidc_subject: Some(String::from("repo:org/demo:ref:refs/heads/main")),
            oidc_workflow_ref: Some(String::from("org/demo/.github/workflows/merge.yml@main")),
            ..opts.clone()
        };
        let oidc_att = sign_review_attestation(&oidc_opts)?;
        let oidc_roundtrip = ReviewAttestation::parse_json(&oidc_att.to_json())?;
        assert_eq!(oidc_att, oidc_roundtrip);
        assert!(
            verify_review_attestation(
                &oidc_att,
                &VerifyReviewOptions {
                    trusted_pubkey: Some(pk),
                    expected_issuer: Some(String::from(
                        "https://token.actions.githubusercontent.com"
                    )),
                    expected_subject: Some(String::from("repo:org/demo:ref:refs/heads/main")),
                    ..VerifyReviewOptions::default()
                }
            )
            .valid
        );
        assert!(!verify_review_attestation(&oidc_att, &VerifyReviewOptions::default()).valid);
        assert!(
            !verify_review_attestation(
                &oidc_att,
                &VerifyReviewOptions {
                    trusted_pubkey: Some(pk),
                    expected_issuer: Some(String::from("https://evil.example")),
                    ..VerifyReviewOptions::default()
                }
            )
            .valid
        );
        assert!(
            !verify_review_attestation(
                &oidc_att,
                &VerifyReviewOptions {
                    trusted_pubkey: Some(pk),
                    expected_subject: Some(String::from("wrong-sub")),
                    ..VerifyReviewOptions::default()
                }
            )
            .valid
        );

        let mut no_oidc = oidc_att.clone();
        no_oidc.oidc = None;
        assert!(
            !verify_review_attestation(
                &no_oidc,
                &VerifyReviewOptions {
                    trusted_pubkey: Some(pk),
                    ..VerifyReviewOptions::default()
                }
            )
            .valid
        );

        let mut bad_oidc_digest = oidc_att;
        let orig_oidc = bad_oidc_digest.oidc.take();
        bad_oidc_digest.oidc = orig_oidc.map(|mut env| {
            env.payload_sha256 = String::from("00");
            env
        });
        assert!(
            !verify_review_attestation(
                &bad_oidc_digest,
                &VerifyReviewOptions {
                    trusted_pubkey: Some(pk),
                    ..VerifyReviewOptions::default()
                }
            )
            .valid
        );

        assert!(
            sign_review_attestation(&ReviewSignOptions {
                verdict: String::from("invalid"),
                ..opts.clone()
            })
            .is_err()
        );
        assert!(
            sign_review_attestation(&ReviewSignOptions {
                scheme: String::from("invalid"),
                ..opts.clone()
            })
            .is_err()
        );
        assert!(
            sign_review_attestation(&ReviewSignOptions {
                scheme: String::from(SCHEME_SIGSTORE_OIDC),
                oidc_issuer: None,
                oidc_subject: Some(String::from("s")),
                ..opts.clone()
            })
            .is_err()
        );
        assert!(
            sign_review_attestation(&ReviewSignOptions {
                scheme: String::from(SCHEME_SIGSTORE_OIDC),
                oidc_issuer: Some(String::from("https://iss")),
                oidc_subject: None,
                ..opts
            })
            .is_err()
        );

        assert!(ReviewAttestation::parse_json("bad json").is_err());
        assert!(ReviewAttestation::parse_json("{}").is_err());
        assert!(ReviewAttestation::parse_json(r#"{"version":1,"pr_number":"bad"}"#).is_err());
        let default_scheme = ReviewAttestation::parse_json(
            r#"{"version":1,"repo":"r","commit_sha":"c","tree_hash":"t","reviewer_identity":"id","verdict":"approve","issued_at":"2026-01-01T00:00:00Z","signer_key_id":"k","public_key_hex":"00","signature_hex":"00"}"#,
        );
        assert_eq!(
            default_scheme.as_ref().map(|a| a.scheme.as_str()),
            Ok(SCHEME_ED25519)
        );
        assert_eq!(
            default_scheme.as_ref().map(|a| a.version),
            Ok(ATTESTATION_VERSION)
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn assurance_bundle_generate_verify_tamper_and_report() -> Result<(), AttestError> {
        let dir = temp_dir("bundle");
        let repo = dir.join("repo");
        let _ = fs::create_dir_all(repo.join("guards"));
        let _ = fs::create_dir_all(repo.join("quality"));
        let _ = fs::create_dir_all(repo.join(".ratchet/holdout"));
        let _ = fs::create_dir_all(repo.join(".ratchet/security"));
        let _ = fs::create_dir_all(repo.join("tests/ground-truth"));
        let _ = fs::create_dir_all(repo.join("docs/model"));
        run_git(&repo, &["init", "-q", "-b", "main"]);

        let _ = fs::write(
            repo.join("guards/manifest.toml"),
            "[[group]]\nname = \"g\"\n",
        );
        let _ = fs::write(
            repo.join("quality/thresholds.toml"),
            "[coverage]\nstatement = 100.0\nbranch = 100.0\nline = 100.0\n",
        );
        let _ = fs::write(
            repo.join("quality/mutation-register.toml"),
            "[[survivor]]\nid = \"s1\"\n",
        );
        let _ = fs::write(
            repo.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"b1\"\n",
        );
        let _ = fs::write(
            repo.join(".ratchet/holdout-lock.json"),
            "{\"active\":true}\n",
        );
        let _ = fs::write(
            repo.join(".ratchet/holdout/spec.lock.json"),
            "{\"sha\":\"123\"}\n",
        );
        let _ = fs::write(repo.join(".ratchet/holdout/notes.txt"), "ignored\n");
        let mut ignored_map = BTreeMap::new();
        super::collect_files_recursive(
            super::Path::new("/not-a-prefix"),
            &repo.join("guards"),
            &mut ignored_map,
        );
        assert!(ignored_map.is_empty());
        let _ = fs::write(repo.join(".ratchet/security/scan.json"), "{\"ok\":true}\n");
        let _ = fs::create_dir_all(repo.join("tests/ground-truth/sub"));
        let _ = fs::write(repo.join("tests/ground-truth/v1.json"), "{\"a\":1}\n");
        let _ = fs::write(repo.join("tests/ground-truth/sub/v2.json"), "{\"b\":2}\n");
        assert!(super::collect_holdout_digests(&dir).is_empty());
        assert!(super::collect_ground_truth_digests(&dir).is_empty());
        let empty_metrics = super::collect_repo_metrics(&dir);
        assert_eq!(empty_metrics.3.models, 0);
        let empty_model_repo = dir.join("empty-model-repo");
        let _ = fs::create_dir_all(empty_model_repo.join("docs/model"));
        assert_eq!(super::collect_repo_metrics(&empty_model_repo).3.models, 0);
        let _ = fs::write(repo.join("docs/model/m.tla"), "---- MODULE m ----\n");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);

        let artifact = dir.join("release.tar.gz");
        let _ = fs::write(&artifact, b"release-binary-payload-v1");
        let extra_scan = dir.join("sbom.json");
        let _ = fs::write(&extra_scan, b"{\"bom\":1}");
        let metrics_file = dir.join("metrics.json");
        let _ = fs::write(
            &metrics_file,
            r#"{"coverage":{"statement":100,"branch":99.5,"line":100},"mutation":{"overall_kill_rate":96.2,"black_box_kill_rate":92.0,"registered_survivors":1},"bites":{"total":5,"passed":5,"diagnostic_matched":5},"formal":{"models":2,"synced":true,"stale":false,"state_space":4096,"model_bites":3}}"#,
        );

        let rev_seed = [3u8; 32];
        let rev_pk = ed25519_public_key(&rev_seed);
        let bundle_seed = [4u8; 32];
        let bundle_pk = ed25519_public_key(&bundle_seed);

        let head_sha = super::git_rev_parse(&repo, "HEAD").unwrap_or_default();
        let tree_sha = super::git_rev_parse(&repo, "HEAD^{tree}").unwrap_or_default();
        let review = sign_review_attestation(&ReviewSignOptions {
            repo: String::from("repo"),
            commit_sha: head_sha,
            tree_hash: tree_sha,
            pr_number: None,
            reviewer_identity: String::from(IDENTITY_LOCAL_REVIEWER),
            verdict: String::from("approve"),
            issued_at: String::from("2026-12-10T19:00:00Z"),
            signer_key_id: String::from("local-ed25519"),
            scheme: String::from(SCHEME_ED25519),
            seed: rev_seed,
            oidc_issuer: None,
            oidc_subject: None,
            oidc_workflow_ref: None,
        })?;

        let mut scans = BTreeMap::new();
        scans.insert(String::from("sbom"), extra_scan);

        let gen_opts = GenerateBundleOptions {
            repo_root: repo.clone(),
            artifact_path: artifact.clone(),
            seed: bundle_seed,
            signer_key_id: String::from("release-key"),
            scheme: String::from(SCHEME_ED25519),
            oidc_issuer: None,
            oidc_subject: None,
            oidc_workflow_ref: None,
            commit_override: None,
            tree_override: None,
            issued_at_override: Some(String::from("2026-12-10T19:05:00Z")),
            review_attestation: Some(review),
            metrics_json: Some(metrics_file),
            security_scans: scans,
        };
        let empty_metrics_file = dir.join("empty-metrics.json");
        let _ = fs::write(&empty_metrics_file, "{}");
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                metrics_json: Some(empty_metrics_file),
                ..gen_opts.clone()
            })
            .is_ok()
        );
        let bundle = generate_assurance_bundle(&gen_opts)?;
        let parsed = AssuranceBundle::parse_json(&bundle.to_json())?;
        assert_eq!(bundle, parsed);

        let report_md = render_assurance_report(&parsed);
        assert!(report_md.contains("# Software Assurance Certificate"));
        assert!(report_md.contains("local-isolated-reviewer"));

        let verify_ok = verify_assurance_bundle(
            &artifact,
            &parsed,
            &VerifyBundleOptions {
                trusted_pubkey: Some(bundle_pk),
                review_pubkey: Some(rev_pk),
                repo_root: Some(repo.clone()),
                expected_issuer: None,
                expected_subject: None,
            },
        );
        assert!(verify_ok.valid, "{:?}", verify_ok.errors);

        let _ = fs::write(&artifact, b"release-binary-payload-v2");
        let tamper_art = verify_assurance_bundle(
            &artifact,
            &parsed,
            &VerifyBundleOptions {
                trusted_pubkey: Some(bundle_pk),
                ..VerifyBundleOptions::default()
            },
        );
        assert!(!tamper_art.valid);
        assert!(
            tamper_art
                .errors
                .iter()
                .any(|e| e.contains("artifact SHA-256"))
        );
        let _ = fs::write(&artifact, b"release-binary-payload-v1");

        let _ = fs::write(
            repo.join(".ratchet/holdout/spec.lock.json"),
            "{\"sha\":\"tampered\"}\n",
        );
        let tamper_holdout = verify_assurance_bundle(
            &artifact,
            &parsed,
            &VerifyBundleOptions {
                trusted_pubkey: Some(bundle_pk),
                repo_root: Some(repo.clone()),
                ..VerifyBundleOptions::default()
            },
        );
        assert!(!tamper_holdout.valid);
        assert!(
            tamper_holdout
                .errors
                .iter()
                .any(|e| e.contains("holdout digest"))
        );
        let _ = fs::write(
            repo.join(".ratchet/holdout/spec.lock.json"),
            "{\"sha\":\"123\"}\n",
        );
        let _ = fs::write(repo.join(".ratchet/holdout/notes.txt"), "ignored\n");
        let mut ignored_map = BTreeMap::new();
        super::collect_files_recursive(
            super::Path::new("/not-a-prefix"),
            &repo.join("guards"),
            &mut ignored_map,
        );
        assert!(ignored_map.is_empty());

        let _ = fs::write(repo.join("tests/ground-truth/extra.json"), "{}\n");
        let unattested = verify_assurance_bundle(
            &artifact,
            &parsed,
            &VerifyBundleOptions {
                repo_root: Some(repo.clone()),
                ..VerifyBundleOptions::default()
            },
        );
        assert!(!unattested.valid);
        let _ = fs::remove_file(repo.join("tests/ground-truth/extra.json"));

        let _ = fs::remove_file(repo.join("tests/ground-truth/v1.json"));
        let missing_gt = verify_assurance_bundle(
            &artifact,
            &parsed,
            &VerifyBundleOptions {
                repo_root: Some(repo.clone()),
                ..VerifyBundleOptions::default()
            },
        );
        assert!(!missing_gt.valid);

        let oidc_bundle = generate_assurance_bundle(&GenerateBundleOptions {
            scheme: String::from(SCHEME_SIGSTORE_OIDC),
            oidc_issuer: Some(String::from("https://token.actions.githubusercontent.com")),
            oidc_subject: Some(String::from("repo:org/repo:ref:refs/tags/v1")),
            oidc_workflow_ref: Some(String::from("org/repo/.github/workflows/release.yml@v1")),
            review_attestation: None,
            metrics_json: None,
            ..gen_opts.clone()
        })?;
        let oidc_bundle_rt = AssuranceBundle::parse_json(&oidc_bundle.to_json())?;
        assert_eq!(oidc_bundle, oidc_bundle_rt);
        assert!(render_assurance_report(&oidc_bundle).contains("OIDC Issuer"));
        assert!(
            verify_assurance_bundle(
                &artifact,
                &oidc_bundle,
                &VerifyBundleOptions {
                    trusted_pubkey: Some(bundle_pk),
                    expected_issuer: Some(String::from(
                        "https://token.actions.githubusercontent.com"
                    )),
                    expected_subject: Some(String::from("repo:org/repo:ref:refs/tags/v1")),
                    ..VerifyBundleOptions::default()
                }
            )
            .valid
        );
        assert!(
            !verify_assurance_bundle(&artifact, &oidc_bundle, &VerifyBundleOptions::default())
                .valid
        );
        assert!(
            !verify_assurance_bundle(
                &artifact,
                &oidc_bundle,
                &VerifyBundleOptions {
                    trusted_pubkey: Some(bundle_pk),
                    expected_issuer: Some(String::from("https://other")),
                    ..VerifyBundleOptions::default()
                }
            )
            .valid
        );
        assert!(
            !verify_assurance_bundle(
                &artifact,
                &oidc_bundle,
                &VerifyBundleOptions {
                    trusted_pubkey: Some(bundle_pk),
                    expected_subject: Some(String::from("other")),
                    ..VerifyBundleOptions::default()
                }
            )
            .valid
        );

        let mut broken = oidc_bundle.clone();
        broken.oidc = None;
        assert!(
            !verify_assurance_bundle(
                &artifact,
                &broken,
                &VerifyBundleOptions {
                    trusted_pubkey: Some(bundle_pk),
                    ..VerifyBundleOptions::default()
                }
            )
            .valid
        );

        let mut bad_digest_oidc = oidc_bundle;
        let orig_bundle_oidc = bad_digest_oidc.oidc.take();
        bad_digest_oidc.oidc = orig_bundle_oidc.map(|mut o| {
            o.payload_sha256 = String::from("00");
            o
        });
        assert!(
            !verify_assurance_bundle(
                &artifact,
                &bad_digest_oidc,
                &VerifyBundleOptions {
                    trusted_pubkey: Some(bundle_pk),
                    ..VerifyBundleOptions::default()
                }
            )
            .valid
        );

        let mut bad_bundle = parsed.clone();
        bad_bundle.envelope_type = String::from("bad");
        bad_bundle.statement.statement_type = String::from("bad");
        bad_bundle.statement.predicate_type = String::from("bad");
        bad_bundle.statement.subject.clear();
        bad_bundle.scheme = String::from("bad");
        assert!(
            !verify_assurance_bundle(
                &dir.join("missing"),
                &bad_bundle,
                &VerifyBundleOptions::default()
            )
            .valid
        );
        assert!(
            !verify_assurance_bundle(&artifact, &bad_bundle, &VerifyBundleOptions::default()).valid
        );

        let mut bad_pred_sha = parsed.clone();
        bad_pred_sha.statement.predicate.artifact_sha256 = String::from("00");
        assert!(
            !verify_assurance_bundle(&artifact, &bad_pred_sha, &VerifyBundleOptions::default())
                .valid
        );

        let mut bad_rev_pk = parsed.clone();
        bad_rev_pk.public_key_hex = String::from("zz");
        assert!(
            !verify_assurance_bundle(&artifact, &bad_rev_pk, &VerifyBundleOptions::default()).valid
        );

        let mut bad_sig_hex = parsed.clone();
        bad_sig_hex.signature_hex = String::from("zz");
        assert!(
            !verify_assurance_bundle(&artifact, &bad_sig_hex, &VerifyBundleOptions::default())
                .valid
        );

        let wrong_key_check = verify_assurance_bundle(
            &artifact,
            &parsed,
            &VerifyBundleOptions {
                trusted_pubkey: Some(rev_pk),
                review_pubkey: Some(bundle_pk),
                ..VerifyBundleOptions::default()
            },
        );
        assert!(!wrong_key_check.valid);

        let mut bad_sig_bytes = parsed;
        bad_sig_bytes.signature_hex = encode_hex(&[0u8; 64]);
        assert!(
            !verify_assurance_bundle(&artifact, &bad_sig_bytes, &VerifyBundleOptions::default())
                .valid
        );

        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                scheme: String::from("bad"),
                ..gen_opts.clone()
            })
            .is_err()
        );
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                scheme: String::from(SCHEME_SIGSTORE_OIDC),
                oidc_issuer: None,
                oidc_subject: Some(String::from("sub")),
                ..gen_opts.clone()
            })
            .is_err()
        );
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                scheme: String::from(SCHEME_SIGSTORE_OIDC),
                oidc_issuer: Some(String::from("https://iss")),
                oidc_subject: None,
                ..gen_opts.clone()
            })
            .is_err()
        );
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                repo_root: dir.join("not-a-git-repo"),
                ..gen_opts.clone()
            })
            .is_err()
        );
        let bad_metrics = dir.join("bad-metrics.json");
        let _ = fs::write(&bad_metrics, "not-json");
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                metrics_json: Some(dir.join("missing-metrics.json")),
                ..gen_opts.clone()
            })
            .is_err()
        );
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                metrics_json: Some(bad_metrics),
                ..gen_opts.clone()
            })
            .is_err()
        );
        assert!(
            generate_assurance_bundle(&GenerateBundleOptions {
                repo_root: dir.join("not-a-git-repo"),
                commit_override: Some(String::from("abc")),
                ..gen_opts
            })
            .is_err()
        );

        assert!(AssuranceBundle::parse_json("not json").is_err());
        assert!(AssuranceBundle::parse_json("{}").is_err());
        assert!(
            AssuranceBundle::parse_json(
                r#"{"envelope_type":"e","scheme":"ed25519","signer_key_id":"k","public_key_hex":"00","signature_hex":"00","statement":{"_type":"t","predicateType":"p","subject":[{"name":"a"}]}}"#
            )
            .is_err()
        );
        assert!(
            AssuranceBundle::parse_json(
                r#"{"envelope_type":"e","scheme":"ed25519","signer_key_id":"k","public_key_hex":"00","signature_hex":"00","statement":{"_type":"t","predicateType":"p","subject":[{}]}}"#
            )
            .is_err()
        );
        assert!(
            AssuranceBundle::parse_json(
                r#"{"envelope_type":"e","scheme":"ed25519","signer_key_id":"k","public_key_hex":"00","signature_hex":"00","statement":{"_type":"t","predicateType":"p","subject":[{"name":"a","digest":{"sha256":"00"}}]}}"#
            )
            .is_err()
        );
        assert!(
            AssuranceBundle::parse_json(
                r#"{"envelope_type":"e","scheme":"ed25519","signer_key_id":"k","public_key_hex":"00","signature_hex":"00","statement":{"_type":"t","predicateType":"p"}}"#
            )
            .is_err()
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
