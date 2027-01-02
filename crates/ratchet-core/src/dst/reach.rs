use super::DstError;
use crate::json::{JsonValue, parse_json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReachKind {
    Always,
    Sometimes,
    Reachable,
    Unreachable,
}

impl ReachKind {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, DstError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" => Ok(Self::Always),
            "sometimes" => Ok(Self::Sometimes),
            "reachable" => Ok(Self::Reachable),
            "unreachable" => Ok(Self::Unreachable),
            other => Err(DstError::InvalidOption(format!(
                "unknown reach kind '{other}' (expected always|sometimes|reachable|unreachable)"
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Sometimes => "sometimes",
            Self::Reachable => "reachable",
            Self::Unreachable => "unreachable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachSiteSpec {
    pub kind: ReachKind,
    pub name: String,
}

impl ReachSiteSpec {
    #[allow(clippy::missing_errors_doc)]
    pub fn parse(raw: &str) -> Result<Self, DstError> {
        let Some((kind_raw, name_raw)) = raw.trim().split_once(':') else {
            return Err(DstError::InvalidOption(format!(
                "reach site '{raw}' must be '<kind>:<name>'"
            )));
        };
        let kind = ReachKind::parse(kind_raw)?;
        let name = name_raw.trim();
        if name.is_empty() {
            return Err(DstError::InvalidOption(format!(
                "reach site '{raw}' has empty site name"
            )));
        }
        Ok(Self {
            kind,
            name: name.to_owned(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReachSiteStats {
    pub total_hits: u64,
    pub seeds_hit: u64,
    pub explicit_misses: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReachTracker {
    expected: BTreeMap<String, ReachKind>,
    observed: BTreeMap<String, ReachSiteStats>,
}

impl ReachTracker {
    #[must_use]
    pub fn new(specs: &[ReachSiteSpec]) -> Self {
        let mut expected = BTreeMap::new();
        let mut observed = BTreeMap::new();
        for spec in specs {
            expected.insert(spec.name.clone(), spec.kind);
            observed.insert(spec.name.clone(), ReachSiteStats::default());
        }
        Self { expected, observed }
    }

    pub fn ingest_seed_output(&mut self, output: &str) {
        let mut per_seed_hits: BTreeMap<String, u64> = BTreeMap::new();
        let mut per_seed_misses: BTreeMap<String, u64> = BTreeMap::new();
        for raw_line in output.lines() {
            let line = raw_line.trim();
            if let Some(rest) = line.strip_prefix("RATCHET_REACH:") {
                if let Some((site_raw, val_raw)) = rest.rsplit_once(':') {
                    let site = site_raw.trim();
                    if !site.is_empty()
                        && let Some((hits, misses)) = parse_reach_value(val_raw.trim())
                    {
                        *per_seed_hits.entry(site.to_owned()).or_insert(0) += hits;
                        *per_seed_misses.entry(site.to_owned()).or_insert(0) += misses;
                    }
                }
            } else if line.starts_with('{')
                && let Ok(json) = parse_json(line)
            {
                ingest_reach_json(&json, &mut per_seed_hits, &mut per_seed_misses);
            }
        }
        let all_sites: BTreeSet<String> = per_seed_hits
            .keys()
            .chain(per_seed_misses.keys())
            .cloned()
            .collect();
        for site in all_sites {
            let hits = per_seed_hits.get(&site).copied().unwrap_or(0);
            let misses = per_seed_misses.get(&site).copied().unwrap_or(0);
            let stats = self.observed.entry(site).or_default();
            stats.total_hits = stats.total_hits.saturating_add(hits);
            stats.explicit_misses = stats.explicit_misses.saturating_add(misses);
            if hits > 0 {
                stats.seeds_hit = stats.seeds_hit.saturating_add(1);
            }
        }
    }

    #[must_use]
    pub fn observed(&self) -> &BTreeMap<String, ReachSiteStats> {
        &self.observed
    }

    #[must_use]
    pub fn evaluate(&self, accepted_seeds: u64) -> Option<(String, String)> {
        for (site, kind) in &self.expected {
            let stats = self.observed.get(site).cloned().unwrap_or_default();
            match kind {
                ReachKind::Always => {
                    if stats.seeds_hit < accepted_seeds || stats.explicit_misses > 0 {
                        return Some((
                            format!("reach:always:{site}"),
                            format!(
                                "always-site '{site}' hit on {}/{accepted_seeds} seed(s) with {} explicit miss(es)",
                                stats.seeds_hit, stats.explicit_misses
                            ),
                        ));
                    }
                }
                ReachKind::Sometimes => {
                    if stats.total_hits == 0 {
                        return Some((
                            format!("reach:sometimes:{site}"),
                            format!(
                                "sometimes-site '{site}' was never hit across {accepted_seeds} seed(s)"
                            ),
                        ));
                    }
                }
                ReachKind::Reachable => {
                    if stats.total_hits == 0 {
                        return Some((
                            format!("reach:reachable:{site}"),
                            format!(
                                "reachable-site '{site}' was never hit across {accepted_seeds} seed(s)"
                            ),
                        ));
                    }
                }
                ReachKind::Unreachable => {
                    if stats.total_hits > 0 {
                        return Some((
                            format!("reach:unreachable:{site}"),
                            format!(
                                "unreachable-site '{site}' was hit {} time(s)",
                                stats.total_hits
                            ),
                        ));
                    }
                }
            }
        }
        None
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        let entries = self
            .observed
            .iter()
            .map(|(site, stats)| {
                let kind_val = self.expected.get(site).map_or(JsonValue::Null, |k| {
                    JsonValue::Str(String::from(k.as_str()))
                });
                (
                    site.clone(),
                    JsonValue::Object(vec![
                        (String::from("kind"), kind_val),
                        (String::from("total_hits"), JsonValue::U64(stats.total_hits)),
                        (String::from("seeds_hit"), JsonValue::U64(stats.seeds_hit)),
                        (
                            String::from("explicit_misses"),
                            JsonValue::U64(stats.explicit_misses),
                        ),
                    ]),
                )
            })
            .collect();
        JsonValue::Object(entries)
    }
}

pub(super) fn parse_reach_value(raw: &str) -> Option<(u64, u64)> {
    if raw.eq_ignore_ascii_case("true") {
        Some((1, 0))
    } else if raw.eq_ignore_ascii_case("false") {
        Some((0, 1))
    } else if let Ok(n) = raw.parse::<u64>() {
        if n > 0 { Some((n, 0)) } else { Some((0, 1)) }
    } else {
        None
    }
}

pub(super) fn ingest_reach_json(
    json: &JsonValue,
    per_seed_hits: &mut BTreeMap<String, u64>,
    per_seed_misses: &mut BTreeMap<String, u64>,
) {
    let Some(reach_obj) = json
        .get("ratchet_reach")
        .or_else(|| json.get("reach"))
        .and_then(JsonValue::as_object)
    else {
        return;
    };
    for (site, val) in reach_obj {
        let parsed = match val {
            JsonValue::Bool(true) => Some((1, 0)),
            JsonValue::Bool(false) => Some((0, 1)),
            JsonValue::U64(n) => Some(if *n > 0 { (*n, 0) } else { (0, 1) }),
            _ => None,
        };
        if let Some((h, m)) = parsed {
            *per_seed_hits.entry(site.clone()).or_insert(0) += h;
            *per_seed_misses.entry(site.clone()).or_insert(0) += m;
        }
    }
}
