use crate::json::JsonValue;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnknownReason {
    NoTrials,
    AllRejected,
    EmptyProperties,
    IncompleteSpace,
    DriftedReplay,
    DriftedMirrors,
    MissingCaller,
    ForbiddenAxiom,
    UnverifiedModel,
}

impl UnknownReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoTrials => "no_trials",
            Self::AllRejected => "all_rejected",
            Self::EmptyProperties => "empty_properties",
            Self::IncompleteSpace => "incomplete_space",
            Self::DriftedReplay => "drifted_replay",
            Self::DriftedMirrors => "drifted_mirrors",
            Self::MissingCaller => "missing_caller",
            Self::ForbiddenAxiom => "forbidden_axiom",
            Self::UnverifiedModel => "unverified_model",
        }
    }

    #[must_use]
    pub fn from_tag(raw: &str) -> Option<Self> {
        match raw {
            "no_trials" => Some(Self::NoTrials),
            "all_rejected" => Some(Self::AllRejected),
            "empty_properties" => Some(Self::EmptyProperties),
            "incomplete_space" => Some(Self::IncompleteSpace),
            "drifted_replay" => Some(Self::DriftedReplay),
            "drifted_mirrors" => Some(Self::DriftedMirrors),
            "missing_caller" => Some(Self::MissingCaller),
            "forbidden_axiom" => Some(Self::ForbiddenAxiom),
            "unverified_model" => Some(Self::UnverifiedModel),
            _ => None,
        }
    }
}

impl fmt::Display for UnknownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProofVerdict {
    Proved {
        states: u64,
        depth: u64,
        detail: String,
    },
    Bounded {
        states: u64,
        depth: u64,
        reason: String,
    },
    Sampled {
        accepted: u64,
        rejected: u64,
        masked_bits: u64,
    },
    Violated {
        invariant: String,
        detail: String,
        witness: String,
    },
    Unknown {
        reason: UnknownReason,
        detail: String,
    },
}

impl ProofVerdict {
    #[must_use]
    pub const fn status_str(&self) -> &'static str {
        match self {
            Self::Proved { .. } => "proved",
            Self::Bounded { .. } => "bounded",
            Self::Sampled { .. } => "sampled",
            Self::Violated { .. } => "violated",
            Self::Unknown { .. } => "unknown",
        }
    }

    #[must_use]
    pub const fn is_admissible(&self, allow_bounded: bool) -> bool {
        match self {
            Self::Proved { .. } => true,
            Self::Bounded { .. } => allow_bounded,
            Self::Sampled { .. } | Self::Violated { .. } | Self::Unknown { .. } => false,
        }
    }

    #[must_use]
    pub const fn is_admissible_with_sampling(&self, allow_bounded: bool) -> bool {
        match self {
            Self::Proved { .. } => true,
            Self::Bounded { .. } => allow_bounded,
            Self::Sampled { accepted, .. } => *accepted > 0,
            Self::Violated { .. } | Self::Unknown { .. } => false,
        }
    }

    #[must_use]
    pub fn meet(self, other: Self) -> Self {
        match (self, other) {
            (v @ Self::Violated { .. }, _) | (_, v @ Self::Violated { .. }) => v,
            (u @ Self::Unknown { .. }, _) | (_, u @ Self::Unknown { .. }) => u,
            (
                Self::Sampled {
                    accepted: a1,
                    rejected: r1,
                    masked_bits: m1,
                },
                Self::Sampled {
                    accepted: a2,
                    rejected: r2,
                    masked_bits: m2,
                },
            ) => Self::Sampled {
                accepted: a1.saturating_add(a2),
                rejected: r1.saturating_add(r2),
                masked_bits: m1.saturating_add(m2),
            },
            (s @ Self::Sampled { .. }, _) | (_, s @ Self::Sampled { .. }) => s,
            (
                Self::Bounded {
                    states: s1,
                    depth: d1,
                    reason,
                },
                Self::Bounded {
                    states: s2,
                    depth: d2,
                    ..
                },
            ) => Self::Bounded {
                states: s1.saturating_add(s2),
                depth: d1.max(d2),
                reason,
            },
            (b @ Self::Bounded { .. }, _) | (_, b @ Self::Bounded { .. }) => b,
            (
                Self::Proved {
                    states: s1,
                    depth: d1,
                    detail,
                },
                Self::Proved {
                    states: s2,
                    depth: d2,
                    ..
                },
            ) => Self::Proved {
                states: s1.saturating_add(s2),
                depth: d1.max(d2),
                detail,
            },
        }
    }

    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        match self {
            Self::Proved {
                states,
                depth,
                detail,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("proved")),
                ),
                (String::from("states"), JsonValue::U64(*states)),
                (String::from("depth"), JsonValue::U64(*depth)),
                (String::from("detail"), JsonValue::Str(detail.clone())),
            ]),
            Self::Bounded {
                states,
                depth,
                reason,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("bounded")),
                ),
                (String::from("states"), JsonValue::U64(*states)),
                (String::from("depth"), JsonValue::U64(*depth)),
                (String::from("reason"), JsonValue::Str(reason.clone())),
            ]),
            Self::Sampled {
                accepted,
                rejected,
                masked_bits,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("sampled")),
                ),
                (String::from("accepted"), JsonValue::U64(*accepted)),
                (String::from("rejected"), JsonValue::U64(*rejected)),
                (String::from("masked_bits"), JsonValue::U64(*masked_bits)),
            ]),
            Self::Violated {
                invariant,
                detail,
                witness,
            } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("violated")),
                ),
                (String::from("invariant"), JsonValue::Str(invariant.clone())),
                (String::from("detail"), JsonValue::Str(detail.clone())),
                (String::from("witness"), JsonValue::Str(witness.clone())),
            ]),
            Self::Unknown { reason, detail } => JsonValue::Object(vec![
                (
                    String::from("status"),
                    JsonValue::Str(String::from("unknown")),
                ),
                (
                    String::from("reason"),
                    JsonValue::Str(String::from(reason.as_str())),
                ),
                (String::from("detail"), JsonValue::Str(detail.clone())),
            ]),
        }
    }

    pub(super) fn from_json_value(val: &JsonValue) -> Option<Self> {
        let status = val.get("status").and_then(JsonValue::as_str)?;
        match status {
            "proved" => Some(Self::Proved {
                states: val.get("states").and_then(JsonValue::as_u64).unwrap_or(0),
                depth: val.get("depth").and_then(JsonValue::as_u64).unwrap_or(0),
                detail: val
                    .get("detail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
            }),
            "bounded" => Some(Self::Bounded {
                states: val.get("states").and_then(JsonValue::as_u64).unwrap_or(0),
                depth: val.get("depth").and_then(JsonValue::as_u64).unwrap_or(0),
                reason: val
                    .get("reason")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("bounded")
                    .to_owned(),
            }),
            "sampled" => Some(Self::Sampled {
                accepted: val.get("accepted").and_then(JsonValue::as_u64).unwrap_or(0),
                rejected: val.get("rejected").and_then(JsonValue::as_u64).unwrap_or(0),
                masked_bits: val
                    .get("masked_bits")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0),
            }),
            "violated" => Some(Self::Violated {
                invariant: val
                    .get("invariant")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("invariant")
                    .to_owned(),
                detail: val
                    .get("detail")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
                witness: val
                    .get("witness")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_owned(),
            }),
            "unknown" => {
                let reason_tag = val.get("reason").and_then(JsonValue::as_str)?;
                let reason = UnknownReason::from_tag(reason_tag)?;
                Some(Self::Unknown {
                    reason,
                    detail: val
                        .get("detail")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("")
                        .to_owned(),
                })
            }
            _ => None,
        }
    }
}
