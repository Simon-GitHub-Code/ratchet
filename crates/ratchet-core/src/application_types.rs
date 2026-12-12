use std::collections::{BTreeMap, BTreeSet};

use crate::toml::{TomlValue, parse_toml};

pub const CATALOGUE_TOML: &str = include_str!("../../../skills/method/application-types.toml");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrowedQuestion {
    pub name: String,
    pub applies_to: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalogue {
    pub types: Vec<(String, String)>,
    pub narrowed: Vec<NarrowedQuestion>,
    pub architecture: BTreeMap<String, String>,
}

fn parse_section_key_order(text: &str, section_header: &str) -> Vec<String> {
    let mut in_section = false;
    let mut keys = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_section = line == section_header;
            continue;
        }
        if in_section && let Some((lhs, _)) = line.split_once('=') {
            let key = lhs.trim().trim_matches('"').trim_matches('\'');
            if !key.is_empty() {
                keys.push(key.to_owned());
            }
        }
    }
    keys
}

#[must_use]
pub fn parse_catalogue(text: &str) -> Catalogue {
    let Ok(root) = parse_toml(text) else {
        return Catalogue {
            types: Vec::new(),
            narrowed: Vec::new(),
            architecture: BTreeMap::new(),
        };
    };
    let mut types = Vec::new();
    if let Some(TomlValue::Table(type_table)) = root.get("types") {
        let ordered_keys = parse_section_key_order(text, "[types]");
        let mut seen = BTreeSet::new();
        for key in ordered_keys {
            if let Some(meaning) = type_table.get(&key).and_then(TomlValue::as_str) {
                seen.insert(key.clone());
                types.push((key, meaning.to_owned()));
            }
        }
        for (key, val) in type_table {
            if !seen.contains(key)
                && let Some(meaning) = val.as_str()
            {
                types.push((key.clone(), meaning.to_owned()));
            }
        }
    }
    let mut narrowed = Vec::new();
    if let Some(questions) = root.get("question").and_then(TomlValue::as_array) {
        for item in questions {
            let Some(table) = item.as_table() else {
                continue;
            };
            let Some(name) = table.get("name").and_then(TomlValue::as_str) else {
                continue;
            };
            if let Some(applies) = table.get("applies-to").and_then(TomlValue::as_array) {
                let set: BTreeSet<String> = applies
                    .iter()
                    .filter_map(TomlValue::as_str)
                    .map(str::to_owned)
                    .collect();
                narrowed.push(NarrowedQuestion {
                    name: name.to_owned(),
                    applies_to: set,
                });
            }
        }
    }
    let mut architecture = BTreeMap::new();
    if let Some(TomlValue::Table(arch_table)) = root.get("architecture") {
        for (key, val) in arch_table {
            if let Some(meaning) = val.as_str() {
                architecture.insert(key.clone(), meaning.to_owned());
            }
        }
    }
    Catalogue {
        types,
        narrowed,
        architecture,
    }
}

#[must_use]
pub fn load_catalogue() -> Catalogue {
    parse_catalogue(CATALOGUE_TOML)
}

#[must_use]
pub fn article_for(kind: &str) -> String {
    let first = kind.chars().next().unwrap_or(' ');
    let article = if matches!(first, 'a' | 'e' | 'i' | 'o' | 'u') {
        "an"
    } else {
        "a"
    };
    format!("{article} {kind}")
}

impl Catalogue {
    #[must_use]
    pub fn known_type_names(&self) -> Vec<&str> {
        self.types.iter().map(|(k, _)| k.as_str()).collect()
    }

    #[must_use]
    pub fn none_cell(&self, applies_to: &BTreeSet<String>) -> String {
        let labeled: Vec<String> = self
            .types
            .iter()
            .filter(|(kind, _)| applies_to.contains(kind))
            .map(|(kind, _)| article_for(kind))
            .collect();
        match labeled.split_last() {
            None => String::from("none"),
            Some((last, [])) => format!("none: not {last}"),
            Some((last, head)) => format!("none: not {} or {last}", head.join(", ")),
        }
    }

    #[must_use]
    pub fn format_types(&self) -> Vec<String> {
        self.types
            .iter()
            .map(|(kind, meaning)| format!("{kind}: {meaning}"))
            .collect()
    }

    /// Evaluate the requested application types against the catalogue.
    ///
    /// # Errors
    /// Returns the error message if any requested type is unknown.
    pub fn evaluate_types(&self, kinds: &[&str]) -> Result<Vec<String>, String> {
        let known: BTreeSet<&str> = self.types.iter().map(|(k, _)| k.as_str()).collect();
        if let Some(bad) = kinds.iter().find(|k| !known.contains(**k)) {
            return Err(format!(
                "application_types: '{bad}' is not one of {}",
                self.known_type_names().join(", ")
            ));
        }
        if kinds.is_empty() {
            return Ok(self.format_types());
        }
        let chosen: BTreeSet<&str> = kinds.iter().copied().collect();
        let mut lines = Vec::with_capacity(self.narrowed.len());
        for q in &self.narrowed {
            let applies = q.applies_to.iter().any(|k| chosen.contains(k.as_str()));
            if applies {
                lines.push(format!("{}: applies", q.name));
            } else {
                lines.push(format!("{}: {}", q.name, self.none_cell(&q.applies_to)));
            }
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{article_for, load_catalogue, parse_catalogue};

    #[test]
    fn loads_embedded_catalogue_and_evaluates_types() {
        let cat = load_catalogue();
        assert_eq!(
            cat.known_type_names(),
            vec!["service", "web-ui", "app", "cli", "job", "library"]
        );
        assert!(cat.architecture.contains_key("code:listener"));
        assert!(cat.architecture.contains_key("life:deployed"));
        assert_eq!(article_for("app"), "an app");
        assert_eq!(article_for("service"), "a service");

        let listed = cat.evaluate_types(&[]).unwrap_or_default();
        assert_eq!(listed.len(), 6);
        assert!(listed[0].starts_with("service: "));

        let lib = cat.evaluate_types(&["library"]).unwrap_or_default();
        assert!(
            lib.iter()
                .any(|l| l == "contract drift: none: not a service")
        );
        assert!(
            lib.iter()
                .any(|l| l == "load smoke: none: not a service or a job")
        );
        assert!(
            lib.iter()
                .any(|l| l == "accessibility: none: not a web-ui or an app")
        );
        assert!(
            lib.iter()
                .any(|l| l == "deep interface conformance: applies")
        );

        assert!(
            cat.evaluate_types(&["bogus"])
                .is_err_and(|err| err.contains("application_types: 'bogus' is not one of service"))
        );
    }

    #[test]
    fn parses_edge_cases_and_malformed_toml() {
        let bad = parse_catalogue("[types\n");
        assert_eq!(bad.types.len(), 0);
        assert_eq!(bad.none_cell(&BTreeSet::new()), "none");

        let custom = parse_catalogue(
            "# comment\n[types]\n\"\" = \"ignored\"\nbad_type = 123\nbeta = \"b\"\nalpha = \"a\"\n\n[architecture]\n\"code:a\" = \"desc\"\nbad_arch = 123\n\n[other]\nkey = \"v\"\n\n[[question]]\nno_name = 1\n\n[[question]]\nname = \"q1\"\napplies-to = [\"beta\"]\n",
        );
        assert_eq!(custom.known_type_names(), vec!["beta", "alpha", ""]);
        assert_eq!(custom.architecture.len(), 1);
        assert_eq!(custom.narrowed.len(), 1);
        assert_eq!(custom.narrowed[0].name, "q1");

        let no_types = parse_catalogue("other = 1\n");
        assert_eq!(no_types.types.len(), 0);

        let non_table_q = parse_catalogue("question = [\"bad\"]\n[types]\na = \"one\"\n");
        assert_eq!(non_table_q.narrowed.len(), 0);

        let dotted = parse_catalogue("types.extra = \"e\"\n");
        assert_eq!(dotted.known_type_names(), vec!["extra"]);
    }
}
