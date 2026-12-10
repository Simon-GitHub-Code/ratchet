use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_ratchet")
}

#[test]
fn cli_binary_version_help_self_check_and_usage() -> Result<(), Box<dyn std::error::Error>> {
    let version = Command::new(bin()).arg("--version").output()?;
    assert!(version.status.success());
    let version_out = String::from_utf8(version.stdout)?;
    assert!(version_out.starts_with("ratchet "));
    assert!(version_out.contains(ratchet_core::VERSION));
    assert!(version_out.contains(ratchet_core::TARGET));

    let version_json = Command::new(bin()).args(["version", "--json"]).output()?;
    assert!(version_json.status.success());
    let json_out = String::from_utf8(version_json.stdout)?;
    assert_eq!(json_out.trim(), ratchet_cli::version_json());

    let help = Command::new(bin()).arg("--help").output()?;
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout)?.contains("Usage: ratchet <command>"));

    let check = Command::new(bin()).arg("self-check").output()?;
    assert!(check.status.success());
    assert!(String::from_utf8(check.stdout)?.contains("self-check ok"));

    let unknown = Command::new(bin()).arg("unknown-subcommand").output()?;
    assert_eq!(unknown.status.code(), Some(2));
    assert!(String::from_utf8(unknown.stderr)?.contains("unknown command 'unknown-subcommand'"));
    Ok(())
}
