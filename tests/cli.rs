//! End-to-end checks of the `ah` binary that need no network or login.

use std::path::PathBuf;
use std::process::{Command, Output};

/// Runs `ah` with its config, cache and home in a throwaway directory, so tests never touch yours.
fn ah(args: &[&str]) -> Output {
    let home: PathBuf = std::env::temp_dir().join(format!("ah-cli-it-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("NO_COLOR", "1")
        .env_remove("COMPLETE")
        .output()
        .expect("run ah")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn help_shows_commands_and_disclaimer() {
    let o = ah(&["--help"]);
    assert!(o.status.success());
    let out = stdout(&o);
    for cmd in ["search", "product", "bonus", "cart", "card", "login", "completion"] {
        assert!(out.contains(cmd), "missing {cmd} in help");
    }
    assert!(out.contains("unofficial solo project"));
    assert!(out.contains("sponsored by Albert"));
}

#[test]
fn version_matches_cargo() {
    let o = ah(&["--version"]);
    assert!(o.status.success());
    assert_eq!(stdout(&o).trim(), format!("ah {}", env!("CARGO_PKG_VERSION")));
}

#[test]
fn without_a_terminal_bare_ah_prints_help() {
    let o = ah(&[]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("Usage"));
}

#[test]
fn subcommand_help_works() {
    let o = ah(&["cart", "add", "--help"]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("--bonus"));
}

#[test]
fn bad_arguments_fail_with_usage() {
    let o = ah(&["product", "not-a-number"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("invalid value"));
    assert_eq!(ah(&["no-such-command"]).status.code(), Some(2));
}

#[test]
fn completion_script_is_generated() {
    let o = ah(&["completion", "bash"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(stdout(&o).contains("complete"));
}

#[test]
fn whoami_without_login_does_not_crash() {
    let o = ah(&["whoami"]);
    assert!(o.status.code().is_some(), "terminated by a signal");
}

#[test]
fn card_number_is_checked_saved_and_forgotten() {
    let bad = ah(&["card", "--number", "4006381333932"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&bad.stderr).contains("check digit"));
    let ok = ah(&["card", "--number", "4006 3813 3393 1"]);
    assert!(ok.status.success(), "{}", String::from_utf8_lossy(&ok.stderr));
    assert_eq!(stdout(&ok).trim(), "4006381333931", "piped: just the number");
    assert_eq!(stdout(&ah(&["card"])).trim(), "4006381333931", "remembered");
    assert!(ah(&["card", "--forget"]).status.success());
    assert_eq!(ah(&["card"]).status.code(), Some(1), "forgotten");
}
