use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::gates::BUILTIN_GATES;
use crate::json::JsonValue;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainEntry {
    pub kind: String,
    pub id: String,
    pub summary: String,
    pub guidance: String,
    pub example: String,
}

impl ExplainEntry {
    #[must_use]
    pub fn to_json(&self) -> String {
        JsonValue::Object(vec![
            (String::from("kind"), JsonValue::Str(self.kind.clone())),
            (String::from("id"), JsonValue::Str(self.id.clone())),
            (
                String::from("summary"),
                JsonValue::Str(self.summary.clone()),
            ),
            (
                String::from("guidance"),
                JsonValue::Str(self.guidance.clone()),
            ),
            (
                String::from("example"),
                JsonValue::Str(self.example.clone()),
            ),
        ])
        .to_json()
    }

    #[must_use]
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "{} ({})", self.id, self.kind);
        let _ = writeln!(out, "summary: {}", self.summary);
        let _ = writeln!(out, "guidance: {}", self.guidance);
        let _ = writeln!(out, "example: {}", self.example);
        out
    }
}

const CONCEPTS: [(&str, &str, &str, &str); 15] = [
    (
        "tiers",
        "Deterministic gates run in fail-fast phases: Tier 0 (static/shape), Tier 1 (tests/proofs), Tier 2 (deep/mutation/formal).",
        "Fix Tier 0 failures before spending time on Tier 1 or Tier 2. Put heavy sharded gates in CI.",
        "ratchet check --tier 0",
    ),
    (
        "ratchet",
        "Quality floors only rise and complexity ceilings only fall.",
        "Record deliberate relaxations in an ADR with `Relaxes: <key> from <old> to <new>` rather than editing thresholds silently.",
        "ratchet gate ratchet-lowered",
    ),
    (
        "dispute",
        "A written record under docs/disputes/NNNN-<slug>.md filed when a gate or guard blocks legitimate work.",
        "Stop and write a dispute rather than working around a guard or loosening a threshold.",
        "ratchet dispute --new <slug> --reason \"...\"",
    ),
    (
        "waivers",
        "Time-bounded inline exceptions matching `ratchet:waive <rule> expires: YYYY-MM-DD (#N) -- <reason>` (max 30 days).",
        "Always link an issue number and keep expiry within 30 days; expired or unlinked waivers fail Tier 0.",
        "ratchet gate waivers",
    ),
    (
        "shadow_mode",
        "Brownfield adoption mode enabled by `opt_ins.shadow_mode = true` in ratchet.toml.",
        "Logs guard denials as shadow-warn and downgrades red checks to warnings without blocking work.",
        "ratchet shadow-report",
    ),
    (
        "restack",
        "Safe rebase helper for stacked non-default feature branches with explicit lease verification.",
        "Refuses detached HEAD, default branches, dirty trees, unrelated histories, and already-merged branches.",
        "ratchet restack --onto origin/main --push",
    ),
    (
        "bites",
        "Planted-fault proofs in quality/bites.toml proving each gate turns red on a real defect.",
        "Run targeted proofs locally with --only/--gate and let CI shard the full suite.",
        "ratchet bite --self",
    ),
    (
        "guards",
        "PreToolUse/PostToolUse/Stop/SessionStart/SubagentStart hook protections enforced by the compiled ratchet binary.",
        "Tightening edits on thresholds/mutation-register/bites auto-allow on feature branches with an audit event.",
        "ratchet explain force-push",
    ),
    (
        "pipeline",
        "Risk-tiered feature pipeline selecting fast or full lane based on paths, architecture breadth, and risk flags.",
        "Guarded, formal, schema, domain, UI, and multi-part changes always run the full Spec/Critic/Review lane.",
        "ratchet route --summary",
    ),
    (
        "conjecture",
        "Every change states a falsifiable hypothesis with a refutation criterion and rejected alternative.",
        "Run real checks against the real artifact to attempt refutation before merging.",
        "ratchet audit",
    ),
    (
        "stance",
        "Critical-rationalist operating stance: green means unrefuted so far, never proven infallible.",
        "Report exact commands and outputs; treat every denied edit or wrong gate as a dispute.",
        "ratchet status",
    ),
    (
        "change-size",
        "Complexity-first change-size check measuring decision points, cognitive delta, Halstead bugs delta, and parts touched.",
        "Net-negative refactors are exempt; changes past deployed ceilings route to owner merge.",
        "ratchet gate change-size",
    ),
    (
        "holdout",
        "Write-locked blind spec-first holdout tests listed in .ratchet/holdout-lock.json.",
        "Fix implementation code to satisfy holdouts; file a dispute if the spec itself is wrong.",
        "ratchet status",
    ),
    (
        "attestation",
        "Out-of-band signed review attestation verifying independent review outside the coding session.",
        "Leave attestation keys and signatures untouched; only the reviewer signs them.",
        "ratchet attest verify --help",
    ),
    (
        "verdict-cache",
        "External content-addressed pass-only verdict cache shared across ratchetd and CI.",
        "Only passing runs populate the cache; use --verdict-shadow to detect poisoned entries.",
        "ratchet cache prune --dry-run",
    ),
];

fn first_summary_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or("no summary")
        .to_owned()
}

fn find_dispute(topic: &str, root: &Path) -> Option<ExplainEntry> {
    let dir = root.join("docs/disputes");
    let entries = fs::read_dir(dir).ok()?;
    let needle = topic.strip_prefix("dispute:").unwrap_or(topic);
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    paths.sort();
    for path in paths {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let matches = stem == needle
            || (needle.len() == 4
                && needle.bytes().all(|b| b.is_ascii_digit())
                && stem.starts_with(needle));
        if matches {
            let text = fs::read_to_string(&path).unwrap_or_default();
            return Some(ExplainEntry {
                kind: String::from("dispute"),
                id: stem.to_owned(),
                summary: first_summary_line(&text),
                guidance: format!("Inspect docs/disputes/{stem}.md for the full record."),
                example: format!("cat docs/disputes/{stem}.md"),
            });
        }
    }
    None
}

#[must_use]
pub fn explain_topic(topic: &str, root: &Path) -> Option<ExplainEntry> {
    let key = topic.trim();
    if let Some(info) = BUILTIN_GATES.iter().find(|g| g.name == key) {
        return Some(ExplainEntry {
            kind: String::from("gate"),
            id: String::from(info.name),
            summary: String::from(info.summary),
            guidance: String::from(info.usage),
            example: format!("ratchet gate {}", info.name),
        });
    }
    if let Some(&(id, summary, guidance, example)) = CONCEPTS.iter().find(|c| c.0 == key) {
        return Some(ExplainEntry {
            kind: String::from("concept"),
            id: String::from(id),
            summary: String::from(summary),
            guidance: String::from(guidance),
            example: String::from(example),
        });
    }
    find_dispute(key, root)
}

#[must_use]
pub fn list_core_topics() -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(BUILTIN_GATES.len() + CONCEPTS.len());
    for g in BUILTIN_GATES {
        out.push((String::from(g.name), String::from("gate")));
    }
    for (id, _, _, _) in CONCEPTS {
        out.push((String::from(id), String::from("concept")));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{explain_topic, list_core_topics};
    use crate::gates::BUILTIN_GATES;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ratchet-explain-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn explains_all_gates_concepts_and_local_disputes() {
        let dir = temp_dir("topics");
        for gate in BUILTIN_GATES {
            let entry = explain_topic(gate.name, &dir);
            assert!(entry.is_some_and(|e| {
                e.kind == "gate"
                    && !e.summary.is_empty()
                    && e.to_json().contains("\"kind\":\"gate\"")
                    && e.format_text().contains("example:")
            }));
        }
        assert!(explain_topic("tiers", &dir).is_some_and(|e| e.kind == "concept"));
        assert!(explain_topic("waivers", &dir).is_some_and(|e| e.kind == "gate"));
        assert!(explain_topic("tiers", &dir).is_some_and(|e| e.kind == "concept"));
        assert_eq!(explain_topic("nonexistent-topic", &dir), None);
        assert!(list_core_topics().len() >= BUILTIN_GATES.len() + 15);

        let disputes = dir.join("docs/disputes");
        let _ = fs::create_dir_all(&disputes);
        let _ = fs::write(
            disputes.join("0003-stale-survivor.md"),
            "# Dispute 0003\n\nStale survivor cleanup.\n",
        );
        let _ = fs::write(disputes.join("ignore.txt"), "skip");
        assert!(
            explain_topic("dispute:0003", &dir)
                .is_some_and(|e| e.kind == "dispute" && e.summary == "Stale survivor cleanup.")
        );
        assert!(
            explain_topic("0003-stale-survivor", &dir)
                .is_some_and(|e| e.id == "0003-stale-survivor")
        );
        assert_eq!(explain_topic("dispute:9999", &dir), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
