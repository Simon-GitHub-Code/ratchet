use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{
    ArchitectureConfig, ArchitecturePart, CURRENT_SCHEMA_VERSION, CeilingsConfig, ConfigError,
    FormalConfig, GateConfig, GuardConfig, ProjectConfig, RatchetConfig, SuiteConfig,
};
use crate::git::git_output;
use crate::toml::{TomlValue, parse_toml};

#[derive(Debug, Clone, PartialEq)]
pub struct MigrationReport {
    pub config: RatchetConfig,
    pub toml: String,
    pub gates_count: usize,
    pub guards_count: usize,
    pub thresholds_count: usize,
    pub bites_count: usize,
    pub bites_split_files: usize,
    pub written_path: Option<PathBuf>,
}

fn extract_backticks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let item = after[..end].trim();
        if !item.is_empty() {
            out.push(item.to_owned());
        }
        rest = &after[end + 1..];
    }
    out
}

fn section_lines<'a>(markdown: &'a str, heading: &str) -> Vec<&'a str> {
    let mut active = false;
    let mut out = Vec::new();
    let level = heading.bytes().take_while(|b| *b == b'#').count();
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed == heading {
            active = true;
            continue;
        }
        if active && trimmed.starts_with('#') {
            let cur_level = trimmed.bytes().take_while(|b| *b == b'#').count();
            if cur_level <= level && trimmed.as_bytes().get(cur_level) == Some(&b' ') {
                break;
            }
        }
        if active {
            out.push(line);
        }
    }
    out
}

fn parse_markdown_table(lines: &[&str]) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut saw_header = false;
    let mut saw_sep = false;
    for raw in lines {
        let line = raw.trim();
        if !line.starts_with('|') {
            if saw_sep {
                break;
            }
            continue;
        }
        let inner = line.trim_start_matches('|').trim_end_matches('|');
        let cells: Vec<String> = inner.split('|').map(|c| c.trim().to_owned()).collect();
        if !saw_header {
            saw_header = true;
            continue;
        }
        if !saw_sep {
            if cells
                .iter()
                .all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' '))
            {
                saw_sep = true;
            }
            continue;
        }
        rows.push(cells);
    }
    rows
}

fn has_shell_control_flow(line: &str) -> bool {
    let trimmed = line.trim();
    ["if ", "for ", "while ", "case "]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
        || trimmed
            .split(|c: char| c.is_whitespace() || c == ';')
            .any(|tok| matches!(tok, "then" | "do" | "fi" | "done" | "esac"))
}

fn recipe_requires_just_wrapper(lines: &[String]) -> bool {
    lines.first().is_some_and(|l| l.starts_with("#!"))
        || lines.iter().any(|l| l.contains("<<") || l.ends_with('\\'))
        || (lines.len() > 1 && lines.iter().any(|l| has_shell_control_flow(l)))
}

fn parse_justfile_recipes(text: &str) -> (BTreeMap<String, String>, BTreeMap<String, Vec<String>>) {
    let mut recipes = BTreeMap::new();
    let mut vars = BTreeMap::new();
    let mut current_name: Option<String> = None;
    let mut current_body: Vec<String> = Vec::new();
    let flush = |name: &mut Option<String>,
                 body: &mut Vec<String>,
                 recipes: &mut BTreeMap<String, String>| {
        if let Some(n) = name.take() {
            if !body.is_empty() {
                if recipe_requires_just_wrapper(body) {
                    recipes.insert(n.clone(), format!("just {n}"));
                } else {
                    let cmds: Vec<&str> = body
                        .iter()
                        .map(String::as_str)
                        .filter(|l| !l.starts_with('#'))
                        .collect();
                    if !cmds.is_empty() {
                        recipes.insert(n, cmds.join(" && "));
                    }
                }
            }
            body.clear();
        }
    };
    for line in text.lines() {
        if line.starts_with("    ") || line.starts_with('\t') {
            if current_name.is_some() {
                let cmd = line.trim().trim_start_matches('@').trim();
                if !cmd.is_empty() {
                    current_body.push(cmd.to_owned());
                }
            }
            continue;
        }
        flush(&mut current_name, &mut current_body, &mut recipes);
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once(":=") {
            let key = lhs.trim();
            let val = rhs.trim().trim_matches('"').trim_matches('\'');
            let tokens: Vec<String> = val.split_whitespace().map(str::to_owned).collect();
            vars.insert(key.to_owned(), tokens);
            continue;
        }
        if let Some((head, _)) = trimmed.split_once(':') {
            let candidate = head.split_whitespace().next().unwrap_or("");
            if !candidate.is_empty()
                && !candidate.starts_with('[')
                && candidate
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                current_name = Some(candidate.to_owned());
            }
        }
    }
    flush(&mut current_name, &mut current_body, &mut recipes);
    (recipes, vars)
}

fn repo_name_from_remote_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let tail = trimmed
        .rsplit_once(['/', ':'])
        .map_or(trimmed, |(_, name)| name);
    let cleaned = tail.strip_suffix(".git").unwrap_or(tail).trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

fn derive_project_name(root: &Path) -> String {
    if let Some(remote) = git_output(root, &["config", "--get", "remote.origin.url"])
        && let Some(name) = repo_name_from_remote_url(&remote)
    {
        return name;
    }
    root.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("project")
        .to_owned()
}

fn parse_application_types_line(rest: &str) -> Vec<String> {
    if rest.contains('<') {
        return Vec::new();
    }
    let backticked = extract_backticks(rest);
    if !backticked.is_empty() {
        return backticked;
    }
    rest.split(',')
        .map(|part| part.trim().trim_matches('`').to_ascii_lowercase())
        .filter(|part| !part.is_empty() && !part.starts_with("none"))
        .collect()
}

fn file_contains_any(path: &Path, needles: &[&str]) -> bool {
    fs::read_to_string(path).is_ok_and(|text| needles.iter().any(|n| text.contains(n)))
}

fn infer_application_types_from_repo(root: &Path) -> Vec<String> {
    let mut types = Vec::new();
    let has_web = [
        "index.html",
        "vite.config.ts",
        "vite.config.js",
        "next.config.js",
        "next.config.mjs",
        "next.config.ts",
        "web/package.json",
        "frontend/package.json",
    ]
    .iter()
    .any(|rel| root.join(rel).is_file())
        || file_contains_any(
            &root.join("package.json"),
            &["\"react\"", "\"vue\"", "\"svelte\"", "\"next\"", "\"vite\""],
        );
    let has_service = [
        "Dockerfile",
        "docker-compose.yml",
        "compose.yml",
        "openapi.yaml",
        "openapi.json",
    ]
    .iter()
    .any(|rel| root.join(rel).is_file())
        || file_contains_any(
            &root.join("Cargo.toml"),
            &["axum", "actix-web", "rocket", "warp", "tonic"],
        )
        || file_contains_any(
            &root.join("pyproject.toml"),
            &["fastapi", "flask", "django", "uvicorn"],
        );
    let has_cli = root.join("src/main.rs").is_file()
        || root.join("cmd").is_dir()
        || root.join("bin").is_dir()
        || file_contains_any(&root.join("pyproject.toml"), &["[project.scripts]"])
        || file_contains_any(&root.join("package.json"), &["\"bin\""]);
    let has_lib = root.join("src/lib.rs").is_file()
        || file_contains_any(&root.join("Cargo.toml"), &["[lib]"]);

    if has_service {
        types.push(String::from("service"));
    }
    if has_web {
        types.push(String::from("web-ui"));
    }
    if has_cli {
        types.push(String::from("cli"));
    }
    if has_lib || (types.is_empty() && root.join("pyproject.toml").is_file()) {
        types.push(String::from("library"));
    }
    types
}

fn parse_binding_project(root: &Path, binding: &str) -> ProjectConfig {
    let mut project = ProjectConfig {
        name: derive_project_name(root),
        ..ProjectConfig::default()
    };
    for raw in binding.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("- Ratchet plugin:") {
            let token = rest.split_whitespace().next().unwrap_or("");
            if !token.is_empty() && !token.starts_with('<') {
                token.clone_into(&mut project.ratchet_version);
            }
        } else if let Some(rest) = line.strip_prefix("- Default branch:") {
            if let Some(branch) = extract_backticks(rest).into_iter().next() {
                project.default_branch = branch;
            }
        } else if let Some(rest) = line.strip_prefix("- Application types:") {
            project.application_types = parse_application_types_line(rest);
        } else if let Some(rest) = line.strip_prefix("- Life events:")
            && rest.contains("deployed")
        {
            project.lifecycle = String::from("deployed");
        } else if let Some(rest) = line.strip_prefix("- Merge:")
            && rest.to_ascii_lowercase().contains("owner-only")
        {
            project.merge = String::from("owner");
        }
    }
    if project.application_types.is_empty() {
        project.application_types = infer_application_types_from_repo(root);
    }
    project.schema_version = CURRENT_SCHEMA_VERSION;
    project
}

fn parse_binding_architecture(binding: &str) -> ArchitectureConfig {
    let lines = section_lines(binding, "## Architecture");
    let rows = parse_markdown_table(&lines);
    let mut layers = Vec::new();
    let mut parts = Vec::new();
    for row in rows {
        if row.len() < 3 {
            continue;
        }
        let name = row[0].trim();
        if name.is_empty() || name.starts_with('<') {
            continue;
        }
        let paths = extract_backticks(&row[1]);
        let deps_raw = row[2].trim();
        let depends_on = if deps_raw.eq_ignore_ascii_case("nothing")
            || deps_raw.eq_ignore_ascii_case("none")
            || deps_raw.is_empty()
        {
            Vec::new()
        } else {
            deps_raw
                .split(',')
                .map(|s| s.trim().trim_matches('`').to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        };
        layers.push(name.to_owned());
        parts.push(ArchitecturePart {
            name: name.to_owned(),
            paths,
            depends_on,
            layer: name.to_owned(),
        });
    }
    ArchitectureConfig { layers, parts }
}

fn parse_gate_reads(binding: &str) -> BTreeMap<String, Vec<String>> {
    let mut reads = BTreeMap::new();
    for raw in section_lines(binding, "## What each gate reads") {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("- ") else {
            continue;
        };
        let Some((gate, rhs)) = rest.split_once(':') else {
            continue;
        };
        let paths = extract_backticks(rhs);
        let list = if paths.is_empty() {
            rhs.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            paths
        };
        if !list.is_empty() {
            reads.insert(gate.trim().to_owned(), list);
        }
    }
    reads
}

fn parse_shards_count(binding: &str) -> Option<u32> {
    for raw in section_lines(binding, "## Speed") {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("- Shards:")
            && let Ok(n) = rest.trim().parse::<u32>()
        {
            return Some(n);
        }
    }
    None
}

fn resolve_gate_command(
    entry_point: &str,
    gate_name: &str,
    recipes: &BTreeMap<String, String>,
) -> String {
    if let Some(body) = recipes.get(gate_name)
        && !body.contains("{{")
        && !body.contains("RATCHET_PLUGIN")
    {
        return body.clone();
    }
    entry_point.to_owned()
}

fn parse_binding_gates(
    binding: &str,
    recipes: &BTreeMap<String, String>,
    vars: &BTreeMap<String, Vec<String>>,
) -> Vec<GateConfig> {
    let lines = section_lines(binding, "## Gates");
    let rows = parse_markdown_table(&lines);
    let reads = parse_gate_reads(binding);
    let default_shards = parse_shards_count(binding);
    let mut sharded: BTreeSet<String> = BTreeSet::new();
    for key in ["tier1_sharded", "tier2_sharded"] {
        if let Some(list) = vars.get(key) {
            for item in list {
                sharded.insert(item.clone());
            }
        }
    }
    let mut gates = Vec::new();
    let mut seen = BTreeSet::new();
    for row in rows {
        if row.len() < 5 {
            continue;
        }
        let question = row[0].trim();
        let tool = row[1].trim();
        let tier_raw = row[2].trim();
        let entry_raw = row[4].trim();
        if tool.is_empty()
            || tool.starts_with("none")
            || tool.starts_with("later:")
            || question.starts_with('<')
        {
            continue;
        }
        let entry_point = extract_backticks(entry_raw)
            .into_iter()
            .next()
            .unwrap_or_else(|| entry_raw.to_owned());
        let gate_name = entry_point
            .split_whitespace()
            .last()
            .unwrap_or("")
            .to_owned();
        if gate_name.is_empty() || !seen.insert(gate_name.clone()) {
            continue;
        }
        let tier = match tier_raw {
            "0" | "1" | "2" | "off-ci" => tier_raw.to_owned(),
            _ => String::from("off-ci"),
        };
        let command = resolve_gate_command(&entry_point, &gate_name, recipes);
        let shards = if sharded.contains(&gate_name) {
            default_shards
        } else {
            None
        };
        let paths = reads.get(&gate_name).cloned().unwrap_or_default();
        gates.push(GateConfig {
            name: gate_name,
            question: question.to_owned(),
            tier,
            command,
            timeout_seconds: None,
            shards,
            paths,
            tool: tool.to_owned(),
            resource_lock: None,
            depends_on: Vec::new(),
        });
    }
    gates
}

fn parse_binding_suites(binding: &str, gates: &[GateConfig]) -> Vec<SuiteConfig> {
    let lines = section_lines(binding, "### Suites");
    let rows = parse_markdown_table(&lines);
    let gate_tiers: BTreeMap<&str, &str> = gates
        .iter()
        .map(|g| (g.name.as_str(), g.tier.as_str()))
        .collect();
    let mut suites = Vec::new();
    for row in rows {
        if row.len() < 4 {
            continue;
        }
        let name = row[0].trim();
        if name.is_empty() || name.starts_with('<') || name.starts_with("none") {
            continue;
        }
        let gate_cmd = extract_backticks(&row[1])
            .into_iter()
            .next()
            .unwrap_or_else(|| row[1].clone());
        let gate_name = gate_cmd.split_whitespace().last().unwrap_or("");
        let tier = gate_tiers.get(gate_name).copied().unwrap_or("1").to_owned();
        let paths = extract_backticks(&row[2]);
        let run_files = extract_backticks(&row[3])
            .into_iter()
            .next()
            .unwrap_or_else(|| gate_cmd.clone());
        suites.push(SuiteConfig {
            name: name.to_owned(),
            off_ci: tier == "off-ci",
            tier,
            command: run_files.clone(),
            paths,
            gate: (!gate_name.is_empty()).then(|| gate_name.to_owned()),
            run_files: Some(run_files),
        });
    }
    suites
}

fn parse_binding_formal(binding: &str) -> Vec<FormalConfig> {
    let lines = section_lines(binding, "## Formal verification");
    let mut specs = Vec::new();
    for raw in lines {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("- Model:")
            && !rest.contains('<')
        {
            specs = extract_backticks(rest);
        }
    }
    specs
        .into_iter()
        .enumerate()
        .map(|(idx, spec)| FormalConfig {
            name: format!("formal-{}", idx + 1),
            tool: String::from("formal"),
            mirrors: vec![spec.clone()],
            spec,
            command: String::from("just formal"),
            synced: None,
        })
        .collect()
}

fn flatten_thresholds(prefix: &str, value: &TomlValue, out: &mut BTreeMap<String, f64>) {
    if let Some(num) = value.as_f64() {
        out.insert(prefix.to_owned(), num);
    } else if let Some(tbl) = value.as_table() {
        for (k, v) in tbl {
            let next = format!("{prefix}.{k}");
            flatten_thresholds(&next, v, out);
        }
    }
}

fn parse_legacy_thresholds(
    text: &str,
    gates: &mut [GateConfig],
) -> Result<(CeilingsConfig, usize), ConfigError> {
    let root = parse_toml(text).map_err(ConfigError::Parse)?;
    let mut ceilings = CeilingsConfig::default();
    let mut count = 0usize;
    if let Some(ceil_tbl) = root.get("ceilings").and_then(TomlValue::as_table) {
        if let Some(sec_tbl) = ceil_tbl.get("seconds").and_then(TomlValue::as_table) {
            for (k, v) in sec_tbl {
                if let Some(num) = v.as_f64() {
                    count += 1;
                    match k.as_str() {
                        "tier0" => ceilings.tier0_seconds = Some(num),
                        "tier1" => ceilings.tier1_seconds = Some(num),
                        "tier2" => ceilings.tier2_seconds = Some(num),
                        _ => {
                            ceilings.per_gate.insert(k.clone(), num);
                            if num >= 0.0 {
                                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                                let secs = num as u64;
                                for gate in gates.iter_mut() {
                                    if gate.name == *k {
                                        gate.timeout_seconds = Some(secs);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(chg_tbl) = ceil_tbl.get("change").and_then(TomlValue::as_table) {
            if let Some(dp) = chg_tbl
                .get("decision_points")
                .and_then(TomlValue::as_i64)
                .and_then(|n| u64::try_from(n).ok())
            {
                ceilings.decision_points = Some(dp);
                count += 1;
            }
            if let Some(ap) = chg_tbl
                .get("architecture_parts")
                .and_then(TomlValue::as_i64)
                .and_then(|n| u64::try_from(n).ok())
            {
                ceilings.architecture_parts = Some(ap);
                count += 1;
            }
        }
        for (k, v) in ceil_tbl {
            if k != "seconds" && k != "change" {
                let before = ceilings.thresholds.len();
                flatten_thresholds(&format!("ceilings.{k}"), v, &mut ceilings.thresholds);
                count += ceilings.thresholds.len() - before;
            }
        }
    }
    for (k, v) in &root {
        if k != "ceilings" {
            let before = ceilings.thresholds.len();
            flatten_thresholds(k, v, &mut ceilings.thresholds);
            count += ceilings.thresholds.len() - before;
        }
    }
    Ok((ceilings, count))
}

fn parse_legacy_guards(text: &str) -> Result<Vec<GuardConfig>, ConfigError> {
    let root = parse_toml(text).map_err(ConfigError::Parse)?;
    let mut guards = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(groups) = root.get("group").and_then(TomlValue::as_array) {
        for item in groups {
            let Some(tbl) = item.as_table() else {
                continue;
            };
            let name = tbl
                .get("name")
                .and_then(TomlValue::as_str)
                .unwrap_or("")
                .to_owned();
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            let reason = tbl
                .get("reason")
                .and_then(TomlValue::as_str)
                .unwrap_or("")
                .to_owned();
            let paths = tbl
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            let mode = match tbl.get("edit").and_then(TomlValue::as_str) {
                Some("deny") => String::from("deny"),
                Some("append") => String::from("additive"),
                _ => String::from("immutable"),
            };
            guards.push(GuardConfig {
                name,
                reason,
                paths,
                mode,
            });
        }
    }
    if let Some(doors) = root.get("door").and_then(TomlValue::as_array) {
        for item in doors {
            let Some(tbl) = item.as_table() else {
                continue;
            };
            let raw_name = tbl.get("name").and_then(TomlValue::as_str).unwrap_or("");
            if raw_name.is_empty() {
                continue;
            }
            let name = if seen.contains(raw_name) {
                format!("door-{raw_name}")
            } else {
                raw_name.to_owned()
            };
            seen.insert(name.clone());
            let reason = tbl
                .get("reason")
                .and_then(TomlValue::as_str)
                .unwrap_or("")
                .to_owned();
            let paths = tbl
                .get("paths")
                .and_then(TomlValue::as_string_list)
                .unwrap_or_default();
            guards.push(GuardConfig {
                name,
                reason,
                paths,
                mode: String::from("immutable"),
            });
        }
    }
    Ok(guards)
}

#[allow(clippy::needless_pass_by_value)]
fn io_to_config_err(err: std::io::Error) -> ConfigError {
    ConfigError::Io(err.to_string())
}

fn read_file_text(path: &Path) -> Result<String, ConfigError> {
    fs::read_to_string(path).map_err(io_to_config_err)
}

fn split_bites_by_gate(root: &Path, apply: bool) -> Result<(usize, usize), ConfigError> {
    let bites_path = root.join("quality/bites.toml");
    if !bites_path.is_file() {
        return Ok((0, 0));
    }
    let text = read_file_text(&bites_path)?;
    let parsed = parse_toml(&text).map_err(ConfigError::Parse)?;
    let items = parsed
        .get("bite")
        .and_then(TomlValue::as_array)
        .unwrap_or(&[]);
    let mut by_gate: BTreeMap<String, Vec<&TomlValue>> = BTreeMap::new();
    for item in items {
        let gate = item
            .as_table()
            .and_then(|t| t.get("gate"))
            .and_then(TomlValue::as_str)
            .unwrap_or("misc");
        let safe: String = gate
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let key = if safe.is_empty() {
            String::from("misc")
        } else {
            safe
        };
        by_gate.entry(key).or_default().push(item);
    }
    let files_count = by_gate.len();
    if apply && files_count > 0 {
        let out_dir = root.join("quality/bites.d");
        fs::create_dir_all(&out_dir).map_err(io_to_config_err)?;
        for (gate, entries) in by_gate {
            let mut body = String::new();
            for tbl in entries.iter().filter_map(|e| e.as_table()) {
                body.push_str("[[bite]]\n");
                let mut keys: Vec<&String> = tbl.keys().collect();
                keys.sort();
                for k in keys {
                    body.push_str(&crate::toml::format_toml_key(k));
                    body.push_str(" = ");
                    body.push_str(&crate::toml::format_toml_value(&tbl[k]));
                    body.push('\n');
                }
                body.push('\n');
            }
            fs::write(out_dir.join(format!("{gate}.toml")), body).map_err(io_to_config_err)?;
        }
    }
    Ok((items.len(), files_count))
}

#[allow(clippy::missing_errors_doc)]
pub fn migrate_directory(
    from_dir: &Path,
    apply: bool,
    output: Option<&Path>,
) -> Result<MigrationReport, ConfigError> {
    let binding_path = from_dir.join("docs/process/binding.md");
    let config_path = from_dir.join(crate::config::CONFIG_FILENAME);
    if !binding_path.is_file() && config_path.is_file() {
        let config = RatchetConfig::load(&config_path)?;
        let toml = config.to_toml();
        let (bites_count, bites_split_files) = split_bites_by_gate(from_dir, apply)?;
        let written_path = if apply {
            let dest = output.map_or_else(|| config_path.clone(), Path::to_path_buf);
            fs::write(&dest, &toml).map_err(io_to_config_err)?;
            Some(dest)
        } else {
            None
        };
        return Ok(MigrationReport {
            gates_count: config.gates.len(),
            guards_count: config.guards.len(),
            thresholds_count: config.ceilings.thresholds.len(),
            bites_count,
            bites_split_files,
            config,
            toml,
            written_path,
        });
    }
    let binding = read_file_text(&binding_path)?;
    let just_path = from_dir.join("justfile");
    let (recipes, vars) = if just_path.is_file() {
        let just_text = read_file_text(&just_path)?;
        parse_justfile_recipes(&just_text)
    } else {
        (BTreeMap::new(), BTreeMap::new())
    };
    let project = parse_binding_project(from_dir, &binding);
    let architecture = parse_binding_architecture(&binding);
    let mut gates = parse_binding_gates(&binding, &recipes, &vars);
    let suites = parse_binding_suites(&binding, &gates);
    let formal = parse_binding_formal(&binding);

    let thresholds_path = from_dir.join("quality/thresholds.toml");
    let (ceilings, thresholds_count) = if thresholds_path.is_file() {
        let text = read_file_text(&thresholds_path)?;
        parse_legacy_thresholds(&text, &mut gates)?
    } else {
        (CeilingsConfig::default(), 0)
    };

    let manifest_path = from_dir.join("guards/manifest.toml");
    let guards = if manifest_path.is_file() {
        let text = read_file_text(&manifest_path)?;
        parse_legacy_guards(&text)?
    } else {
        Vec::new()
    };

    let (bites_count, bites_split_files) = split_bites_by_gate(from_dir, apply)?;

    let config = RatchetConfig {
        project,
        architecture,
        gates,
        ceilings,
        guards,
        suites,
        formal,
        ci: crate::config::CiConfig::default(),
        opt_ins: BTreeMap::new(),
        companions: BTreeMap::new(),
        review_attestation: crate::config::ReviewAttestationConfig::default(),
    };
    config.validate().map_err(ConfigError::Validation)?;
    let toml = config.to_toml();
    let _reparsed = RatchetConfig::parse(&toml)?;

    let written_path = if apply {
        let dest = output.map_or_else(
            || from_dir.join(crate::config::CONFIG_FILENAME),
            Path::to_path_buf,
        );
        fs::write(&dest, &toml).map_err(io_to_config_err)?;
        Some(dest)
    } else {
        None
    };

    Ok(MigrationReport {
        gates_count: config.gates.len(),
        guards_count: config.guards.len(),
        thresholds_count,
        bites_count,
        bites_split_files,
        config,
        toml,
        written_path,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::migrate_directory;
    use crate::config::RatchetConfig;

    fn temp_fixture(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "ratchet-migrate-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn write_morpheus_fixture(root: &Path) {
        let _ = fs::create_dir_all(root.join("docs/process"));
        let _ = fs::create_dir_all(root.join("quality"));
        let _ = fs::create_dir_all(root.join("guards"));
        let _ = fs::write(
            root.join("docs/process/binding.md"),
            r"# Binding

## Runner

- Ratchet plugin: 0.28.1 at 0123456789abcdef0123456789abcdef01234567 tree 0123456789abcdef0123456789abcdef01234567

## Forge

- Default branch: `main`
- Merge: owner-only

## Architecture

| Part | Path | May depend on |
| --- | --- | --- |
| domain | `src/domain/**` | nothing |
| api | `src/api/**`, `web/**` | domain |

## Gates

- Application types: `service`, `web-ui`, `cli`
- Life events: deployed

| Question | Tool | Tier | Threshold source | Entry point |
| --- | --- | --- | --- | --- |
| lint | linter | 0 | config | `just lint` |
| tests | runner | 1 | thresholds | `just test` |
| deep | fuzzer | 2 | config | `just fuzz` |
| weekly drill | drill | weekly | config | `just restore-drill` |
| skipped | none: not a library | 1 | | `just doctests` |
| deferred | later: code:outbound-call | 1 | | `just faults` |

## What each gate reads

- lint: `config/lint.toml`
- test: tests/config.toml

## Formal verification

- Model: `formal/state.spec`
- Mirrors: `src/domain/**`

### Suites

| Suite | Gate | Files | Run files |
| --- | --- | --- | --- |
| unit | `just test` | `tests/unit/**` | `just test-unit` |
| none: no e2e | `just e2e` | | |

## Speed

- Shards: 4
",
        );
        let _ = fs::write(
            root.join("justfile"),
            r#"# recipes
tier1_sharded := "test"

lint:
    @echo lint-ok

test:
    echo test-ok

fuzz:
    echo {{VAR}}
"#,
        );
        let _ = fs::write(
            root.join("quality/thresholds.toml"),
            r"[ceilings.seconds]
tier0 = 30
tier1 = 120
tier2 = 600
lint = 15
test = 90

[ceilings.change]
decision_points = 120
architecture_parts = 5

[ceilings.extra]
clones = 0

[coverage]
core = 100.0
web = 88.5
",
        );
        let _ = fs::write(
            root.join("guards/manifest.toml"),
            r#"[[group]]
name = "harness"
reason = "Protects harness"
edit = "deny"
paths = [".claude/**"]

[[group]]
name = "records"
reason = "Append only"
edit = "append"
paths = ["docs/adr/**", "GLOSSARY.md"]

[[group]]
name = "ratchets"
reason = "Thresholds"
paths = ["quality/**"]

[[door]]
name = "one-way"
reason = "Migrations"
paths = ["migrations/**"]

[[door]]
name = "ratchets"
reason = "Door collision test"
paths = ["schema/**"]
"#,
        );
        let _ = fs::write(
            root.join("quality/bites.toml"),
            r#"[[bite]]
gate = "lint"
name = "planted-lint"
expect = "lint-fail"
write = { path = "src/bad.txt", content = "bad" }
"#,
        );
    }

    #[test]
    fn migrates_multi_stack_morpheus_fixture_preserving_everything() {
        let dir = temp_fixture("morpheus");
        write_morpheus_fixture(&dir);

        let dry = migrate_directory(&dir, false, None);
        assert!(dry.is_ok());
        assert!(dry.ok().and_then(|r| r.written_path).is_none());
        assert!(!dir.join("ratchet.toml").exists());

        let applied = migrate_directory(&dir, true, None);
        assert!(applied.is_ok());
        let rep_summary = applied.ok().map(|r| (r.written_path, r.bites_count));
        assert_eq!(rep_summary, Some((Some(dir.join("ratchet.toml")), 1)));
        assert!(dir.join("ratchet.toml").is_file());
        assert!(dir.join("docs/process/binding.md").is_file());
        assert!(dir.join("quality/bites.toml").is_file());

        let loaded = RatchetConfig::load(&dir.join("ratchet.toml"));
        assert!(loaded.is_ok());
        let cfg = loaded.unwrap_or_default();
        assert_eq!(cfg.project.ratchet_version, "0.28.1");
        assert_eq!(cfg.project.lifecycle, "deployed");
        assert_eq!(cfg.project.merge, "owner");
        assert_eq!(
            cfg.project.application_types,
            vec!["service", "web-ui", "cli"]
        );
        assert_eq!(cfg.architecture.parts.len(), 2);
        assert_eq!(cfg.architecture.parts[1].depends_on, vec!["domain"]);
        assert_eq!(cfg.gates.len(), 4);
        assert_eq!(cfg.gates[0].command, "echo lint-ok");
        assert_eq!(cfg.gates[0].timeout_seconds, Some(15));
        assert_eq!(cfg.gates[0].paths, vec!["config/lint.toml"]);
        assert_eq!(cfg.gates[1].shards, Some(4));
        assert_eq!(cfg.gates[1].paths, vec!["tests/config.toml"]);
        assert_eq!(cfg.gates[2].command, "just fuzz");
        assert_eq!(cfg.gates[3].tier, "off-ci");
        assert_eq!(cfg.ceilings.tier0_seconds, Some(30.0));
        assert_eq!(cfg.ceilings.tier1_seconds, Some(120.0));
        assert_eq!(cfg.ceilings.tier2_seconds, Some(600.0));
        assert_eq!(cfg.ceilings.decision_points, Some(120));
        assert_eq!(cfg.ceilings.architecture_parts, Some(5));
        assert_eq!(cfg.ceilings.thresholds.get("coverage.core"), Some(&100.0));
        assert_eq!(cfg.ceilings.thresholds.get("coverage.web"), Some(&88.5));
        assert_eq!(
            cfg.ceilings.thresholds.get("ceilings.extra.clones"),
            Some(&0.0)
        );
        assert_eq!(cfg.guards.len(), 5);
        assert_eq!(cfg.guards[0].mode, "deny");
        assert_eq!(cfg.guards[1].mode, "additive");
        assert_eq!(cfg.guards[2].mode, "immutable");
        assert_eq!(cfg.guards[4].name, "door-ratchets");
        assert_eq!(cfg.suites.len(), 1);
        assert_eq!(cfg.formal.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_minimal_repo_and_reports_missing_binding() {
        let dir = temp_fixture("minimal");
        assert!(migrate_directory(&dir, false, None).is_err());

        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| ok | tool | 0 | | `echo ok` |\n",
        );
        let custom_out = dir.join("custom.toml");
        let rep = migrate_directory(&dir, true, Some(&custom_out));
        assert!(rep.is_ok());
        assert!(custom_out.is_file());

        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::create_dir_all(dir.join("guards"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n- Ratchet plugin: <X.Y.Z>\n- Default branch: none\n- Application types: <placeholder>\n\n## Architecture\n\n| Part | Path | May depend on |\n| not-sep | a | b |\n| --- | --- | --- |\n| bad |\n| <placeholder> | `a` | nothing |\n| ok | `` `unclosed | nothing |\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- |\n| short |\n| dup1 | t | 0 | | just ok |\n| dup2 | t | 0 | | `just ok` |\n\n## What each gate reads\n\n- no-colon\n- empty:\n- ok: `a`\n\n### Suites\n\n| Suite | Gate | Files | Run files |\n| --- | --- | --- |\n| short |\n| plain | just ok | `tests/**` | plain-run |\n",
        );
        let _ = fs::write(
            dir.join("justfile"),
            "    indented_without_recipe\nplain_line_without_colon\nempty_recipe:\n    @\n[attr]:\n    echo skip\nok:\n    echo ok\n",
        );
        let _ = fs::write(
            dir.join("quality/thresholds.toml"),
            "[ceilings.seconds]\nok = \"not-a-num\"\nneg = -1.0\n[ceilings.change]\nother = 1\n[other]\nflag = true\n",
        );
        let _ = fs::write(
            dir.join("guards/manifest.toml"),
            "group = [1, { name = \"\" }, { name = \"g\", paths = [\"a\"] }]\ndoor = [1, { name = \"\" }]\n",
        );
        assert!(migrate_directory(&dir, false, None).is_err());

        let _ = fs::write(
            dir.join("quality/thresholds.toml"),
            "[ceilings]\nother_sec = 1\n[other]\nflag = true\n",
        );
        let _ = fs::write(dir.join("guards/manifest.toml"), "other = 1\n");
        let edge = migrate_directory(&dir, false, None);
        assert!(edge.is_ok());

        let _ = fs::write(
            dir.join("quality/thresholds.toml"),
            "[coverage]\na = 100.0\n",
        );
        assert!(migrate_directory(&dir, false, None).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn derives_project_name_from_origin_remote_and_infers_application_types() {
        assert_eq!(
            super::repo_name_from_remote_url("https://github.com/org/my-service.git\n"),
            Some(String::from("my-service"))
        );
        assert_eq!(
            super::repo_name_from_remote_url("git@github.com:org/cool-cli.git"),
            Some(String::from("cool-cli"))
        );
        assert_eq!(
            super::repo_name_from_remote_url("https://github.com/org/plain-repo/"),
            Some(String::from("plain-repo"))
        );
        assert_eq!(super::repo_name_from_remote_url("   "), None);

        let dir = temp_fixture("origin-infer");
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-q", "-b", "main"])
            .status();
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args([
                "remote",
                "add",
                "origin",
                "git@github.com:org/derived-name.git",
            ])
            .status();
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n- Application types: service, cli\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| ok | tool | 0 | | `echo ok` |\n",
        );
        let rep = migrate_directory(&dir, false, None).ok();
        assert_eq!(
            rep.as_ref().map(|r| r.config.project.name.as_str()),
            Some("derived-name")
        );
        assert_eq!(
            rep.as_ref()
                .map(|r| r.config.project.application_types.clone()),
            Some(vec![String::from("service"), String::from("cli")])
        );

        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| ok | tool | 0 | | `echo ok` |\n",
        );
        let _ = fs::write(dir.join("Dockerfile"), "FROM scratch\n");
        let _ = fs::write(dir.join("vite.config.ts"), "export default {};\n");
        let _ = fs::create_dir_all(dir.join("src"));
        let _ = fs::write(dir.join("src/main.rs"), "fn main() {}\n");
        let _ = fs::write(dir.join("src/lib.rs"), "pub fn lib() {}\n");
        let inferred = migrate_directory(&dir, false, None).ok();
        assert_eq!(
            inferred
                .as_ref()
                .map(|r| r.config.project.application_types.clone()),
            Some(vec![
                String::from("service"),
                String::from("web-ui"),
                String::from("cli"),
                String::from("library"),
            ])
        );

        let py_dir = temp_fixture("py-lib");
        let _ = fs::create_dir_all(py_dir.join("docs/process"));
        let _ = fs::write(
            py_dir.join("docs/process/binding.md"),
            "# Binding\n\n## Gates\n\n| Question | Tool | Tier | Threshold source | Entry point |\n| --- | --- | --- | --- | --- |\n| ok | tool | 0 | | `echo ok` |\n",
        );
        let _ = fs::write(py_dir.join("pyproject.toml"), "[project]\nname = \"lib\"\n");
        let py_rep = migrate_directory(&py_dir, false, None).ok();
        assert_eq!(
            py_rep
                .as_ref()
                .map(|r| r.config.project.application_types.clone()),
            Some(vec![String::from("library")])
        );

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&py_dir);
    }

    #[test]
    fn wraps_shebang_heredoc_continuation_and_multiline_control_flow_recipes_with_just() {
        let dir = temp_fixture("just-wrap");
        let _ = fs::create_dir_all(dir.join("docs/process"));
        let _ = fs::write(
            dir.join("docs/process/binding.md"),
            concat!(
                "# Binding\n\n## Gates\n\n",
                "| Question | Tool | Tier | Threshold source | Entry point |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| shebang | bash | 0 | config | `just check-shebang` |\n",
                "| heredoc | python | 0 | config | `just check-heredoc` |\n",
                "| cont | tool | 0 | config | `just check-cont` |\n",
                "| branch | bash | 1 | config | `just check-if` |\n",
                "| loop | bash | 1 | config | `just check-for` |\n",
                "| comments | tool | 0 | config | `just check-comments` |\n",
                "| comment-only | tool | 0 | config | `just check-only-comment` |\n",
            ),
        );
        let _ = fs::write(
            dir.join("justfile"),
            concat!(
                "check-shebang:\n",
                "    #!/usr/bin/env bash\n",
                "    set -euo pipefail\n",
                "    echo ok\n\n",
                "check-heredoc:\n",
                "    python3 - <<'PY'\n",
                "    print('ok')\n",
                "    PY\n\n",
                "check-cont:\n",
                "    cargo test \\\n",
                "        --workspace\n\n",
                "check-if:\n",
                "    if [ -f Cargo.toml ]; then\n",
                "        echo ok\n",
                "    fi\n\n",
                "check-for:\n",
                "    for x in a b; do\n",
                "        echo \"$x\"\n",
                "    done\n\n",
                "check-comments:\n",
                "    # explain step 1\n",
                "    @echo step1\n",
                "    # explain step 2\n",
                "    echo step2\n\n",
                "check-only-comment:\n",
                "    # nothing runnable here\n",
            ),
        );
        let rep = migrate_directory(&dir, false, None);
        assert!(rep.is_ok(), "{rep:?}");
        let gates = rep.map_or_default(|r| r.config.gates);
        let by_name: std::collections::BTreeMap<String, String> =
            gates.into_iter().map(|g| (g.name, g.command)).collect();
        for (name, cmd) in &by_name {
            assert!(
                !cmd.trim_start().starts_with('#'),
                "gate {name} emitted comment command: {cmd}"
            );
        }
        assert_eq!(
            by_name.get("check-shebang").map(String::as_str),
            Some("just check-shebang")
        );
        assert_eq!(
            by_name.get("check-heredoc").map(String::as_str),
            Some("just check-heredoc")
        );
        assert_eq!(
            by_name.get("check-cont").map(String::as_str),
            Some("just check-cont")
        );
        assert_eq!(
            by_name.get("check-if").map(String::as_str),
            Some("just check-if")
        );
        assert_eq!(
            by_name.get("check-for").map(String::as_str),
            Some("just check-for")
        );
        assert_eq!(
            by_name.get("check-comments").map(String::as_str),
            Some("echo step1 && echo step2")
        );
        assert_eq!(
            by_name.get("check-only-comment").map(String::as_str),
            Some("just check-only-comment")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn splits_bites_by_gate_and_migrates_idempotently_without_binding() {
        let dir = temp_fixture("idempotent-split");
        write_morpheus_fixture(&dir);
        let _ = fs::write(
            dir.join("quality/bites.toml"),
            "[[bite]]\ngate = \"lint\"\nname = \"bad-lint\"\nexpect = \"err\"\n\n[[bite]]\ngate = \"unit/core\"\nname = \"bad-test\"\nexpect = \"fail\"\n\n[[bite]]\ngate = \"\"\nname = \"empty-gate\"\nexpect = \"err\"\n",
        );
        let first = migrate_directory(&dir, true, None);
        assert!(first.as_ref().is_ok_and(|r| {
            r.bites_count == 3 && r.bites_split_files == 3 && dir.join("ratchet.toml").is_file()
        }));
        let lint_frag = dir.join("quality/bites.d/lint.toml");
        let unit_frag = dir.join("quality/bites.d/unit-core.toml");
        assert!(lint_frag.is_file());
        assert!(unit_frag.is_file());
        let first_toml = fs::read_to_string(dir.join("ratchet.toml")).unwrap_or_default();
        let first_lint = fs::read_to_string(&lint_frag).unwrap_or_default();

        let _ = fs::remove_file(dir.join("docs/process/binding.md"));
        let _ = fs::remove_file(dir.join("guards/manifest.toml"));
        let _ = fs::remove_file(dir.join("quality/thresholds.toml"));
        let second = migrate_directory(&dir, true, None);
        assert!(second.as_ref().is_ok_and(|r| r.toml == first_toml));
        assert_eq!(
            fs::read_to_string(&lint_frag).unwrap_or_default(),
            first_lint
        );

        let dry = migrate_directory(&dir, false, None);
        assert!(dry.as_ref().is_ok_and(|r| r.written_path.is_none()));

        let rendered = crate::render::run_render(&dir, true);
        assert!(rendered.as_ref().is_ok_and(|r| r.passed));
        let checked = crate::render::run_render(&dir, false);
        assert!(checked.as_ref().is_ok_and(|r| r.passed));

        let _ = fs::remove_dir_all(&dir);
    }
}
