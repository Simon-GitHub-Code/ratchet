use std::collections::BTreeMap;

use crate::json::JsonValue;

use super::{json_to_string_map, opt_float_json, string_map_to_json};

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
