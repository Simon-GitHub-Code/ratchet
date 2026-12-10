use std::fmt::Write as _;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const TARGET: &str = "linux-x86_64";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub const TARGET: &str = "linux-aarch64";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub const TARGET: &str = "macos-aarch64";
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
pub const TARGET: &str = "macos-x86_64";
#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "x86_64"),
)))]
pub const TARGET: &str = "unknown";

#[must_use]
pub fn format_target(os: &str, arch: &str) -> String {
    match (os, arch) {
        ("linux", "x86_64") => String::from("linux-x86_64"),
        ("linux", "aarch64") => String::from("linux-aarch64"),
        ("macos", "aarch64") => String::from("macos-aarch64"),
        ("macos", "x86_64") => String::from("macos-x86_64"),
        _ => format!("{os}-{arch}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitCode {
    Ok = 0,
    Error = 1,
    Usage = 2,
}

impl ExitCode {
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

#[must_use]
pub fn escape_json_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < '\u{0020}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    U64(u64),
    Str(String),
    Object(Vec<(String, Self)>),
}

impl JsonValue {
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::U64(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Str(value) => out.push_str(&escape_json_string(value)),
            Self::Object(entries) => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&escape_json_string(key));
                    out.push(':');
                    value.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ExitCode, JsonValue, TARGET, VERSION, escape_json_string, format_target};

    #[test]
    fn version_and_target_constants_are_non_empty() {
        assert_ne!(VERSION, "");
        assert_eq!(
            TARGET,
            format_target(std::env::consts::OS, std::env::consts::ARCH)
        );
    }

    #[test]
    fn format_target_maps_known_and_fallback_targets() {
        assert_eq!(format_target("linux", "x86_64"), "linux-x86_64");
        assert_eq!(format_target("linux", "aarch64"), "linux-aarch64");
        assert_eq!(format_target("macos", "aarch64"), "macos-aarch64");
        assert_eq!(format_target("macos", "x86_64"), "macos-x86_64");
        assert_eq!(format_target("freebsd", "riscv64"), "freebsd-riscv64");
    }

    #[test]
    fn exit_code_conversions_and_traits() {
        let codes = [ExitCode::Ok, ExitCode::Error, ExitCode::Usage];
        assert_eq!(codes[0].as_u8(), 0);
        assert_eq!(codes[1].as_u8(), 1);
        assert_eq!(codes[2].as_u8(), 2);
        assert_eq!(codes[0].as_i32(), 0);
        assert_eq!(codes[1].as_i32(), 1);
        assert_eq!(codes[2].as_i32(), 2);
        let cloned = codes[1];
        assert_eq!(cloned, ExitCode::Error);
        assert_ne!(cloned, ExitCode::Ok);
        assert_eq!(format!("{cloned:?}"), "Error");
    }

    #[test]
    fn json_escaping_covers_all_special_and_control_characters() {
        assert_eq!(escape_json_string("plain"), "\"plain\"");
        assert_eq!(
            escape_json_string("a\"b\\c\u{0008}\u{000C}\n\r\t\u{0001}"),
            "\"a\\\"b\\\\c\\b\\f\\n\\r\\t\\u0001\""
        );
    }

    #[test]
    fn json_value_renders_all_variants() {
        let obj = JsonValue::Object(vec![
            (String::from("null_v"), JsonValue::Null),
            (String::from("yes"), JsonValue::Bool(true)),
            (String::from("no"), JsonValue::Bool(false)),
            (String::from("num"), JsonValue::U64(42)),
            (String::from("text"), JsonValue::Str(String::from("hi\n"))),
        ]);
        assert_eq!(
            obj.to_json(),
            "{\"null_v\":null,\"yes\":true,\"no\":false,\"num\":42,\"text\":\"hi\\n\"}"
        );
        let cloned = obj.clone();
        assert_eq!(cloned, obj);
        assert!(format!("{cloned:?}").contains("Object"));
    }
}
