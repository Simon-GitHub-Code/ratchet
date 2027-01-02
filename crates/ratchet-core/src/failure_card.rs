use std::fmt::Write as _;

const MAX_CAUSE_CHARS: usize = 140;
const EXTS: [&str; 10] = [
    ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".toml", ".sh", ".md",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureCard {
    pub gate: String,
    pub location: String,
    pub rule: String,
    pub cause: String,
    pub rerun: String,
}

impl FailureCard {
    #[must_use]
    pub fn format_5_lines(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "  gate: {}", self.gate);
        let _ = writeln!(out, "  location: {}", self.location);
        let _ = writeln!(out, "  rule: {}", self.rule);
        let _ = writeln!(out, "  cause: {}", self.cause);
        let _ = writeln!(out, "  rerun: {}", self.rerun);
        out
    }
}

fn find_location(text: &str) -> Option<String> {
    for raw in text.split_whitespace() {
        let tok = raw
            .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';'))
            .trim_end_matches(':');
        let parts: Vec<&str> = tok.split(':').collect();
        if parts.len() >= 2
            && EXTS.iter().any(|ext| parts[0].ends_with(ext))
            && !parts[1].is_empty()
            && parts[1].bytes().all(|b| b.is_ascii_digit())
        {
            return Some(format!("{}:{}", parts[0], parts[1]));
        }
    }
    None
}

fn find_rule(text: &str) -> Option<String> {
    for raw in text.split_whitespace() {
        let tok = raw
            .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | ',' | ';'))
            .trim_end_matches(':');
        if tok.starts_with("clippy::") {
            return Some(tok.to_owned());
        }
        if tok.starts_with("[ratchet:") && tok.ends_with(']') {
            return Some(tok.to_owned());
        }
        if let Some(code) = tok.strip_prefix("error[").and_then(|s| s.strip_suffix(']')) {
            return Some(code.to_owned());
        }
        if let Some(rest) = tok.strip_prefix("TS")
            && rest.len() == 4
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(tok.to_owned());
        }
    }
    None
}

fn clip_cause(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= MAX_CAUSE_CHARS {
        return trimmed.to_owned();
    }
    let mut clipped: String = trimmed.chars().take(MAX_CAUSE_CHARS - 3).collect();
    clipped.push_str("...");
    clipped
}

fn find_cause(stderr: &str, stdout: &str) -> String {
    let combined = [stderr, stdout];
    for stream in combined {
        if let Some(line) = stream
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("-->"))
        {
            return clip_cause(line);
        }
    }
    String::from("gate exited non-zero without diagnostic output")
}

#[must_use]
pub fn extract_failure_card(gate: &str, _command: &str, stdout: &str, stderr: &str) -> FailureCard {
    let combined = format!("{stderr}\n{stdout}");
    FailureCard {
        gate: gate.to_owned(),
        location: find_location(&combined).unwrap_or_else(|| String::from("(none)")),
        rule: find_rule(&combined).unwrap_or_else(|| String::from("exit-nonzero")),
        cause: find_cause(stderr, stdout),
        rerun: format!("ratchet check --gate {gate}"),
    }
}

#[cfg(test)]
mod tests {
    use super::extract_failure_card;

    #[test]
    fn extracts_compact_five_line_failure_cards() {
        let card = extract_failure_card(
            "lint",
            "cargo clippy",
            "",
            "error[E0308]: mismatched types\n  --> crates/a/src/lib.rs:42:5\n  clippy::unwrap_used\n",
        );
        assert_eq!(card.gate, "lint");
        assert_eq!(card.location, "crates/a/src/lib.rs:42");
        assert_eq!(card.rule, "E0308");
        assert_eq!(card.rerun, "ratchet check --gate lint");
        let text = card.format_5_lines();
        assert_eq!(text.lines().count(), 5);
        assert!(text.contains("gate: lint"));
        assert!(text.contains("location: crates/a/src/lib.rs:42"));

        let clippy = extract_failure_card("c", "cmd", "clippy::pedantic boom", "");
        assert_eq!(clippy.rule, "clippy::pedantic");

        let ts = extract_failure_card("t", "tsc", "", "src/app.ts:9 TS2322 bad type");
        assert_eq!(ts.rule, "TS2322");

        let r = extract_failure_card("g", "cmd", "", "[ratchet:waivers] expired");
        assert_eq!(r.rule, "[ratchet:waivers]");

        let empty = extract_failure_card("empty", "false", "", "");
        assert_eq!(empty.location, "(none)");
        assert_eq!(empty.rule, "exit-nonzero");
        assert!(empty.cause.contains("without diagnostic output"));

        let long_err = "x".repeat(200);
        let clipped = extract_failure_card("long", "false", "", &long_err);
        assert!(clipped.cause.ends_with("..."));
        assert_eq!(clipped.cause.chars().count(), 140);
    }
}
