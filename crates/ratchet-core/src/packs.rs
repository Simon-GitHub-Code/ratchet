use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::crypto::{
    CryptoError, ct_eq, decode_hex_array, ed25519_public_key, ed25519_sign, ed25519_verify,
    encode_hex, sha256, sha256_hex,
};
use crate::json::{JsonError, JsonValue, parse_json};
use crate::toml::{TomlError, TomlValue, parse_toml};

pub const PACK_SCHEMA_VERSION: u32 = 1;
pub const PACK_FILENAME: &str = "pack.toml";
pub const SIGNATURE_FILENAME: &str = "pack.sig.json";
pub const REGISTRY_FILENAME: &str = "registry.json";
pub const REGISTRY_PUBKEY_FILENAME: &str = "registry.pub";
pub const SIGNATURE_ALGORITHM: &str = "ed25519-sha256";
pub const DEFAULT_KEY_ID: &str = "ratchet-first-party-v1";

const ALLOWED_TOP_KEYS: [&str; 5] = ["pack", "gate", "trigger", "bite", "helpers"];
const VALID_TIERS: [&str; 4] = ["0", "1", "2", "off-ci"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackError {
    Io(String),
    Toml(TomlError),
    Json(JsonError),
    Crypto(CryptoError),
    Validation(String),
    Verification(String),
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "pack I/O error: {msg}"),
            Self::Toml(err) => write!(f, "pack TOML parse error: {err}"),
            Self::Json(err) => write!(f, "pack JSON parse error: {err}"),
            Self::Crypto(err) => write!(f, "pack crypto error: {err}"),
            Self::Validation(msg) => write!(f, "pack validation failed: {msg}"),
            Self::Verification(msg) => write!(f, "pack verification failed: {msg}"),
        }
    }
}

impl std::error::Error for PackError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackMeta {
    pub id: String,
    pub version: String,
    pub schema_version: u32,
    pub description: String,
    pub detect_files: Vec<String>,
    pub detect_lockfiles: Vec<String>,
    pub cache_keys: Vec<String>,
    pub junit_flags: Vec<String>,
    pub assets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackGate {
    pub name: String,
    pub question: String,
    pub tier: String,
    pub command: String,
    pub timeout_seconds: Option<u64>,
    pub shards: Option<u32>,
    pub paths: Vec<String>,
    pub tool: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackTrigger {
    pub application_type: String,
    pub globs: Vec<String>,
    pub gates: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackBite {
    pub gate: String,
    pub name: String,
    pub proof: String,
    pub expect: String,
    pub fault_kind: String,
    pub target_glob: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackHelpers {
    pub formal: String,
    pub browser: String,
    pub anti_tautology: String,
    pub metrics: String,
    pub cargo_profile: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackPack {
    pub pack: PackMeta,
    pub gates: Vec<PackGate>,
    pub triggers: Vec<PackTrigger>,
    pub bites: Vec<PackBite>,
    pub helpers: PackHelpers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackSignature {
    pub schema_version: u32,
    pub pack_id: String,
    pub pack_version: String,
    pub algorithm: String,
    pub key_id: String,
    pub files: BTreeMap<String, String>,
    pub canonical_digest: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPack {
    pub manifest: StackPack,
    pub signature: PackSignature,
    pub pack_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    pub id: String,
    pub version: String,
    pub path: String,
    pub description: String,
    pub detect_files: Vec<String>,
    pub detect_lockfiles: Vec<String>,
    pub pack_sha256: String,
    pub canonical_digest: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistryManifest {
    pub schema_version: u32,
    pub key_id: String,
    pub public_key: String,
    pub packs: Vec<RegistryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionMatch {
    pub pack: VerifiedPack,
    pub matched_files: Vec<String>,
    pub matched_lockfiles: Vec<String>,
}

fn is_safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.starts_with('/') || rel.contains('\\') {
        return false;
    }
    rel.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn is_valid_pack_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn req_toml_str(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
) -> Result<String, PackError> {
    let val = table
        .get(key)
        .and_then(TomlValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PackError::Validation(format!("{ctx}.{key} must be a non-empty string")))?;
    Ok(val.to_owned())
}

fn opt_toml_str(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
) -> Result<String, PackError> {
    match table.get(key) {
        None => Ok(String::new()),
        Some(val) => val
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| PackError::Validation(format!("{ctx}.{key} must be a string"))),
    }
}

fn opt_toml_str_list(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
) -> Result<Vec<String>, PackError> {
    match table.get(key) {
        None => Ok(Vec::new()),
        Some(val) => val
            .as_string_list()
            .ok_or_else(|| PackError::Validation(format!("{ctx}.{key} must be a list of strings"))),
    }
}

fn req_toml_str_list(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
) -> Result<Vec<String>, PackError> {
    let items = opt_toml_str_list(table, key, ctx)?;
    if items.is_empty() {
        return Err(PackError::Validation(format!(
            "{ctx}.{key} must be a non-empty list of strings"
        )));
    }
    Ok(items)
}

fn opt_toml_u64(
    table: &BTreeMap<String, TomlValue>,
    key: &str,
    ctx: &str,
) -> Result<Option<u64>, PackError> {
    match table.get(key) {
        None => Ok(None),
        Some(val) => {
            let n = val
                .as_i64()
                .and_then(|v| u64::try_from(v).ok())
                .ok_or_else(|| {
                    PackError::Validation(format!("{ctx}.{key} must be a non-negative integer"))
                })?;
            Ok(Some(n))
        }
    }
}

fn parse_pack_meta(table: &BTreeMap<String, TomlValue>) -> Result<PackMeta, PackError> {
    let id = req_toml_str(table, "id", "pack")?;
    if !is_valid_pack_id(&id) {
        return Err(PackError::Validation(format!("invalid pack.id '{id}'")));
    }
    let version = req_toml_str(table, "version", "pack")?;
    let schema_raw = table
        .get("schema_version")
        .and_then(TomlValue::as_i64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| PackError::Validation(String::from("pack.schema_version must be 1")))?;
    if schema_raw != PACK_SCHEMA_VERSION {
        return Err(PackError::Validation(format!(
            "unsupported pack.schema_version {schema_raw} (expected {PACK_SCHEMA_VERSION})"
        )));
    }
    let description = req_toml_str(table, "description", "pack")?;
    let detect_files = req_toml_str_list(table, "detect_files", "pack")?;
    let detect_lockfiles = opt_toml_str_list(table, "detect_lockfiles", "pack")?;
    let cache_keys = opt_toml_str_list(table, "cache_keys", "pack")?;
    let junit_flags = opt_toml_str_list(table, "junit_flags", "pack")?;
    let assets = opt_toml_str_list(table, "assets", "pack")?;
    for asset in &assets {
        if !is_safe_relative_path(asset) {
            return Err(PackError::Validation(format!(
                "unsafe asset path '{asset}'"
            )));
        }
    }
    Ok(PackMeta {
        id,
        version,
        schema_version: schema_raw,
        description,
        detect_files,
        detect_lockfiles,
        cache_keys,
        junit_flags,
        assets,
    })
}

fn parse_gates(root: &BTreeMap<String, TomlValue>) -> Result<Vec<PackGate>, PackError> {
    let items = root
        .get("gate")
        .and_then(TomlValue::as_array)
        .ok_or_else(|| {
            PackError::Validation(String::from("pack must declare at least one [[gate]]"))
        })?;
    if items.is_empty() {
        return Err(PackError::Validation(String::from(
            "pack must declare at least one [[gate]]",
        )));
    }
    let mut seen = BTreeSet::new();
    let mut gates = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("gate[{idx}]");
        let table = item
            .as_table()
            .ok_or_else(|| PackError::Validation(format!("{ctx} must be a table")))?;
        let name = req_toml_str(table, "name", &ctx)?;
        if !seen.insert(name.clone()) {
            return Err(PackError::Validation(format!("duplicate gate '{name}'")));
        }
        let question = req_toml_str(table, "question", &ctx)?;
        let tier = req_toml_str(table, "tier", &ctx)?;
        if !VALID_TIERS.contains(&tier.as_str()) {
            return Err(PackError::Validation(format!(
                "{ctx}.tier '{tier}' is not valid"
            )));
        }
        let command = req_toml_str(table, "command", &ctx)?;
        let timeout_seconds = opt_toml_u64(table, "timeout_seconds", &ctx)?;
        let shards =
            match opt_toml_u64(table, "shards", &ctx)? {
                None => None,
                Some(v) => Some(u32::try_from(v).map_err(|_| {
                    PackError::Validation(format!("{ctx}.shards exceeds u32 range"))
                })?),
            };
        let paths = opt_toml_str_list(table, "paths", &ctx)?;
        let tool = req_toml_str(table, "tool", &ctx)?;
        gates.push(PackGate {
            name,
            question,
            tier,
            command,
            timeout_seconds,
            shards,
            paths,
            tool,
        });
    }
    Ok(gates)
}

fn parse_triggers(
    root: &BTreeMap<String, TomlValue>,
    gate_names: &BTreeSet<&str>,
) -> Result<Vec<PackTrigger>, PackError> {
    let Some(raw) = root.get("trigger") else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .ok_or_else(|| PackError::Validation(String::from("trigger must be an array of tables")))?;
    let mut triggers = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("trigger[{idx}]");
        let table = item
            .as_table()
            .ok_or_else(|| PackError::Validation(format!("{ctx} must be a table")))?;
        let application_type = req_toml_str(table, "application_type", &ctx)?;
        let globs = req_toml_str_list(table, "globs", &ctx)?;
        let gates = req_toml_str_list(table, "gates", &ctx)?;
        for gate in &gates {
            if !gate_names.contains(gate.as_str()) {
                return Err(PackError::Validation(format!(
                    "{ctx} references unknown gate '{gate}'"
                )));
            }
        }
        triggers.push(PackTrigger {
            application_type,
            globs,
            gates,
        });
    }
    Ok(triggers)
}

fn parse_bites(
    root: &BTreeMap<String, TomlValue>,
    gate_names: &BTreeSet<&str>,
) -> Result<Vec<PackBite>, PackError> {
    let Some(raw) = root.get("bite") else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .ok_or_else(|| PackError::Validation(String::from("bite must be an array of tables")))?;
    let mut bites = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let ctx = format!("bite[{idx}]");
        let table = item
            .as_table()
            .ok_or_else(|| PackError::Validation(format!("{ctx} must be a table")))?;
        let gate = req_toml_str(table, "gate", &ctx)?;
        if !gate_names.contains(gate.as_str()) {
            return Err(PackError::Validation(format!(
                "{ctx} references unknown gate '{gate}'"
            )));
        }
        let name = req_toml_str(table, "name", &ctx)?;
        let proof = req_toml_str(table, "proof", &ctx)?;
        let expect = req_toml_str(table, "expect", &ctx)?;
        let fault_kind = req_toml_str(table, "fault_kind", &ctx)?;
        let target_glob = req_toml_str(table, "target_glob", &ctx)?;
        bites.push(PackBite {
            gate,
            name,
            proof,
            expect,
            fault_kind,
            target_glob,
        });
    }
    Ok(bites)
}

fn parse_helpers(root: &BTreeMap<String, TomlValue>) -> Result<PackHelpers, PackError> {
    let Some(raw) = root.get("helpers") else {
        return Ok(PackHelpers::default());
    };
    let table = raw
        .as_table()
        .ok_or_else(|| PackError::Validation(String::from("[helpers] must be a table")))?;
    Ok(PackHelpers {
        formal: opt_toml_str(table, "formal", "helpers")?,
        browser: opt_toml_str(table, "browser", "helpers")?,
        anti_tautology: opt_toml_str(table, "anti_tautology", "helpers")?,
        metrics: opt_toml_str(table, "metrics", "helpers")?,
        cargo_profile: opt_toml_str(table, "cargo_profile", "helpers")?,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_pack_toml(src: &str) -> Result<StackPack, PackError> {
    let root = parse_toml(src).map_err(PackError::Toml)?;
    for key in root.keys() {
        if !ALLOWED_TOP_KEYS.contains(&key.as_str()) {
            return Err(PackError::Validation(format!(
                "unknown top-level section '{key}'"
            )));
        }
    }
    let pack_table = root
        .get("pack")
        .and_then(TomlValue::as_table)
        .ok_or_else(|| PackError::Validation(String::from("missing [pack] section")))?;
    let pack = parse_pack_meta(pack_table)?;
    let gates = parse_gates(&root)?;
    let gate_names: BTreeSet<&str> = gates.iter().map(|g| g.name.as_str()).collect();
    let triggers = parse_triggers(&root, &gate_names)?;
    let bites = parse_bites(&root, &gate_names)?;
    let helpers = parse_helpers(&root)?;
    Ok(StackPack {
        pack,
        gates,
        triggers,
        bites,
        helpers,
    })
}

#[must_use]
pub fn compute_canonical_digest(
    pack_id: &str,
    pack_version: &str,
    files: &BTreeMap<String, String>,
) -> [u8; 32] {
    let mut payload =
        format!("ratchet-stack-pack-v1\npack_id={pack_id}\npack_version={pack_version}\n");
    for (path, digest) in files {
        payload.push_str("file:");
        payload.push_str(path);
        payload.push('=');
        payload.push_str(digest);
        payload.push('\n');
    }
    sha256(payload.as_bytes())
}

fn json_req_str<'a>(val: &'a JsonValue, key: &str, ctx: &str) -> Result<&'a str, PackError> {
    val.get(key)
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PackError::Verification(format!("{ctx}.{key} missing or not a string")))
}

fn json_req_str_list(val: &JsonValue, key: &str, ctx: &str) -> Result<Vec<String>, PackError> {
    let arr = val
        .get(key)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| PackError::Verification(format!("{ctx}.{key} must be an array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            PackError::Verification(format!("{ctx}.{key} elements must be strings"))
        })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_signature_json(src: &str) -> Result<PackSignature, PackError> {
    let root = parse_json(src).map_err(PackError::Json)?;
    let schema = root
        .get("schema_version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| PackError::Verification(String::from("signature.schema_version missing")))?;
    if schema != u64::from(PACK_SCHEMA_VERSION) {
        return Err(PackError::Verification(format!(
            "unsupported signature.schema_version {schema}"
        )));
    }
    let pack_id = json_req_str(&root, "pack_id", "signature")?.to_owned();
    let pack_version = json_req_str(&root, "pack_version", "signature")?.to_owned();
    let algorithm = json_req_str(&root, "algorithm", "signature")?.to_owned();
    if algorithm != SIGNATURE_ALGORITHM {
        return Err(PackError::Verification(format!(
            "unsupported signature algorithm '{algorithm}'"
        )));
    }
    let key_id = json_req_str(&root, "key_id", "signature")?.to_owned();
    let files_obj = root
        .get("files")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| {
            PackError::Verification(String::from("signature.files must be an object"))
        })?;
    let mut files = BTreeMap::new();
    for (k, v) in files_obj {
        let hex_digest = v.as_str().ok_or_else(|| {
            PackError::Verification(format!("signature.files.{k} must be a string"))
        })?;
        let _ = decode_hex_array::<32>(hex_digest).map_err(PackError::Crypto)?;
        files.insert(k.clone(), hex_digest.to_ascii_lowercase());
    }
    let canonical_digest =
        json_req_str(&root, "canonical_digest", "signature")?.to_ascii_lowercase();
    let _ = decode_hex_array::<32>(&canonical_digest).map_err(PackError::Crypto)?;
    let signature = json_req_str(&root, "signature", "signature")?.to_ascii_lowercase();
    let _ = decode_hex_array::<64>(&signature).map_err(PackError::Crypto)?;
    Ok(PackSignature {
        schema_version: PACK_SCHEMA_VERSION,
        pack_id,
        pack_version,
        algorithm,
        key_id,
        files,
        canonical_digest,
        signature,
    })
}

#[must_use]
pub fn format_signature_json(sig: &PackSignature) -> String {
    let files_entries: Vec<(String, JsonValue)> = sig
        .files
        .iter()
        .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
        .collect();
    JsonValue::Object(vec![
        (
            String::from("schema_version"),
            JsonValue::U64(u64::from(sig.schema_version)),
        ),
        (String::from("pack_id"), JsonValue::Str(sig.pack_id.clone())),
        (
            String::from("pack_version"),
            JsonValue::Str(sig.pack_version.clone()),
        ),
        (
            String::from("algorithm"),
            JsonValue::Str(sig.algorithm.clone()),
        ),
        (String::from("key_id"), JsonValue::Str(sig.key_id.clone())),
        (String::from("files"), JsonValue::Object(files_entries)),
        (
            String::from("canonical_digest"),
            JsonValue::Str(sig.canonical_digest.clone()),
        ),
        (
            String::from("signature"),
            JsonValue::Str(sig.signature.clone()),
        ),
    ])
    .to_json()
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_pubkey_file(path: &Path) -> Result<[u8; 32], PackError> {
    let raw = fs::read_to_string(path)
        .map_err(|e| PackError::Io(format!("cannot read public key {}: {e}", path.display())))?;
    decode_hex_array::<32>(raw.trim()).map_err(PackError::Crypto)
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_seed_input(hex_or_path: &str) -> Result<[u8; 32], PackError> {
    let trimmed = hex_or_path.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return decode_hex_array::<32>(trimmed).map_err(PackError::Crypto);
    }
    let path = Path::new(trimmed);
    let raw = fs::read_to_string(path)
        .map_err(|e| PackError::Io(format!("cannot read signing key {}: {e}", path.display())))?;
    decode_hex_array::<32>(raw.trim()).map_err(PackError::Crypto)
}

#[allow(clippy::missing_errors_doc)]
pub fn verify_pack(pack_dir: &Path, trusted_pubkey: &[u8; 32]) -> Result<VerifiedPack, PackError> {
    let pack_path = pack_dir.join(PACK_FILENAME);
    let sig_path = pack_dir.join(SIGNATURE_FILENAME);
    let pack_bytes = fs::read(&pack_path)
        .map_err(|e| PackError::Io(format!("cannot read {}: {e}", pack_path.display())))?;
    let sig_text = fs::read_to_string(&sig_path).map_err(|e| {
        PackError::Verification(format!("missing signature {}: {e}", sig_path.display()))
    })?;
    let sig = parse_signature_json(&sig_text)?;
    let actual_pack_sha = sha256_hex(&pack_bytes);
    let expected_pack_sha = sig.files.get(PACK_FILENAME).ok_or_else(|| {
        PackError::Verification(String::from("signature.files missing pack.toml digest"))
    })?;
    if !ct_eq(actual_pack_sha.as_bytes(), expected_pack_sha.as_bytes()) {
        return Err(PackError::Verification(String::from(
            "pack.toml SHA-256 checksum mismatch",
        )));
    }
    let pack_text = String::from_utf8(pack_bytes)
        .map_err(|e| PackError::Validation(format!("pack.toml is not valid UTF-8: {e}")))?;
    let manifest = parse_pack_toml(&pack_text)?;
    if manifest.pack.id != sig.pack_id {
        return Err(PackError::Verification(format!(
            "pack_id mismatch: manifest '{}' vs signature '{}'",
            manifest.pack.id, sig.pack_id
        )));
    }
    if manifest.pack.version != sig.pack_version {
        return Err(PackError::Verification(format!(
            "pack_version mismatch: manifest '{}' vs signature '{}'",
            manifest.pack.version, sig.pack_version
        )));
    }
    let mut expected_files = BTreeSet::new();
    expected_files.insert(String::from(PACK_FILENAME));
    for asset in &manifest.pack.assets {
        expected_files.insert(asset.clone());
    }
    let signed_files: BTreeSet<String> = sig.files.keys().cloned().collect();
    if signed_files != expected_files {
        return Err(PackError::Verification(String::from(
            "signed file set does not match declared pack files",
        )));
    }
    for (rel_path, recorded_sha) in &sig.files {
        let asset_bytes = fs::read(pack_dir.join(rel_path))
            .map_err(|e| PackError::Io(format!("cannot read signed file {rel_path}: {e}")))?;
        let computed = sha256_hex(&asset_bytes);
        if !ct_eq(computed.as_bytes(), recorded_sha.as_bytes()) {
            return Err(PackError::Verification(format!(
                "SHA-256 checksum mismatch for {rel_path}"
            )));
        }
    }
    let recomputed_digest = compute_canonical_digest(&sig.pack_id, &sig.pack_version, &sig.files);
    let recorded_digest =
        decode_hex_array::<32>(&sig.canonical_digest).map_err(PackError::Crypto)?;
    if !ct_eq(&recomputed_digest, &recorded_digest) {
        return Err(PackError::Verification(String::from(
            "canonical digest mismatch",
        )));
    }
    let sig_bytes = decode_hex_array::<64>(&sig.signature).map_err(PackError::Crypto)?;
    if !ed25519_verify(trusted_pubkey, &recomputed_digest, &sig_bytes) {
        return Err(PackError::Verification(String::from(
            "Ed25519 signature verification failed",
        )));
    }
    Ok(VerifiedPack {
        manifest,
        signature: sig,
        pack_dir: pack_dir.to_path_buf(),
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn sign_pack(
    pack_dir: &Path,
    seed: &[u8; 32],
    key_id: &str,
) -> Result<PackSignature, PackError> {
    let pack_path = pack_dir.join(PACK_FILENAME);
    let pack_bytes = fs::read(&pack_path)
        .map_err(|e| PackError::Io(format!("cannot read {}: {e}", pack_path.display())))?;
    let pack_text = String::from_utf8(pack_bytes.clone())
        .map_err(|e| PackError::Validation(format!("pack.toml is not valid UTF-8: {e}")))?;
    let manifest = parse_pack_toml(&pack_text)?;
    let mut files = BTreeMap::new();
    files.insert(String::from(PACK_FILENAME), sha256_hex(&pack_bytes));
    for asset in &manifest.pack.assets {
        let asset_bytes = fs::read(pack_dir.join(asset))
            .map_err(|e| PackError::Io(format!("cannot read asset {asset}: {e}")))?;
        files.insert(asset.clone(), sha256_hex(&asset_bytes));
    }
    let digest = compute_canonical_digest(&manifest.pack.id, &manifest.pack.version, &files);
    let sig_bytes = ed25519_sign(seed, &digest);
    let sig = PackSignature {
        schema_version: PACK_SCHEMA_VERSION,
        pack_id: manifest.pack.id,
        pack_version: manifest.pack.version,
        algorithm: String::from(SIGNATURE_ALGORITHM),
        key_id: key_id.to_owned(),
        files,
        canonical_digest: encode_hex(&digest),
        signature: encode_hex(&sig_bytes),
    };
    let sig_path = pack_dir.join(SIGNATURE_FILENAME);
    let rendered = format!("{}\n", format_signature_json(&sig));
    fs::write(&sig_path, rendered)
        .map_err(|e| PackError::Io(format!("cannot write {}: {e}", sig_path.display())))?;
    Ok(sig)
}

#[must_use]
pub fn format_registry_json(manifest: &RegistryManifest) -> String {
    let packs: Vec<JsonValue> = manifest
        .packs
        .iter()
        .map(|entry| {
            JsonValue::Object(vec![
                (String::from("id"), JsonValue::Str(entry.id.clone())),
                (
                    String::from("version"),
                    JsonValue::Str(entry.version.clone()),
                ),
                (String::from("path"), JsonValue::Str(entry.path.clone())),
                (
                    String::from("description"),
                    JsonValue::Str(entry.description.clone()),
                ),
                (
                    String::from("detect_files"),
                    JsonValue::Array(
                        entry
                            .detect_files
                            .iter()
                            .cloned()
                            .map(JsonValue::Str)
                            .collect(),
                    ),
                ),
                (
                    String::from("detect_lockfiles"),
                    JsonValue::Array(
                        entry
                            .detect_lockfiles
                            .iter()
                            .cloned()
                            .map(JsonValue::Str)
                            .collect(),
                    ),
                ),
                (
                    String::from("pack_sha256"),
                    JsonValue::Str(entry.pack_sha256.clone()),
                ),
                (
                    String::from("canonical_digest"),
                    JsonValue::Str(entry.canonical_digest.clone()),
                ),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        (
            String::from("schema_version"),
            JsonValue::U64(u64::from(manifest.schema_version)),
        ),
        (
            String::from("key_id"),
            JsonValue::Str(manifest.key_id.clone()),
        ),
        (
            String::from("public_key"),
            JsonValue::Str(manifest.public_key.clone()),
        ),
        (String::from("packs"), JsonValue::Array(packs)),
    ])
    .to_json()
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_registry_json(src: &str) -> Result<RegistryManifest, PackError> {
    let root = parse_json(src).map_err(PackError::Json)?;
    let schema = root
        .get("schema_version")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| PackError::Verification(String::from("registry.schema_version missing")))?;
    if schema != u64::from(PACK_SCHEMA_VERSION) {
        return Err(PackError::Verification(format!(
            "unsupported registry.schema_version {schema}"
        )));
    }
    let key_id = json_req_str(&root, "key_id", "registry")?.to_owned();
    let public_key = json_req_str(&root, "public_key", "registry")?.to_ascii_lowercase();
    let _ = decode_hex_array::<32>(&public_key).map_err(PackError::Crypto)?;
    let raw_packs = root
        .get("packs")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| PackError::Verification(String::from("registry.packs must be an array")))?;
    let mut packs = Vec::with_capacity(raw_packs.len());
    for (idx, item) in raw_packs.iter().enumerate() {
        let ctx = format!("registry.packs[{idx}]");
        let id = json_req_str(item, "id", &ctx)?.to_owned();
        let version = json_req_str(item, "version", &ctx)?.to_owned();
        let path = json_req_str(item, "path", &ctx)?.to_owned();
        if !is_safe_relative_path(&path) {
            return Err(PackError::Verification(format!(
                "unsafe registry pack path '{path}'"
            )));
        }
        let description = json_req_str(item, "description", &ctx)?.to_owned();
        let detect_files = json_req_str_list(item, "detect_files", &ctx)?;
        let detect_lockfiles = json_req_str_list(item, "detect_lockfiles", &ctx)?;
        let pack_sha256 = json_req_str(item, "pack_sha256", &ctx)?.to_ascii_lowercase();
        let _ = decode_hex_array::<32>(&pack_sha256).map_err(PackError::Crypto)?;
        let canonical_digest = json_req_str(item, "canonical_digest", &ctx)?.to_ascii_lowercase();
        let _ = decode_hex_array::<32>(&canonical_digest).map_err(PackError::Crypto)?;
        packs.push(RegistryEntry {
            id,
            version,
            path,
            description,
            detect_files,
            detect_lockfiles,
            pack_sha256,
            canonical_digest,
        });
    }
    Ok(RegistryManifest {
        schema_version: PACK_SCHEMA_VERSION,
        key_id,
        public_key,
        packs,
    })
}

#[allow(clippy::missing_errors_doc)]
pub fn update_registry(
    registry_dir: &Path,
    seed: &[u8; 32],
    key_id: &str,
) -> Result<RegistryManifest, PackError> {
    let read_dir = fs::read_dir(registry_dir).map_err(|e| {
        PackError::Io(format!(
            "cannot read registry dir {}: {e}",
            registry_dir.display()
        ))
    })?;
    let pubkey = ed25519_public_key(seed);
    let pubkey_hex = encode_hex(&pubkey);
    let pubkey_path = registry_dir.join(REGISTRY_PUBKEY_FILENAME);
    fs::write(&pubkey_path, format!("{pubkey_hex}\n"))
        .map_err(|e| PackError::Io(format!("cannot write {}: {e}", pubkey_path.display())))?;
    let mut subdirs: Vec<String> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path.join(PACK_FILENAME).is_file()
            && path.join(SIGNATURE_FILENAME).is_file()
            && let Some(name) = entry.file_name().to_str()
        {
            subdirs.push(name.to_owned());
        }
    }
    subdirs.sort();

    let mut entries = Vec::with_capacity(subdirs.len());
    for rel in subdirs {
        let pack_dir = registry_dir.join(&rel);
        let verified = verify_pack(&pack_dir, &pubkey)?;
        let pack_sha256 = verified
            .signature
            .files
            .get(PACK_FILENAME)
            .cloned()
            .unwrap_or_default();
        entries.push(RegistryEntry {
            id: verified.manifest.pack.id,
            version: verified.manifest.pack.version,
            path: rel,
            description: verified.manifest.pack.description,
            detect_files: verified.manifest.pack.detect_files,
            detect_lockfiles: verified.manifest.pack.detect_lockfiles,
            pack_sha256,
            canonical_digest: verified.signature.canonical_digest,
        });
    }
    let manifest = RegistryManifest {
        schema_version: PACK_SCHEMA_VERSION,
        key_id: key_id.to_owned(),
        public_key: pubkey_hex,
        packs: entries,
    };
    let registry_path = registry_dir.join(REGISTRY_FILENAME);
    fs::write(
        &registry_path,
        format!("{}\n", format_registry_json(&manifest)),
    )
    .map_err(|e| PackError::Io(format!("cannot write {}: {e}", registry_path.display())))?;
    Ok(manifest)
}

#[allow(clippy::missing_errors_doc)]
pub fn load_verified_registry(
    registry_dir: &Path,
    pubkey_override: Option<&Path>,
) -> Result<(RegistryManifest, Vec<VerifiedPack>), PackError> {
    let pubkey_path = pubkey_override.map_or_else(
        || registry_dir.join(REGISTRY_PUBKEY_FILENAME),
        Path::to_path_buf,
    );
    let trusted_pubkey = parse_pubkey_file(&pubkey_path)?;
    let trusted_hex = encode_hex(&trusted_pubkey);
    let registry_path = registry_dir.join(REGISTRY_FILENAME);
    let registry_text = fs::read_to_string(&registry_path)
        .map_err(|e| PackError::Io(format!("cannot read {}: {e}", registry_path.display())))?;
    let registry = parse_registry_json(&registry_text)?;
    if !ct_eq(registry.public_key.as_bytes(), trusted_hex.as_bytes()) {
        return Err(PackError::Verification(String::from(
            "registry public_key does not match trusted public key",
        )));
    }
    let mut verified_packs = Vec::with_capacity(registry.packs.len());
    for entry in &registry.packs {
        let pack_dir = registry_dir.join(&entry.path);
        let verified = verify_pack(&pack_dir, &trusted_pubkey)?;
        let actual_pack_sha = verified
            .signature
            .files
            .get(PACK_FILENAME)
            .map(String::as_str)
            .unwrap_or_default();
        if verified.manifest.pack.id != entry.id
            || verified.manifest.pack.version != entry.version
            || !ct_eq(actual_pack_sha.as_bytes(), entry.pack_sha256.as_bytes())
            || !ct_eq(
                verified.signature.canonical_digest.as_bytes(),
                entry.canonical_digest.as_bytes(),
            )
        {
            return Err(PackError::Verification(format!(
                "registry entry '{}' does not match verified pack attestation",
                entry.id
            )));
        }
        verified_packs.push(verified);
    }
    Ok((registry, verified_packs))
}

#[allow(clippy::missing_errors_doc)]
pub fn detect_packs(
    repo_dir: &Path,
    registry_dir: &Path,
    pubkey_override: Option<&Path>,
) -> Result<Vec<DetectionMatch>, PackError> {
    let (_, verified_packs) = load_verified_registry(registry_dir, pubkey_override)?;
    let mut matches = Vec::new();
    for pack in verified_packs {
        let matched_files: Vec<String> = pack
            .manifest
            .pack
            .detect_files
            .iter()
            .filter(|name| repo_dir.join(name).exists())
            .cloned()
            .collect();
        let matched_lockfiles: Vec<String> = pack
            .manifest
            .pack
            .detect_lockfiles
            .iter()
            .filter(|name| repo_dir.join(name).exists())
            .cloned()
            .collect();
        if !matched_files.is_empty() || !matched_lockfiles.is_empty() {
            matches.push(DetectionMatch {
                pack,
                matched_files,
                matched_lockfiles,
            });
        }
    }
    matches.sort_by(|a, b| {
        let a_score = a.matched_files.len() + a.matched_lockfiles.len();
        let b_score = b.matched_files.len() + b.matched_lockfiles.len();
        b_score
            .cmp(&a_score)
            .then_with(|| a.pack.manifest.pack.id.cmp(&b.pack.manifest.pack.id))
    });
    Ok(matches)
}

#[must_use]
pub fn format_list_json(packs: &[VerifiedPack]) -> String {
    let items: Vec<JsonValue> = packs
        .iter()
        .map(|vp| {
            JsonValue::Object(vec![
                (
                    String::from("id"),
                    JsonValue::Str(vp.manifest.pack.id.clone()),
                ),
                (
                    String::from("version"),
                    JsonValue::Str(vp.manifest.pack.version.clone()),
                ),
                (
                    String::from("description"),
                    JsonValue::Str(vp.manifest.pack.description.clone()),
                ),
                (
                    String::from("canonical_digest"),
                    JsonValue::Str(vp.signature.canonical_digest.clone()),
                ),
                (String::from("verified"), JsonValue::Bool(true)),
            ])
        })
        .collect();
    JsonValue::Object(vec![(String::from("packs"), JsonValue::Array(items))]).to_json()
}

#[must_use]
pub fn format_detect_json(matches: &[DetectionMatch]) -> String {
    let items: Vec<JsonValue> = matches
        .iter()
        .map(|m| {
            JsonValue::Object(vec![
                (
                    String::from("id"),
                    JsonValue::Str(m.pack.manifest.pack.id.clone()),
                ),
                (
                    String::from("version"),
                    JsonValue::Str(m.pack.manifest.pack.version.clone()),
                ),
                (
                    String::from("matched_files"),
                    JsonValue::Array(
                        m.matched_files
                            .iter()
                            .cloned()
                            .map(JsonValue::Str)
                            .collect(),
                    ),
                ),
                (
                    String::from("matched_lockfiles"),
                    JsonValue::Array(
                        m.matched_lockfiles
                            .iter()
                            .cloned()
                            .map(JsonValue::Str)
                            .collect(),
                    ),
                ),
                (
                    String::from("canonical_digest"),
                    JsonValue::Str(m.pack.signature.canonical_digest.clone()),
                ),
            ])
        })
        .collect();
    JsonValue::Object(vec![
        (String::from("matched"), JsonValue::Array(items)),
        (
            String::from("fallback"),
            if matches.is_empty() {
                JsonValue::Str(String::from("llm-research"))
            } else {
                JsonValue::Null
            },
        ),
    ])
    .to_json()
}

fn pack_gate(name: &str, question: &str, command: &str, paths: &[&str]) -> PackGate {
    PackGate {
        name: String::from(name),
        question: String::from(question),
        tier: String::from("off-ci"),
        command: String::from(command),
        timeout_seconds: Some(120),
        shards: None,
        paths: paths.iter().map(|s| (*s).to_owned()).collect(),
        tool: String::from("ratchet"),
    }
}

#[must_use]
pub fn verification_class_gates(pack_id: &str) -> Vec<PackGate> {
    let mut gates = vec![
        pack_gate(
            "hazards",
            "Does every STPA UCA row link to a live symbol, boundary test, and concrete bite?",
            "ratchet quality hazards",
            &["docs/safety/stpa.md", "quality/bites*.toml"],
        ),
        pack_gate(
            "eval-falsify",
            "Do eval suites enforce noop == 0.0, oracle == 1.0, and benchmark liveness?",
            "ratchet quality eval-falsify",
            &["evals/**"],
        ),
        pack_gate(
            "clean-room-oracle",
            "Are stdlib-only reference oracles guard-protected and passing?",
            "ratchet quality clean-room-oracle",
            &["quality/oracles.toml", "specs/**"],
        ),
        pack_gate(
            "query-amplification",
            "Does Q(10N) SQL query count stay within constant bounds of Q(N)?",
            "ratchet quality query-amplification",
            &["migrations/**"],
        ),
    ];
    if pack_id == "rust-cargo" {
        gates.extend([
            pack_gate(
                "crate-disjoint",
                "Do safety-monitor crates share zero dependencies with monitored crates?",
                "ratchet quality crate-disjoint",
                &["Cargo.toml", "crates/**/Cargo.toml"],
            ),
            pack_gate(
                "rust-purity",
                "Do pure domain/kernel crates compile cleanly for wasm32-unknown-unknown?",
                "ratchet quality rust-purity",
                &["crates/**/*.rs", "Cargo.toml"],
            ),
            pack_gate(
                "kernel-anchors",
                "Does every declared kernel anchor exist across Kernel, Reference, and Test?",
                "ratchet quality kernel-anchors",
                &["quality/kernel-anchors.toml", "crates/**/*.rs"],
            ),
            pack_gate(
                "reachability",
                "Does every pub fn in domain crates reach a non-test entrypoint?",
                "ratchet quality reachability",
                &["crates/**/*.rs"],
            ),
            pack_gate(
                "rust-encapsulation",
                "Do validated try_new/parse types forbid pub fields and unchecked Deserialize?",
                "ratchet quality rust-encapsulation",
                &["crates/**/*.rs"],
            ),
        ]);
    }
    gates
}

#[must_use]
pub fn verification_class_triggers(pack_id: &str) -> Vec<PackTrigger> {
    let common = vec![
        String::from("hazards"),
        String::from("eval-falsify"),
        String::from("clean-room-oracle"),
        String::from("query-amplification"),
    ];
    if pack_id == "rust-cargo" {
        let mut all = vec![
            String::from("crate-disjoint"),
            String::from("rust-purity"),
            String::from("kernel-anchors"),
            String::from("reachability"),
            String::from("rust-encapsulation"),
        ];
        all.extend(common);
        vec![PackTrigger {
            application_type: String::from("high-assurance"),
            globs: vec![
                String::from("crates/**/*.rs"),
                String::from("docs/safety/**"),
                String::from("evals/**"),
                String::from("quality/**"),
            ],
            gates: all,
        }]
    } else {
        let src_glob = match pack_id {
            "python-uv" => "src/**/*.py",
            "ts-pnpm" => "src/**/*.ts",
            _ => "**/*.go",
        };
        vec![PackTrigger {
            application_type: String::from("high-assurance"),
            globs: vec![
                String::from(src_glob),
                String::from("docs/safety/**"),
                String::from("evals/**"),
                String::from("quality/**"),
            ],
            gates: common,
        }]
    }
}

pub fn apply_verification_triggers(pack: &mut StackPack) {
    let existing_gates: BTreeSet<String> = pack.gates.iter().map(|g| g.name.clone()).collect();
    pack.gates.extend(
        verification_class_gates(&pack.pack.id)
            .into_iter()
            .filter(|g| !existing_gates.contains(&g.name)),
    );
    let existing_triggers: BTreeSet<String> = pack
        .triggers
        .iter()
        .map(|t| t.application_type.clone())
        .collect();
    pack.triggers.extend(
        verification_class_triggers(&pack.pack.id)
            .into_iter()
            .filter(|t| !existing_triggers.contains(&t.application_type)),
    );
}

fn toml_str_list(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| JsonValue::Str(s.clone()).to_json())
        .collect();
    format!("[{}]", parts.join(", "))
}

#[must_use]
pub fn format_pack_toml(pack: &StackPack) -> String {
    use std::fmt::Write as _;
    let q = |s: &str| JsonValue::Str(s.to_owned()).to_json();
    let mut out = String::new();
    let _ = writeln!(out, "[pack]");
    let _ = writeln!(out, "id = {}", q(&pack.pack.id));
    let _ = writeln!(out, "version = {}", q(&pack.pack.version));
    let _ = writeln!(out, "schema_version = {}", pack.pack.schema_version);
    let _ = writeln!(out, "description = {}", q(&pack.pack.description));
    let _ = writeln!(
        out,
        "detect_files = {}",
        toml_str_list(&pack.pack.detect_files)
    );
    let _ = writeln!(
        out,
        "detect_lockfiles = {}",
        toml_str_list(&pack.pack.detect_lockfiles)
    );
    let _ = writeln!(out, "cache_keys = {}", toml_str_list(&pack.pack.cache_keys));
    let _ = writeln!(
        out,
        "junit_flags = {}",
        toml_str_list(&pack.pack.junit_flags)
    );
    let _ = writeln!(out, "assets = {}", toml_str_list(&pack.pack.assets));
    for g in &pack.gates {
        let _ = writeln!(out, "\n[[gate]]");
        let _ = writeln!(out, "name = {}", q(&g.name));
        let _ = writeln!(out, "question = {}", q(&g.question));
        let _ = writeln!(out, "tier = {}", q(&g.tier));
        let _ = writeln!(out, "command = {}", q(&g.command));
        let _ = g
            .timeout_seconds
            .map(|t| writeln!(out, "timeout_seconds = {t}"));
        let _ = g.shards.map(|s| writeln!(out, "shards = {s}"));
        let _ = writeln!(out, "paths = {}", toml_str_list(&g.paths));
        let _ = writeln!(out, "tool = {}", q(&g.tool));
    }
    for t in &pack.triggers {
        let _ = writeln!(out, "\n[[trigger]]");
        let _ = writeln!(out, "application_type = {}", q(&t.application_type));
        let _ = writeln!(out, "globs = {}", toml_str_list(&t.globs));
        let _ = writeln!(out, "gates = {}", toml_str_list(&t.gates));
    }
    for b in &pack.bites {
        let _ = writeln!(out, "\n[[bite]]");
        let _ = writeln!(out, "gate = {}", q(&b.gate));
        let _ = writeln!(out, "name = {}", q(&b.name));
        let _ = writeln!(out, "proof = {}", q(&b.proof));
        let _ = writeln!(out, "expect = {}", q(&b.expect));
        let _ = writeln!(out, "fault_kind = {}", q(&b.fault_kind));
        let _ = writeln!(out, "target_glob = {}", q(&b.target_glob));
    }
    let _ = writeln!(out, "\n[helpers]");
    let _ = writeln!(out, "formal = {}", q(&pack.helpers.formal));
    let _ = writeln!(out, "browser = {}", q(&pack.helpers.browser));
    let _ = writeln!(out, "anti_tautology = {}", q(&pack.helpers.anti_tautology));
    let _ = writeln!(out, "metrics = {}", q(&pack.helpers.metrics));
    let _ = writeln!(out, "cargo_profile = {}", q(&pack.helpers.cargo_profile));
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::crypto::{decode_hex_array, ed25519_public_key, encode_hex};

    use super::{
        DEFAULT_KEY_ID, PACK_FILENAME, PackError, REGISTRY_FILENAME, REGISTRY_PUBKEY_FILENAME,
        SIGNATURE_FILENAME, apply_verification_triggers, detect_packs, format_detect_json,
        format_list_json, format_pack_toml, load_verified_registry, parse_pack_toml,
        parse_pubkey_file, parse_registry_json, parse_seed_input, parse_signature_json, sign_pack,
        update_registry, verify_pack,
    };

    const TEST_SEED_HEX: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";

    fn sample_pack_toml(id: &str, detect_file: &str, lockfile: &str, assets_line: &str) -> String {
        format!(
            r#"[pack]
id = "{id}"
version = "1.0.0"
schema_version = 1
description = "Sample pack {id}"
detect_files = ["{detect_file}"]
detect_lockfiles = ["{lockfile}"]
cache_keys = ["{lockfile}"]
junit_flags = ["--junit"]
{assets_line}

[[gate]]
name = "lint"
question = "Does the code lint?"
tier = "0"
command = "check-lint"
timeout_seconds = 30
shards = 1
paths = ["src/**"]
tool = "sample-linter"

[[trigger]]
application_type = "service"
globs = ["src/**"]
gates = ["lint"]

[[bite]]
gate = "lint"
name = "lint-bite"
proof = "plant-lint-fault"
expect = "non-zero"
fault_kind = "append_line"
target_glob = "src/**"

[helpers]
formal = "formal-cmd"
browser = "browser-cmd"
anti_tautology = "anti-tautology-cmd"
"#
        )
    }

    fn temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-packs-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_file(path: &Path, contents: &[u8]) {
        let _ = path.parent().map(fs::create_dir_all);
        let _ = fs::write(path, contents);
    }

    fn test_seed() -> [u8; 32] {
        decode_hex_array::<32>(TEST_SEED_HEX).unwrap_or([0u8; 32])
    }

    #[test]
    fn pack_error_display_covers_all_variants() {
        let errs = [
            PackError::Io(String::from("io")),
            PackError::Toml(crate::toml::TomlError::new(1, "bad")),
            PackError::Json(crate::json::JsonError::UnexpectedEof),
            PackError::Crypto(crate::crypto::CryptoError::OddHexLength),
            PackError::Validation(String::from("val")),
            PackError::Verification(String::from("ver")),
        ];
        for err in errs {
            assert_ne!(err.to_string(), "");
        }
    }

    #[test]
    fn parse_pack_toml_validates_schema_and_rejects_bad_inputs() {
        let valid = sample_pack_toml("alpha", "alpha.toml", "alpha.lock", "");
        let parsed = parse_pack_toml(&valid);
        assert!(parsed.is_ok());

        let minimal = r#"[pack]
id = "min_pack"
version = "1.0.0"
schema_version = 1
description = "Minimal"
detect_files = ["marker.txt"]

[[gate]]
name = "check"
question = "ok?"
tier = "1"
command = "run-check"
tool = "checker"

[helpers]
formal = "f"
"#;
        assert!(parse_pack_toml(minimal).is_ok());

        let no_helpers = r#"[pack]
id = "no_helpers"
version = "1.0.0"
schema_version = 1
description = "No helpers"
detect_files = ["marker.txt"]

[[gate]]
name = "check"
question = "ok?"
tier = "1"
command = "run-check"
tool = "checker"
"#;
        assert!(parse_pack_toml(no_helpers).is_ok());

        let bad_cases = [
            "not toml =",
            "[unknown]\na = 1\n",
            "[[gate]]\nname = \"a\"\n",
            "[pack]\nid = \"Bad ID!\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "[pack]\nid = \"a\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 2\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = \"1\"\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = []\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\nassets = [\"../escape\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\nassets = [\"/abs\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\nassets = [\"a\\\\b\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\ncache_keys = 1\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "gate = []\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "gate = [1]\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"9\"\ncommand = \"c\"\ntool = \"t\"\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\ntimeout_seconds = -1\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\nshards = 5000000000\n",
            "trigger = 1\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n",
            "trigger = [1]\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n[[trigger]]\napplication_type = \"cli\"\nglobs = [\"**\"]\ngates = [\"missing\"]\n",
            "bite = 1\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n",
            "bite = [1]\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n[[bite]]\ngate = \"missing\"\nname = \"b\"\nproof = \"p\"\nexpect = \"e\"\nfault_kind = \"f\"\ntarget_glob = \"*\"\n",
            "helpers = 1\n[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n",
            "[pack]\nid = \"a\"\nversion = \"1\"\nschema_version = 1\ndescription = \"d\"\ndetect_files = [\"a\"]\n[[gate]]\nname = \"g\"\nquestion = \"q\"\ntier = \"0\"\ncommand = \"c\"\ntool = \"t\"\n[helpers]\nformal = 1\n",
        ];
        for bad in bad_cases {
            assert!(parse_pack_toml(bad).is_err(), "expected error for: {bad}");
        }
    }

    #[test]
    fn sign_verify_tamper_and_registry_detection_flow() {
        let dir = temp_dir("flow");
        let reg = dir.join("packs");
        let alpha_dir = reg.join("alpha");
        let beta_dir = reg.join("beta");
        write_file(
            &alpha_dir.join(PACK_FILENAME),
            sample_pack_toml(
                "alpha",
                "alpha.toml",
                "alpha.lock",
                "assets = [\"assets/extra.txt\"]",
            )
            .as_bytes(),
        );
        write_file(&alpha_dir.join("assets/extra.txt"), b"extra-payload\n");
        write_file(
            &beta_dir.join(PACK_FILENAME),
            sample_pack_toml("beta", "beta.toml", "beta.lock", "").as_bytes(),
        );

        let seed = test_seed();
        let pubkey = ed25519_public_key(&seed);

        assert!(sign_pack(&alpha_dir, &seed, DEFAULT_KEY_ID).is_ok());
        assert!(sign_pack(&beta_dir, &seed, DEFAULT_KEY_ID).is_ok());
        let reg_manifest = update_registry(&reg, &seed, DEFAULT_KEY_ID);
        assert!(reg_manifest.is_ok());

        let verified = verify_pack(&alpha_dir, &pubkey);
        assert!(verified.is_ok());
        let loaded = load_verified_registry(&reg, None);
        assert!(loaded.is_ok());
        let (loaded_reg, loaded_packs) = loaded.unwrap_or_default();
        assert_eq!(loaded_reg.packs.len(), 2);
        assert_eq!(loaded_packs.len(), 2);
        assert!(format_list_json(&loaded_packs).contains("\"alpha\""));

        let repo_alpha = dir.join("repo-alpha");
        write_file(&repo_alpha.join("alpha.toml"), b"");
        write_file(&repo_alpha.join("alpha.lock"), b"");
        write_file(&repo_alpha.join("beta.toml"), b"");
        let detected = detect_packs(&repo_alpha, &reg, None).unwrap_or_default();
        assert_eq!(detected.len(), 2);
        assert_eq!(detected[0].pack.manifest.pack.id, "alpha");
        assert_eq!(detected[1].pack.manifest.pack.id, "beta");
        assert!(format_detect_json(&detected).contains("\"fallback\":null"));

        let repo_tie = dir.join("repo-tie");
        write_file(&repo_tie.join("alpha.toml"), b"");
        write_file(&repo_tie.join("beta.toml"), b"");
        let tied = detect_packs(&repo_tie, &reg, None).unwrap_or_default();
        assert_eq!(tied.len(), 2);
        assert_eq!(tied[0].pack.manifest.pack.id, "alpha");
        assert_eq!(tied[1].pack.manifest.pack.id, "beta");

        let repo_unknown = dir.join("repo-unknown");
        let _ = fs::create_dir_all(&repo_unknown);
        let none_matched = detect_packs(&repo_unknown, &reg, None).unwrap_or_default();
        assert_eq!(none_matched.len(), 0);
        assert!(format_detect_json(&none_matched).contains("\"fallback\":\"llm-research\""));

        let seed_file = dir.join("seed.key");
        write_file(&seed_file, format!("{TEST_SEED_HEX}\n").as_bytes());
        assert_eq!(parse_seed_input(TEST_SEED_HEX).ok(), Some(seed));
        assert_eq!(
            parse_seed_input(seed_file.to_str().unwrap_or_default()).ok(),
            Some(seed)
        );
        assert!(parse_seed_input(&dir.join("missing.key").to_string_lossy()).is_err());
        assert!(parse_pubkey_file(&dir.join("missing.pub")).is_err());

        write_file(&alpha_dir.join("assets/extra.txt"), b"tampered\n");
        assert!(verify_pack(&alpha_dir, &pubkey).is_err());
        write_file(&alpha_dir.join("assets/extra.txt"), b"extra-payload\n");
        assert!(verify_pack(&alpha_dir, &pubkey).is_ok());

        let mut wrong_pk = pubkey;
        wrong_pk[0] ^= 0xff;
        assert!(verify_pack(&alpha_dir, &wrong_pk).is_err());

        let orig_pack = fs::read(alpha_dir.join(PACK_FILENAME)).unwrap_or_default();
        let mut tampered_pack = orig_pack.clone();
        tampered_pack.push(b'\n');
        write_file(&alpha_dir.join(PACK_FILENAME), &tampered_pack);
        assert!(verify_pack(&alpha_dir, &pubkey).is_err());
        write_file(&alpha_dir.join(PACK_FILENAME), &orig_pack);

        let sig_path = alpha_dir.join(SIGNATURE_FILENAME);
        let orig_sig = fs::read_to_string(&sig_path).unwrap_or_default();
        let forged_sig = orig_sig.replace("\"signature\":\"", "\"signature\":\"00");
        write_file(&sig_path, forged_sig.as_bytes());
        assert!(verify_pack(&alpha_dir, &pubkey).is_err());
        let _ = fs::remove_file(&sig_path);
        assert!(verify_pack(&alpha_dir, &pubkey).is_err());
        write_file(&sig_path, orig_sig.as_bytes());

        let bad_pub_path = dir.join("other.pub");
        write_file(
            &bad_pub_path,
            format!("{}\n", encode_hex(&wrong_pk)).as_bytes(),
        );
        assert!(load_verified_registry(&reg, Some(&bad_pub_path)).is_err());

        let reg_path = reg.join(REGISTRY_FILENAME);
        let reg_raw = fs::read_to_string(&reg_path).unwrap_or_default();
        write_file(
            &reg_path,
            reg_raw.replace("\"1.0.0\"", "\"9.9.9\"").as_bytes(),
        );
        assert!(load_verified_registry(&reg, None).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verification_and_parser_edge_cases_fail_closed() {
        let dir = temp_dir("edges");
        let seed = test_seed();
        let pubkey = ed25519_public_key(&seed);

        assert!(verify_pack(&dir.join("missing"), &pubkey).is_err());
        assert!(sign_pack(&dir.join("missing"), &seed, DEFAULT_KEY_ID).is_err());
        assert!(update_registry(&dir.join("missing"), &seed, DEFAULT_KEY_ID).is_err());
        assert!(load_verified_registry(&dir.join("missing"), None).is_err());

        let bad_utf8_dir = dir.join("bad-utf8");
        write_file(&bad_utf8_dir.join(PACK_FILENAME), &[0xff, 0xfe]);
        assert!(sign_pack(&bad_utf8_dir, &seed, DEFAULT_KEY_ID).is_err());
        let bad_utf8_sha = crate::crypto::sha256_hex(&[0xff, 0xfe]);
        let bad_utf8_sig = format!(
            r#"{{"schema_version":1,"pack_id":"a","pack_version":"1.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{"pack.toml":"{bad_utf8_sha}"}},"canonical_digest":"{}","signature":"{}"}}"#,
            "00".repeat(32),
            "00".repeat(64)
        );
        write_file(
            &bad_utf8_dir.join(SIGNATURE_FILENAME),
            bad_utf8_sig.as_bytes(),
        );
        assert!(verify_pack(&bad_utf8_dir, &pubkey).is_err());

        let missing_asset_dir = dir.join("missing-asset");
        write_file(
            &missing_asset_dir.join(PACK_FILENAME),
            sample_pack_toml("a", "a.toml", "a.lock", "assets = [\"nope.txt\"]").as_bytes(),
        );
        assert!(sign_pack(&missing_asset_dir, &seed, DEFAULT_KEY_ID).is_err());

        let mismatch_dir = dir.join("mismatch");
        let pack_src = sample_pack_toml("realid", "a.toml", "a.lock", "");
        write_file(&mismatch_dir.join(PACK_FILENAME), pack_src.as_bytes());
        let sha = crate::crypto::sha256_hex(pack_src.as_bytes());
        let z32 = "00".repeat(32);
        let z64 = "00".repeat(64);

        let cases = [
            format!(
                r#"{{"schema_version":1,"pack_id":"realid","pack_version":"1.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{}},"canonical_digest":"{z32}","signature":"{z64}"}}"#
            ),
            format!(
                r#"{{"schema_version":1,"pack_id":"other","pack_version":"1.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{"pack.toml":"{sha}"}},"canonical_digest":"{z32}","signature":"{z64}"}}"#
            ),
            format!(
                r#"{{"schema_version":1,"pack_id":"realid","pack_version":"2.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{"pack.toml":"{sha}"}},"canonical_digest":"{z32}","signature":"{z64}"}}"#
            ),
            format!(
                r#"{{"schema_version":1,"pack_id":"realid","pack_version":"1.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{"pack.toml":"{sha}","extra.txt":"{z32}"}},"canonical_digest":"{z32}","signature":"{z64}"}}"#
            ),
            format!(
                r#"{{"schema_version":1,"pack_id":"realid","pack_version":"1.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{"pack.toml":"{sha}"}},"canonical_digest":"{z32}","signature":"{z64}"}}"#
            ),
        ];
        for sig_json in cases {
            write_file(&mismatch_dir.join(SIGNATURE_FILENAME), sig_json.as_bytes());
            assert!(verify_pack(&mismatch_dir, &pubkey).is_err());
        }

        let missing_signed_asset_dir = dir.join("missing-signed-asset");
        let pack_with_asset =
            sample_pack_toml("hasasset", "a.toml", "a.lock", "assets = [\"gone.txt\"]");
        write_file(
            &missing_signed_asset_dir.join(PACK_FILENAME),
            pack_with_asset.as_bytes(),
        );
        let asset_pack_sha = crate::crypto::sha256_hex(pack_with_asset.as_bytes());
        let missing_asset_sig = format!(
            r#"{{"schema_version":1,"pack_id":"hasasset","pack_version":"1.0.0","algorithm":"ed25519-sha256","key_id":"k","files":{{"pack.toml":"{asset_pack_sha}","gone.txt":"{z32}"}},"canonical_digest":"{z32}","signature":"{z64}"}}"#
        );
        write_file(
            &missing_signed_asset_dir.join(SIGNATURE_FILENAME),
            missing_asset_sig.as_bytes(),
        );
        assert!(verify_pack(&missing_signed_asset_dir, &pubkey).is_err());

        let reg_no_json = dir.join("reg-no-json");
        write_file(
            &reg_no_json.join(REGISTRY_PUBKEY_FILENAME),
            format!("{}\n", encode_hex(&pubkey)).as_bytes(),
        );
        assert!(load_verified_registry(&reg_no_json, None).is_err());

        let unwritable_reg = dir.join("unwritable-reg");
        let _ = fs::create_dir_all(unwritable_reg.join(REGISTRY_PUBKEY_FILENAME));
        assert!(update_registry(&unwritable_reg, &seed, DEFAULT_KEY_ID).is_err());

        let unwritable_reg_json = dir.join("unwritable-reg-json");
        let _ = fs::create_dir_all(unwritable_reg_json.join(REGISTRY_FILENAME));
        assert!(update_registry(&unwritable_reg_json, &seed, DEFAULT_KEY_ID).is_err());

        let unwritable_sig = dir.join("unwritable-sig");
        write_file(
            &unwritable_sig.join(PACK_FILENAME),
            sample_pack_toml("u", "u.toml", "u.lock", "").as_bytes(),
        );
        let _ = fs::create_dir_all(unwritable_sig.join(SIGNATURE_FILENAME));
        assert!(sign_pack(&unwritable_sig, &seed, DEFAULT_KEY_ID).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_and_registry_json_parsers_reject_malformed_inputs() {
        let z32 = "00".repeat(32);
        for bad_sig in [
            "{",
            "{}",
            r#"{"schema_version":2}"#,
            r#"{"schema_version":1}"#,
            r#"{"schema_version":1,"pack_id":"a","pack_version":"1","algorithm":"rsa"}"#,
            r#"{"schema_version":1,"pack_id":"a","pack_version":"1","algorithm":"ed25519-sha256","key_id":"k","files":1}"#,
            r#"{"schema_version":1,"pack_id":"a","pack_version":"1","algorithm":"ed25519-sha256","key_id":"k","files":{"a":1}}"#,
        ] {
            assert!(parse_signature_json(bad_sig).is_err());
        }

        for bad_reg in [
            "{",
            "{}",
            r#"{"schema_version":2}"#,
            &format!(r#"{{"schema_version":1,"key_id":"k","public_key":"{z32}","packs":1}}"#),
            &format!(
                r#"{{"schema_version":1,"key_id":"k","public_key":"{z32}","packs":[{{"id":"a","version":"1","path":"../bad","description":"d","detect_files":[],"detect_lockfiles":[],"pack_sha256":"{z32}","canonical_digest":"{z32}"}}]}}"#
            ),
            &format!(
                r#"{{"schema_version":1,"key_id":"k","public_key":"{z32}","packs":[{{"id":"a","version":"1","path":"a","description":"d","detect_files":1,"detect_lockfiles":[],"pack_sha256":"{z32}","canonical_digest":"{z32}"}}]}}"#
            ),
            &format!(
                r#"{{"schema_version":1,"key_id":"k","public_key":"{z32}","packs":[{{"id":"a","version":"1","path":"a","description":"d","detect_files":[1],"detect_lockfiles":[],"pack_sha256":"{z32}","canonical_digest":"{z32}"}}]}}"#
            ),
        ] {
            assert!(parse_registry_json(bad_reg).is_err());
        }
    }

    #[test]
    fn first_party_registry_verifies_and_detects_all_four_stacks() {
        let reg = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
        let loaded = load_verified_registry(&reg, None);
        assert!(loaded.is_ok());
        let (manifest, packs) = loaded.unwrap_or_default();
        assert_eq!(manifest.packs.len(), 4);
        let ids: Vec<&str> = packs.iter().map(|p| p.manifest.pack.id.as_str()).collect();
        assert_eq!(ids, vec!["go", "python-uv", "rust-cargo", "ts-pnpm"]);
        for vp in &packs {
            assert!(
                vp.manifest.gates.iter().any(|g| g.name == "metrics"),
                "pack {} missing metrics gate",
                vp.manifest.pack.id
            );
            assert_eq!(vp.manifest.helpers.metrics, "ratchet quality metrics");
        }
        assert!(packs.iter().any(|rp| {
            rp.manifest.pack.id == "rust-cargo"
                && !rp.manifest.helpers.cargo_profile.is_empty()
                && rp
                    .manifest
                    .gates
                    .iter()
                    .all(|g| !g.command.contains("cargo audit") && !g.command.contains("trivy"))
        }));

        let dir = temp_dir("first-party-detect");
        for (sub, marker, expected) in [
            ("r", "Cargo.toml", "rust-cargo"),
            ("p", "pyproject.toml", "python-uv"),
            ("t", "package.json", "ts-pnpm"),
            ("g", "go.mod", "go"),
        ] {
            let repo = dir.join(sub);
            write_file(&repo.join(marker), b"");
            let found = detect_packs(&repo, &reg, None).unwrap_or_default();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].pack.manifest.pack.id, expected);
        }
        let unlisted = dir.join("unlisted");
        let _ = fs::create_dir_all(&unlisted);
        let none = detect_packs(&unlisted, &reg, None).unwrap_or_default();
        assert_eq!(none.len(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verification_class_triggers_augment_all_four_packs_and_verify_signed() {
        let reg = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packs");
        let (_, packs) = load_verified_registry(&reg, None).unwrap_or_default();
        let seed = test_seed();
        let pubkey = ed25519_public_key(&seed);
        let tmp = temp_dir("verify-triggers");
        for vp in packs {
            let mut augmented = vp.manifest.clone();
            apply_verification_triggers(&mut augmented);
            let trig = augmented
                .triggers
                .iter()
                .find(|t| t.application_type == "high-assurance");
            let expected_len = if augmented.pack.id == "rust-cargo" {
                9
            } else {
                4
            };
            assert_eq!(trig.map(|t| t.gates.len()), Some(expected_len));
            let pack_dir = tmp.join(&augmented.pack.id);
            write_file(
                &pack_dir.join(PACK_FILENAME),
                format_pack_toml(&augmented).as_bytes(),
            );
            for asset in &augmented.pack.assets {
                let bytes = fs::read(vp.pack_dir.join(asset)).unwrap_or_default();
                write_file(&pack_dir.join(asset), &bytes);
            }
            assert!(sign_pack(&pack_dir, &seed, "test-key").is_ok());
            let verified = verify_pack(&pack_dir, &pubkey);
            assert!(verified.is_ok(), "{}: {:?}", augmented.pack.id, verified);
        }
        let _ = fs::remove_dir_all(&tmp);
    }
}
