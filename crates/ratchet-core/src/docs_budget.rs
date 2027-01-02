use std::fs;
use std::path::Path;

pub const DOCS_BUDGET_PATH: &str = "quality/docs-budget.tsv";

const CITED_EXTS: [&str; 9] = [
    ".rs", ".py", ".ts", ".js", ".tsx", ".jsx", ".toml", ".sh", ".md",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocsBudgetReport {
    pub passed: bool,
    pub checked: usize,
    pub violations: Vec<String>,
}

fn token_is_file_line_citation(raw: &str) -> bool {
    let token = raw.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';'));
    if token.starts_with("http://") || token.starts_with("https://") || token.starts_with("file://")
    {
        return false;
    }
    let Some((file_part, line_part)) = token.rsplit_once(':') else {
        return false;
    };
    let digits_ok = !line_part.is_empty() && line_part.bytes().all(|b| b.is_ascii_digit());
    digits_ok && CITED_EXTS.iter().any(|ext| file_part.ends_with(ext))
}

fn find_file_line_citations(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        for tok in line.split_whitespace() {
            if token_is_file_line_citation(tok) {
                found.push((idx + 1, tok.to_owned()));
                break;
            }
        }
    }
    found
}

#[must_use]
pub fn check_docs_budget(root: &Path) -> DocsBudgetReport {
    let budget_path = root.join(DOCS_BUDGET_PATH);
    let Ok(raw) = fs::read_to_string(&budget_path) else {
        return DocsBudgetReport {
            passed: true,
            checked: 0,
            violations: Vec::new(),
        };
    };
    let mut violations = Vec::new();
    let mut checked = 0usize;
    for (idx, raw_line) in raw.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || (idx == 0 && line.starts_with("path\t")) {
            continue;
        }
        let cols: Vec<&str> = raw_line.split('\t').collect();
        if cols.len() != 3 {
            violations.push(format!(
                "{DOCS_BUDGET_PATH}:{}: expected 3 TSV columns (path, max_bytes, no_file_line_citations)",
                idx + 1
            ));
            continue;
        }
        let rel = cols[0].trim();
        let Ok(max_bytes) = cols[1].trim().parse::<usize>() else {
            violations.push(format!(
                "{DOCS_BUDGET_PATH}:{}: invalid max_bytes '{}'",
                idx + 1,
                cols[1].trim()
            ));
            continue;
        };
        let forbid_citations = match cols[2].trim() {
            "true" => true,
            "false" => false,
            other => {
                violations.push(format!(
                    "{DOCS_BUDGET_PATH}:{}: invalid no_file_line_citations '{other}'",
                    idx + 1
                ));
                continue;
            }
        };
        checked += 1;
        let full = root.join(rel);
        let Ok(bytes) = fs::read(&full) else {
            violations.push(format!("{rel}: missing doc listed in {DOCS_BUDGET_PATH}"));
            continue;
        };
        if bytes.len() > max_bytes {
            violations.push(format!(
                "{rel}: size {} bytes exceeds budget {max_bytes} bytes",
                bytes.len()
            ));
        }
        violations.extend(
            forbid_citations
                .then(|| find_file_line_citations(&String::from_utf8_lossy(&bytes)))
                .into_iter()
                .flatten()
                .map(|(lineno, cite)| {
                    format!(
                        "{rel}:{lineno}: normative doc contains brittle file:line citation '{cite}'"
                    )
                }),
        );
    }
    DocsBudgetReport {
        passed: violations.is_empty(),
        checked,
        violations,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{DOCS_BUDGET_PATH, check_docs_budget, token_is_file_line_citation};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-docs-budget-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn enforces_byte_budgets_and_rejects_file_line_citations() {
        assert!(token_is_file_line_citation("`crates/a/src/lib.rs:42`"));
        assert!(!token_is_file_line_citation("https://example.com/a.md:10"));
        assert!(!token_is_file_line_citation("plain.txt"));
        assert!(!token_is_file_line_citation("src/lib.rs:abc"));

        let dir = temp_dir("budget");
        assert!(check_docs_budget(&dir).passed);

        let _ = fs::create_dir_all(dir.join("quality"));
        let _ = fs::write(dir.join("AGENTS.md"), "# Agents\nClean.\n");
        let _ = fs::write(
            dir.join("notes.md"),
            "See src/main.rs:12 and https://x.test/a.md:5\n",
        );
        let _ = fs::write(
            dir.join(DOCS_BUDGET_PATH),
            "path\tmax_bytes\tno_file_line_citations\n\nAGENTS.md\t10\ttrue\nnotes.md\t100\ttrue\nmissing.md\t50\tfalse\nbadcol\nnotnum\tabc\ttrue\nbadbool\t10\tmaybe\n",
        );
        let rep = check_docs_budget(&dir);
        assert!(!rep.passed);
        assert_eq!(rep.checked, 3);
        assert!(rep.violations.iter().any(|v| v.contains("exceeds budget")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("brittle file:line citation"))
        );
        assert!(rep.violations.iter().any(|v| v.contains("missing doc")));
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("expected 3 TSV columns"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("invalid max_bytes"))
        );
        assert!(
            rep.violations
                .iter()
                .any(|v| v.contains("invalid no_file_line_citations"))
        );

        let ok_dir = temp_dir("ok");
        let _ = fs::create_dir_all(ok_dir.join("quality"));
        let _ = fs::write(ok_dir.join("AGENTS.md"), "ok\n");
        let _ = fs::write(
            ok_dir.join(DOCS_BUDGET_PATH),
            "path\tmax_bytes\tno_file_line_citations\nAGENTS.md\t8192\ttrue\n",
        );
        let ok_rep = check_docs_budget(&ok_dir);
        assert!(ok_rep.passed);
        assert_eq!(ok_rep.checked, 1);

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&ok_dir);
    }
}
