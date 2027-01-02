pub mod adopt;
pub mod application_types;
pub mod attest;
pub mod ci_ops;
pub mod ci_plan;
pub mod config;
pub mod conformance;
pub mod crypto;
pub mod daemon;
pub mod docs_budget;
pub mod dst;
pub mod explain;
pub mod failure_card;
pub mod fleet;
pub mod formal;
pub mod formal_deep;
pub mod gates;
pub mod git;
pub mod json;
pub mod migrate;
pub mod owed;
pub mod packs;
pub mod pipeline;
pub mod quality_ops;
pub mod render;
pub mod restack;
pub mod runner;
pub mod shadow;
pub mod telemetry;
pub mod toml;
pub mod triggers;
pub mod tui;
pub mod upgrade;
pub mod verdict_cache;
pub mod workspace;

pub use config::{CONFIG_FILENAME, CURRENT_SCHEMA_VERSION, ConfigError, RatchetConfig};
pub use json::{JsonError, JsonValue, escape_json_string, parse_json};
pub use toml::{TomlError, TomlValue, parse_toml};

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
pub enum ExitCode {
    Ok,
    Error,
    Usage,
    Unjudged,
    Custom(u8),
}

impl ExitCode {
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::Ok => 0,
            Self::Error => 1,
            Self::Usage => 2,
            Self::Unjudged => 3,
            Self::Custom(code) => code,
        }
    }

    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self.as_u8() as i32
    }
}

#[cfg(test)]
mod tests {
    use super::{ExitCode, TARGET, VERSION, format_target};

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
        let codes = [
            ExitCode::Ok,
            ExitCode::Error,
            ExitCode::Usage,
            ExitCode::Unjudged,
            ExitCode::Custom(124),
        ];
        assert_eq!(codes[0].as_u8(), 0);
        assert_eq!(codes[1].as_u8(), 1);
        assert_eq!(codes[2].as_u8(), 2);
        assert_eq!(codes[3].as_u8(), 3);
        assert_eq!(codes[4].as_u8(), 124);
        assert_eq!(codes[0].as_i32(), 0);
        assert_eq!(codes[1].as_i32(), 1);
        assert_eq!(codes[2].as_i32(), 2);
        assert_eq!(codes[3].as_i32(), 3);
        assert_eq!(codes[4].as_i32(), 124);
        let cloned = codes[1];
        assert_eq!(cloned, ExitCode::Error);
        assert_ne!(cloned, ExitCode::Ok);
        assert_eq!(format!("{cloned:?}"), "Error");
    }
}
