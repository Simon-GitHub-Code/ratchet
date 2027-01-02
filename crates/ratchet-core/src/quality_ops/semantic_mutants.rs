use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::json::JsonValue;
use crate::runner::CommandExecutor;

use super::json_strings;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MutationProfile {
    Invariant,
    #[default]
    Boundary,
    Full,
}

impl MutationProfile {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "invariant" => Ok(Self::Invariant),
            "boundary" => Ok(Self::Boundary),
            "full" => Ok(Self::Full),
            other => Err(format!(
                "invalid mutation profile '{other}' (expected invariant|boundary|full)"
            )),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Invariant => "invariant",
            Self::Boundary => "boundary",
            Self::Full => "full",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogVerdict {
    Killed,
    Survived,
    Stale,
    Uncompilable,
}

impl CatalogVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "KILLED",
            Self::Survived => "SURVIVED",
            Self::Stale => "STALE",
            Self::Uncompilable => "UNCOMPILABLE",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticMutant {
    pub file: String,
    pub line: usize,
    pub operator: &'static str,
    pub original: String,
    pub replacement: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub id: String,
    pub file: String,
    pub old: String,
    pub new: String,
    pub test_cmd: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogResult {
    pub id: String,
    pub file: String,
    pub verdict: CatalogVerdict,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogReport {
    pub ok: bool,
    pub results: Vec<CatalogResult>,
    pub problems: Vec<String>,
}

impl CatalogReport {
    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        for r in &self.results {
            let _ = writeln!(
                out,
                "[{}] {} ({}) - {}",
                r.verdict.as_str(),
                r.id,
                r.file,
                r.detail
            );
        }
        for p in &self.problems {
            let _ = writeln!(out, "mutants-catalog: problem: {p}");
        }
        let status = if self.ok { "green" } else { "red" };
        let _ = writeln!(
            out,
            "mutants-catalog: {status} ({} entries)",
            self.results.len()
        );
        out
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let rows: Vec<JsonValue> = self
            .results
            .iter()
            .map(|r| {
                JsonValue::Object(vec![
                    (String::from("id"), JsonValue::Str(r.id.clone())),
                    (String::from("file"), JsonValue::Str(r.file.clone())),
                    (
                        String::from("verdict"),
                        JsonValue::Str(String::from(r.verdict.as_str())),
                    ),
                    (String::from("detail"), JsonValue::Str(r.detail.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            (String::from("ok"), JsonValue::Bool(self.ok)),
            (String::from("results"), JsonValue::Array(rows)),
            (String::from("problems"), json_strings(&self.problems)),
        ])
        .to_json()
    }
}

#[must_use]
pub fn is_cosmetic_or_equivalent_mutant(line: &str, original: &str, replacement: &str) -> bool {
    const EQUIV: &[(&str, &str)] = &[("+ 0", "- 0"), ("- 0", "+ 0"), ("* 1", "/ 1")];
    let t = line.trim();
    if original.trim() == replacement.trim() {
        return true;
    }
    if [
        "tracing::",
        "log::",
        "println!(",
        "eprintln!(",
        "console.log(",
        "console.warn(",
        "console.error(",
        "fn fmt(&self",
        "impl Display for",
        "impl fmt::Display for",
        "impl Debug for",
        "label:",
        "placeholder:",
        "aria-label",
        "data-testid",
    ]
    .iter()
    .any(|p| t.contains(p))
    {
        return true;
    }
    EQUIV.contains(&(original.trim(), replacement.trim()))
}

fn try_sql_rls_mutant(file: &str, ln: usize, line: &str) -> Option<SemanticMutant> {
    let upper = line.to_ascii_uppercase();
    for needle in ["AND TENANT_ID =", "WHERE TENANT_ID =", "AND ORG_ID ="] {
        if let Some(idx) = upper.find(needle) {
            let end = line.find(';').unwrap_or(line.len());
            let frag = &line[idx..end];
            return Some(SemanticMutant {
                file: file.to_owned(),
                line: ln,
                operator: "rls-predicate-drop",
                original: frag.to_owned(),
                replacement: String::new(),
            });
        }
    }
    None
}

fn try_authz_mutant(file: &str, ln: usize, line: &str) -> Option<SemanticMutant> {
    let is_authz = [
        "is_admin",
        "can_",
        "authorize",
        "has_permission",
        "isAllowed",
        "hasRole",
    ]
    .iter()
    .any(|k| line.contains(k));
    if !is_authz {
        return None;
    }
    for (orig, repl) in [("if !", "if "), ("if ", "if !")] {
        if line.contains(orig) {
            return Some(SemanticMutant {
                file: file.to_owned(),
                line: ln,
                operator: "authz-invert",
                original: orig.to_owned(),
                replacement: repl.to_owned(),
            });
        }
    }
    None
}

fn try_arith_cmp_mutant(file: &str, ln: usize, line: &str) -> Option<SemanticMutant> {
    for (orig, repl, op) in [
        (" >= ", " > ", "cmp-boundary"),
        (" <= ", " < ", "cmp-boundary"),
        (" > ", " >= ", "cmp-boundary"),
        (" < ", " <= ", "cmp-boundary"),
        (" + ", " - ", "arith-sign"),
        (" - ", " + ", "arith-sign"),
    ] {
        if line.contains(orig) && !is_cosmetic_or_equivalent_mutant(line, orig, repl) {
            return Some(SemanticMutant {
                file: file.to_owned(),
                line: ln,
                operator: op,
                original: orig.to_owned(),
                replacement: repl.to_owned(),
            });
        }
    }
    None
}

#[must_use]
pub fn generate_boundary_mutants(
    rel_path: &str,
    src: &str,
    filter_cosmetic: bool,
) -> Vec<SemanticMutant> {
    let mut out = Vec::new();
    for (idx, line) in src.lines().enumerate() {
        let ln = idx + 1;
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('#') {
            continue;
        }
        if filter_cosmetic && is_cosmetic_or_equivalent_mutant(line, "a", "b") {
            continue;
        }
        if let Some(m) = try_sql_rls_mutant(rel_path, ln, line) {
            out.push(m);
            continue;
        }
        if let Some(m) = try_authz_mutant(rel_path, ln, line) {
            out.push(m);
            continue;
        }
        out.extend(try_arith_cmp_mutant(rel_path, ln, line));
    }
    out
}

#[allow(clippy::missing_errors_doc)]
pub fn parse_mutants_catalog(text: &str) -> Result<Vec<CatalogEntry>, String> {
    let mut entries = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let t = raw.trim();
        if t.is_empty() || t.starts_with('#') || (idx == 0 && t.starts_with("id\t")) {
            continue;
        }
        let cols: Vec<&str> = raw.split('\t').collect();
        if cols.len() < 5 {
            return Err(format!(
                "mutants.tsv line {}: expected 5 tab-separated columns (id, file, old, new, test_cmd)",
                idx + 1
            ));
        }
        entries.push(CatalogEntry {
            id: cols[0].trim().to_owned(),
            file: cols[1].trim().to_owned(),
            old: cols[2].to_owned(),
            new: cols[3].to_owned(),
            test_cmd: cols[4].trim().to_owned(),
        });
    }
    Ok(entries)
}

#[allow(clippy::too_many_arguments)]
fn execute_mutant_entry(
    root: &Path,
    id: String,
    file: String,
    old: &str,
    new: &str,
    test_cmd: &str,
    build_cmd: Option<&str>,
    executor: &dyn CommandExecutor,
) -> CatalogResult {
    let target = root.join(&file);
    let Ok(orig) = fs::read_to_string(&target) else {
        return CatalogResult {
            id,
            file,
            verdict: CatalogVerdict::Stale,
            detail: String::from("target file missing"),
        };
    };
    let matches = orig.matches(old).count();
    if old.is_empty() || matches != 1 {
        return CatalogResult {
            id,
            file,
            verdict: CatalogVerdict::Stale,
            detail: format!("expected 1 match for anchor, found {matches}"),
        };
    }
    let mutated = orig.replacen(old, new, 1);
    let _ = fs::write(&target, &mutated);
    let (verdict, detail) = if let Some(bcmd) = build_cmd
        && executor.run_shell(bcmd, root).exit_code != 0
    {
        (CatalogVerdict::Uncompilable, String::from("build failed"))
    } else {
        let res = executor.run_shell(test_cmd, root);
        if res.exit_code == 0 {
            (
                CatalogVerdict::Survived,
                String::from("test passed on mutant"),
            )
        } else {
            (
                CatalogVerdict::Killed,
                format!("test failed with exit {}", res.exit_code),
            )
        }
    };
    let _ = fs::write(&target, &orig);
    CatalogResult {
        id,
        file,
        verdict,
        detail,
    }
}

#[must_use]
pub fn run_mutants_catalog(
    root: &Path,
    catalog_path: &Path,
    build_cmd: Option<&str>,
    executor: &dyn CommandExecutor,
) -> CatalogReport {
    let resolved = if catalog_path.is_absolute() {
        catalog_path.to_path_buf()
    } else {
        root.join(catalog_path)
    };
    let text = match fs::read_to_string(&resolved) {
        Ok(t) => t,
        Err(err) => {
            return CatalogReport {
                ok: false,
                results: Vec::new(),
                problems: vec![format!("{}: {err}", catalog_path.display())],
            };
        }
    };
    let entries = match parse_mutants_catalog(&text) {
        Ok(e) => e,
        Err(err) => {
            return CatalogReport {
                ok: false,
                results: Vec::new(),
                problems: vec![err],
            };
        }
    };
    let results: Vec<CatalogResult> = entries
        .into_iter()
        .map(|entry| {
            execute_mutant_entry(
                root,
                entry.id,
                entry.file,
                &entry.old,
                &entry.new,
                &entry.test_cmd,
                build_cmd,
                executor,
            )
        })
        .collect();
    let ok = results.iter().all(|r| r.verdict == CatalogVerdict::Killed);
    CatalogReport {
        ok,
        results,
        problems: Vec::new(),
    }
}

#[must_use]
pub fn plan_ts_hunk_mutants(
    files: &[(String, String)],
    filter_cosmetic: bool,
) -> Vec<SemanticMutant> {
    let mut out = Vec::new();
    for (rel, src) in files {
        if [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts"]
            .iter()
            .any(|ext| rel.ends_with(ext))
        {
            out.extend(generate_boundary_mutants(rel, src, filter_cosmetic));
        }
    }
    out
}

#[must_use]
pub fn run_ts_hunk_mutants(
    root: &Path,
    files: &[(String, String)],
    filter_cosmetic: bool,
    executor: &dyn CommandExecutor,
) -> CatalogReport {
    let planned = plan_ts_hunk_mutants(files, filter_cosmetic);
    let results: Vec<CatalogResult> = planned
        .into_iter()
        .enumerate()
        .map(|(idx, m)| {
            let id = format!("ts-{}-{idx}", m.operator);
            let test_cmd = format!("vitest run --related {}", m.file);
            execute_mutant_entry(
                root,
                id,
                m.file,
                &m.original,
                &m.replacement,
                &test_cmd,
                None,
                executor,
            )
        })
        .collect();
    let ok = results.iter().all(|r| r.verdict == CatalogVerdict::Killed);
    CatalogReport {
        ok,
        results,
        problems: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::runner::{CommandOutput, SystemExecutor};

    static SM_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = SM_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("ratchet-sm-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    struct MapExec;
    impl CommandExecutor for MapExec {
        fn run_shell(&self, cmd: &str, _cwd: &Path) -> CommandOutput {
            let exit_code = i32::from(cmd.contains("fail-build") || cmd.contains("kill-test"));
            CommandOutput {
                exit_code,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
        fn run_program(&self, _p: &str, _a: &[&str], _c: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
    }

    struct KillAllExec;
    impl CommandExecutor for KillAllExec {
        fn run_shell(&self, _cmd: &str, _cwd: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
        fn run_program(&self, _p: &str, _a: &[&str], _c: &Path) -> CommandOutput {
            CommandOutput {
                exit_code: 1,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: 1,
            }
        }
    }

    #[test]
    fn semantic_mutants_target_rls_authz_arith_and_filter_cosmetic() {
        assert_eq!(
            MutationProfile::parse("invariant"),
            Ok(MutationProfile::Invariant)
        );
        assert_eq!(
            MutationProfile::parse("boundary"),
            Ok(MutationProfile::Boundary)
        );
        assert_eq!(MutationProfile::parse("full"), Ok(MutationProfile::Full));
        assert!(MutationProfile::parse("bogus").is_err());
        assert_eq!(MutationProfile::Invariant.as_str(), "invariant");
        assert_eq!(MutationProfile::Boundary.as_str(), "boundary");
        assert_eq!(MutationProfile::Full.as_str(), "full");

        assert!(is_cosmetic_or_equivalent_mutant(
            "println!(\"x\")",
            "x",
            "x"
        ));
        assert!(is_cosmetic_or_equivalent_mutant(
            "let y = x + 0;",
            "+ 0",
            "- 0"
        ));
        assert!(is_cosmetic_or_equivalent_mutant(
            "let y = x - 0;",
            "- 0",
            "+ 0"
        ));
        assert!(is_cosmetic_or_equivalent_mutant(
            "let y = x * 1;",
            "* 1",
            "/ 1"
        ));
        assert!(is_cosmetic_or_equivalent_mutant(
            "tracing::info!(\"a + b\");",
            " + ",
            " - "
        ));
        assert!(is_cosmetic_or_equivalent_mutant("label: 'Save'", "a", "b"));
        assert!(!is_cosmetic_or_equivalent_mutant(
            "let z = a + b;",
            " + ",
            " - "
        ));

        let src = "\
// comment ignored\n\
tracing::info!(\"a + b\");\n\
let sql = \"SELECT * FROM rows WHERE tenant_id = $1;\";\n\
if is_admin(user) { allow(); }\n\
let total = price + tax;\n";
        let ms = generate_boundary_mutants("src/auth.rs", src, true);
        assert!(ms.iter().any(|m| m.operator == "rls-predicate-drop"));
        assert!(ms.iter().any(|m| m.operator == "authz-invert"));
        assert!(ms.iter().any(|m| m.operator == "arith-sign"));
        assert!(!ms.iter().any(|m| m.line == 2));

        let unauth_inv =
            generate_boundary_mutants("src/a.rs", "if !can_edit(u) { deny(); }\n", true);
        assert_eq!(unauth_inv[0].original, "if !");
        let no_if = generate_boundary_mutants("src/a.rs", "let x = is_admin(u);\n", true);
        assert_eq!(no_if.len(), 0);
        let ts_ms = plan_ts_hunk_mutants(
            &[
                (String::from("web/a.ts"), String::from("if (a >= b) {}\n")),
                (String::from("README.md"), String::from("a + b\n")),
            ],
            true,
        );
        assert_eq!(ts_ms.len(), 1);
        assert_eq!(ts_ms[0].operator, "cmp-boundary");
    }

    #[test]
    fn mutants_catalog_reports_killed_survived_stale_and_uncompilable() {
        let root = temp_dir("cat");
        let _ = fs::write(root.join("a.rs"), "pub fn f(x: i32) -> i32 { x + 1 }\n");
        let tsv = "\
id\tfile\told\tnew\ttest_cmd\n\
m-kill\ta.rs\tx + 1\tx - 1\tkill-test\n\
m-surv\ta.rs\tx + 1\tx - 1\tsurvive-test\n\
m-stale-miss\ta.rs\tmissing\tother\tkill-test\n\
m-stale-file\tno.rs\tx\ty\tkill-test\n";
        let cat = root.join("quality/mutants.tsv");
        let _ = fs::create_dir_all(cat.parent().unwrap_or(&root));
        let _ = fs::write(&cat, tsv);

        let rep = run_mutants_catalog(&root, &cat, None, &MapExec);
        assert!(!rep.ok);
        assert_eq!(rep.results[0].verdict, CatalogVerdict::Killed);
        assert_eq!(rep.results[1].verdict, CatalogVerdict::Survived);
        assert_eq!(rep.results[2].verdict, CatalogVerdict::Stale);
        assert_eq!(rep.results[3].verdict, CatalogVerdict::Stale);
        assert_eq!(
            fs::read_to_string(root.join("a.rs")).unwrap_or_default(),
            "pub fn f(x: i32) -> i32 { x + 1 }\n"
        );
        assert!(rep.format_text().contains("[KILLED]"));
        assert!(rep.to_json().contains("\"SURVIVED\""));

        let uncomp = run_mutants_catalog(&root, &cat, Some("fail-build"), &MapExec);
        assert_eq!(uncomp.results[0].verdict, CatalogVerdict::Uncompilable);
        assert!(uncomp.format_text().contains("[UNCOMPILABLE]"));

        let rel_ok = run_mutants_catalog(
            &root,
            Path::new("quality/mutants.tsv"),
            Some("ok"),
            &MapExec,
        );
        assert_eq!(rel_ok.results[0].verdict, CatalogVerdict::Killed);

        let ts_src = "console.log('a + b');\nif (is_admin(u)) { ok(); }\n";
        let _ = fs::create_dir_all(root.join("web"));
        let _ = fs::write(root.join("web/auth.ts"), ts_src);
        let ts_kill = run_ts_hunk_mutants(
            &root,
            &[(String::from("web/auth.ts"), ts_src.to_owned())],
            true,
            &KillAllExec,
        );
        assert!(ts_kill.ok);
        assert_eq!(ts_kill.results.len(), 1);
        assert_eq!(ts_kill.results[0].verdict, CatalogVerdict::Killed);
        assert_eq!(
            fs::read_to_string(root.join("web/auth.ts")).unwrap_or_default(),
            ts_src
        );

        let bad_cat = root.join("bad.tsv");
        let _ = fs::write(&bad_cat, "only\ttwo\n");
        assert!(!run_mutants_catalog(&root, &bad_cat, None, &SystemExecutor).ok);
        assert!(!run_mutants_catalog(&root, &root.join("missing.tsv"), None, &SystemExecutor).ok);
        assert!(
            run_mutants_catalog(&root, &bad_cat, None, &SystemExecutor)
                .format_text()
                .contains("problem:")
        );
        assert!(
            CatalogReport {
                ok: true,
                results: Vec::new(),
                problems: Vec::new(),
            }
            .format_text()
            .contains("green")
        );
        assert_eq!(MapExec.run_program("x", &[], &root).exit_code, 0);
        assert_eq!(KillAllExec.run_program("x", &[], &root).exit_code, 1);
        let _ = fs::remove_dir_all(&root);
    }
}
