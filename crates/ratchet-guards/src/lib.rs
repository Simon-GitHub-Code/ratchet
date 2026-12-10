use ratchet_core::JsonValue;

pub const PROTOCOL_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    SessionStart,
    SubagentStart,
    Stop,
}

impl HookEvent {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::SessionStart => "SessionStart",
            Self::SubagentStart => "SubagentStart",
            Self::Stop => "Stop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub decision: Decision,
    pub rule: String,
    pub message: String,
    pub next_step: Option<String>,
}

impl Verdict {
    #[must_use]
    pub fn new(
        decision: Decision,
        rule: impl Into<String>,
        message: impl Into<String>,
        next_step: Option<String>,
    ) -> Self {
        Self {
            decision,
            rule: rule.into(),
            message: message.into(),
            next_step,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        let next_step = match &self.next_step {
            Some(step) => JsonValue::Str(step.clone()),
            None => JsonValue::Null,
        };
        JsonValue::Object(vec![
            (
                String::from("protocol"),
                JsonValue::U64(u64::from(PROTOCOL_VERSION)),
            ),
            (
                String::from("decision"),
                JsonValue::Str(String::from(self.decision.as_str())),
            ),
            (String::from("rule"), JsonValue::Str(self.rule.clone())),
            (
                String::from("message"),
                JsonValue::Str(self.message.clone()),
            ),
            (String::from("next_step"), next_step),
        ])
        .to_json()
    }
}

#[must_use]
pub fn self_check() -> bool {
    let sample = Verdict::new(
        Decision::Deny,
        "self-check",
        "protocol v2 ready",
        Some(String::from("proceed")),
    );
    let rendered = sample.to_json();
    PROTOCOL_VERSION == 2
        && rendered.contains("\"protocol\":2")
        && rendered.contains("\"decision\":\"deny\"")
        && HookEvent::PreToolUse.as_str() == "PreToolUse"
}

#[cfg(test)]
mod tests {
    use super::{Decision, HookEvent, PROTOCOL_VERSION, Verdict, self_check};

    #[test]
    fn hook_events_serialize_canonically() {
        let cases = [
            (HookEvent::PreToolUse, "PreToolUse"),
            (HookEvent::PostToolUse, "PostToolUse"),
            (HookEvent::SessionStart, "SessionStart"),
            (HookEvent::SubagentStart, "SubagentStart"),
            (HookEvent::Stop, "Stop"),
        ];
        for (event, expected) in cases {
            assert_eq!(event.as_str(), expected);
            let copy = event;
            assert_eq!(copy, event);
            assert_ne!(format!("{copy:?}"), "");
        }
    }

    #[test]
    fn decisions_serialize_canonically() {
        let cases = [
            (Decision::Allow, "allow"),
            (Decision::Ask, "ask"),
            (Decision::Deny, "deny"),
        ];
        for (decision, expected) in cases {
            assert_eq!(decision.as_str(), expected);
            let copy = decision;
            assert_eq!(copy, decision);
            assert_ne!(format!("{copy:?}"), "");
        }
    }

    #[test]
    fn verdict_renders_json_with_and_without_next_step() {
        let with_next = Verdict::new(
            Decision::Deny,
            "force-push",
            "blocked \"force\" push",
            Some(String::from("use normal push")),
        );
        assert_eq!(
            with_next.to_json(),
            "{\"protocol\":2,\"decision\":\"deny\",\"rule\":\"force-push\",\"message\":\"blocked \\\"force\\\" push\",\"next_step\":\"use normal push\"}"
        );
        let cloned = with_next.clone();
        assert_eq!(cloned, with_next);
        assert!(format!("{cloned:?}").contains("force-push"));

        let without_next = Verdict::new(Decision::Allow, "ok", "allowed", None);
        assert_eq!(
            without_next.to_json(),
            "{\"protocol\":2,\"decision\":\"allow\",\"rule\":\"ok\",\"message\":\"allowed\",\"next_step\":null}"
        );
    }

    #[test]
    fn self_check_passes_for_protocol_v2() {
        assert_eq!(PROTOCOL_VERSION, 2);
        assert!(self_check());
    }
}
