//! Updates: the newest release from the project's own Forgejo, checked against its SHA-256 checksum and tried
//! out before it replaces the running binary.
//!
//! In a terminal, ah looks for a new release at most once a day and installs it unless automatic updates are off
//! (`ah update --auto off`); the next run says so. That happens in a separate process (`ah update --background`),
//! so no command waits for it and a quick command doesn't cut it short.
//! `ah update` does the same at once. Nothing else is sent: the check is one request for the latest release.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api;
use crate::ui::{self, BOLD, DIM, c};

/// The running version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where releases come from: the `repository` in Cargo.toml (a fork that changes it updates from itself).
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
/// Look for a new release at most this often (seconds), and retry a failed look after an hour.
const CHECK_EVERY: f64 = 24.0 * 3600.0;
const RETRY_AFTER: f64 = 3600.0;
/// No release binary is anywhere near this big; anything bigger is not what we asked for.
const MAX_BINARY: u64 = 64 << 20;

/// The release binary for this platform is named `ah-<version>-<this>`; None where no binary is published.
/// The release workflow builds exactly these (a test checks that the two agree).
pub const PLATFORM: Option<&str> = if cfg!(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")) {
    Some("x86_64-linux-gnu")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("aarch64-apple-darwin")
} else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
    Some("x86_64-apple-darwin")
} else {
    None
};

// ------------------------------------------------------------------------- versions

/// A semver version, without pre-release or build parts (releases have none).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64);

impl Version {
    /// "0.4.0" or "v0.4.0".
    pub fn parse(s: &str) -> Option<Version> {
        let mut parts = s.trim().trim_start_matches('v').split('.');
        let v = Version(parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
        parts.next().is_none().then_some(v)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

fn current() -> Version {
    Version::parse(VERSION).unwrap_or(Version(0, 0, 0))
}

// ------------------------------------------------------------------------- releases

pub struct Release {
    pub version: Version,
    /// The release page, for the notes.
    pub page: String,
    /// The binary for this platform and its checksum file, if the release has them.
    binary: Option<(String, String)>,
}

/// The Forgejo API address of the releases: https://host/owner/repo → https://host/api/v1/repos/owner/repo/releases.
fn releases_api(repository: &str) -> Option<String> {
    let rest = repository.trim_end_matches('/').trim_end_matches(".git");
    let (scheme, rest) = rest.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    (path.split('/').count() == 2).then(|| format!("{scheme}://{host}/api/v1/repos/{path}/releases"))
}

/// What a release answer says: its version, page, and the download addresses of this platform's binary.
fn parse_release(r: &Value, platform: Option<&str>) -> Option<Release> {
    let version = Version::parse(r["tag_name"].as_str()?)?;
    let assets = r["assets"].as_array().cloned().unwrap_or_default();
    let url_of = |name: &str| assets.iter().find(|a| a["name"] == name).and_then(|a| a["browser_download_url"].as_str()).map(str::to_string);
    let binary = platform.and_then(|p| {
        let name = format!("ah-{version}-{p}");
        Some((url_of(&name)?, url_of(&format!("{name}.sha256"))?))
    });
    Some(Release { version, page: r["html_url"].as_str().unwrap_or_default().to_string(), binary })
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).build().into()
}

fn get(url: &str, timeout: Duration, limit: u64) -> Result<Vec<u8>, String> {
    let mut res = agent()
        .get(url)
        .header("User-Agent", format!("ah-cli/{VERSION} (updater)"))
        .header("Accept", "application/json, application/octet-stream")
        .config()
        .timeout_global(Some(timeout))
        .build()
        .call()
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => "no release found".to_string(),
            ureq::Error::StatusCode(code) => format!("the release server answered {code}"),
            other => format!("can't reach the release server: {other}"),
        })?;
    res.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| format!("download failed: {e}"))
}

/// The newest release.
pub fn latest() -> Result<Release, String> {
    let api = releases_api(REPOSITORY).ok_or("no release server known for this build")?;
    let body = get(&format!("{api}/latest"), Duration::from_secs(8), 1 << 20)?;
    let r: Value = serde_json::from_slice(&body).map_err(|_| "the release server gave an unreadable answer".to_string())?;
    parse_release(&r, PLATFORM).ok_or_else(|| "the latest release has no version number".to_string())
}

// ------------------------------------------------------------------------- installing

/// The SHA-256 a checksum file gives ("<hex>  <name>", as sha256sum writes it).
fn expected_sum(file: &str) -> Option<String> {
    let hex = file.split_whitespace().next()?.to_ascii_lowercase();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The binary to replace: the running one, unless it's a development build (inside a Cargo `target`
/// folder next to a Cargo.toml), which is left to cargo.
fn installed_binary() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(fs::canonicalize).map_err(|e| format!("can't find the running ah: {e}"))?;
    if is_dev_build(&exe) {
        return Err(format!("{} is a development build; update it with cargo", exe.display()));
    }
    Ok(exe)
}

fn is_dev_build(exe: &Path) -> bool {
    exe.ancestors().any(|a| a.file_name().is_some_and(|n| n == "target") && a.parent().is_some_and(|p| p.join("Cargo.toml").exists()))
}

/// Temp files of updates that were cut short (the machine went off mid-write): `.ah-update-<pid>`.
fn remove_leftovers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > Duration::from_secs(600));
        if e.file_name().to_string_lossy().starts_with(".ah-update-") && old {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Download, check and install `release` over the running binary.
pub fn install(release: &Release) -> Result<(), String> {
    let Some((binary_url, sum_url)) = &release.binary else {
        return Err(match PLATFORM {
            Some(p) => format!("release v{} has no binary for {p}", release.version),
            None => "releases have no binary for this platform; update with: cargo install --git <repository>".into(),
        });
    };
    let exe = installed_binary()?;
    let dir = exe.parent().ok_or("the running ah has no folder")?;
    remove_leftovers(dir);
    let sums = get(sum_url, Duration::from_secs(20), 4096)?;
    let want = expected_sum(&String::from_utf8_lossy(&sums)).ok_or("the release's checksum file is unreadable")?;
    let data = get(binary_url, Duration::from_secs(300), MAX_BINARY)?;
    let got = sha256_hex(&data);
    if got != want {
        return Err(format!("the download doesn't match the release's checksum (got {}…, want {}…); nothing changed", &got[..12], &want[..12]));
    }
    // next to the binary, so the final rename is atomic (same file system)
    let tmp = dir.join(format!(".ah-update-{}", std::process::id()));
    let cleanup = |e: String| {
        let _ = fs::remove_file(&tmp);
        e
    };
    write_executable(&tmp, &data).map_err(|e| cleanup(format!("can't write to {}: {e}", dir.display())))?;
    // macOS runs only signed code on Apple Silicon. The release is signed ad hoc when it's built; signing it
    // again here, with the codesign every Mac has, makes sure. Should it fail, the try-out below tells.
    if cfg!(target_os = "macos") {
        let _ = std::process::Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(&tmp).output();
    }
    // the new binary must run here and be the version it claims, before it replaces anything
    let out = std::process::Command::new(&tmp)
        .arg("--version")
        .env("AH_NO_UPDATE", "1")
        .output()
        .map_err(|e| cleanup(format!("the new version doesn't start here: {e}")))?;
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || said != format!("ah {}", release.version) {
        return Err(cleanup(format!("the new version doesn't run correctly here (it said “{said}”); nothing changed")));
    }
    fs::rename(&tmp, &exe).map_err(|e| cleanup(format!("can't replace {}: {e}", exe.display())))?;
    Ok(())
}

fn write_executable(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o755);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

// ------------------------------------------------------------------------- settings and state

fn settings_file() -> PathBuf {
    api::config_dir().join("update.json")
}

fn state_file() -> PathBuf {
    api::cache_dir().join("update.json")
}

/// Automatic updates: on unless turned off.
pub fn auto_enabled() -> bool {
    read(&settings_file())["auto"].as_bool().unwrap_or(true)
}

fn read(path: &Path) -> Value {
    fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

fn write(path: &Path, v: &Value) {
    let _ = api::write_private(path, &v.to_string());
}

/// What the last background check found: {checked, tried, latest, page, installed, error}.
fn state() -> Value {
    match read(&state_file()) {
        Value::Object(m) => Value::Object(m),
        _ => json!({}),
    }
}

fn update_state(f: impl FnOnce(&mut Value)) {
    let mut s = state();
    f(&mut s);
    write(&state_file(), &s);
}

/// Is a background check due at `now`, given the last one that worked and the last attempt?
fn check_due(state: &Value, now: f64) -> bool {
    let checked = state["checked"].as_f64().unwrap_or(0.0);
    let tried = state["tried"].as_f64().unwrap_or(0.0);
    now - checked >= CHECK_EVERY && now - tried >= RETRY_AFTER
}

/// Should the background process try again to install a release it found earlier (the last try was cut short
/// or failed), at `now`?
fn install_due(state: &Value, running: Version, auto: bool, now: f64) -> bool {
    let latest = state["latest"].as_str().and_then(Version::parse);
    let installed = state["installed"].as_str().and_then(Version::parse);
    auto && latest.is_some_and(|l| l > running && installed != Some(l)) && now - state["tried"].as_f64().unwrap_or(0.0) >= RETRY_AFTER
}

fn disabled_by_env() -> bool {
    std::env::var_os("AH_NO_UPDATE").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Start `ah update --background` when a check (or a retry of an install) is due. Returns at once: the work
/// happens in that separate process, in its own process group, so it outlives a quick command and Ctrl-C in
/// the terminal doesn't stop it halfway.
pub fn background() {
    if disabled_by_env() || PLATFORM.is_none() || !crate::shell::interactive() {
        return;
    }
    let (s, now) = (state(), api::now());
    if !check_due(&s, now) && !install_due(&s, current(), auto_enabled(), now) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    if is_dev_build(&exe) {
        return;
    }
    // claimed before starting, so the next commands don't start another one
    update_state(|s| s["tried"] = json!(now));
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["update", "--background"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = cmd.spawn();
}

/// `ah update --background`: look for a release (when a day has passed) and install it with automatic
/// updates on. Silent: what happened goes to the state file, for the next run to tell.
fn background_work() {
    let s = state();
    if check_due(&json!({"checked": s["checked"], "tried": 0.0}), api::now()) {
        match latest() {
            Ok(release) => update_state(|s| {
                s["checked"] = json!(api::now());
                s["latest"] = json!(release.version.to_string());
                s["page"] = json!(release.page);
                s["error"] = Value::Null;
            }),
            Err(e) => return update_state(|s| s["error"] = json!(e)),
        }
    }
    let s = state();
    let latest_version = s["latest"].as_str().and_then(Version::parse);
    if !auto_enabled() || !latest_version.is_some_and(|l| l > current()) {
        return;
    }
    let result = latest().and_then(|release| install(&release).map(|()| release));
    match result {
        Ok(release) => update_state(|s| {
            s["installed"] = json!(release.version.to_string());
            s["latest"] = json!(release.version.to_string());
            s["from"] = json!(VERSION);
            s["error"] = Value::Null;
        }),
        Err(e) => update_state(|s| s["error"] = json!(e)),
    }
}

/// A line about updates for the user, once: "updated to v0.5.0", or "v0.5.0 is available" when automatic
/// updates are off or couldn't install it.
pub fn notice() -> Option<String> {
    if disabled_by_env() {
        return None;
    }
    let s = state();
    let running = current();
    let notice = notice_for(&s, running, auto_enabled())?;
    // say each thing once
    let key = format!("{notice:?}");
    if s["told"].as_str() == Some(key.as_str()) {
        return None;
    }
    update_state(|s| s["told"] = json!(key));
    Some(notice.text(s["page"].as_str().unwrap_or("")))
}

#[derive(Debug, PartialEq)]
enum Notice {
    /// This run is the version the updater installed.
    Updated { from: String, to: Version },
    /// A newer release is there, not installed.
    Available { version: Version, auto: bool },
}

impl Notice {
    fn text(&self, page: &str) -> String {
        match self {
            Notice::Updated { from, to } => {
                format!("{} ah updated from {from} to {}. {}", c("✓", ui::GREEN), c(format!("v{to}"), BOLD), c(format!("What's new: {page}"), DIM))
            }
            Notice::Available { version, auto } => format!(
                "{} {} is available{}: {}",
                c("↑", ui::BLUE),
                c(format!("ah v{version}"), BOLD),
                if *auto { " (the automatic update didn't work)" } else { "" },
                c("ah update", BOLD)
            ),
        }
    }
}

fn notice_for(s: &Value, running: Version, auto: bool) -> Option<Notice> {
    let installed = s["installed"].as_str().and_then(Version::parse);
    if installed == Some(running) {
        return Some(Notice::Updated { from: s["from"].as_str().unwrap_or("an older version").to_string(), to: running });
    }
    let latest = s["latest"].as_str().and_then(Version::parse)?;
    // with automatic updates on, a newer release is news only once installing it has failed
    let failed = s["error"].is_string();
    (latest > running && (!auto || failed)).then_some(Notice::Available { version: latest, auto })
}

/// The version for the corner of every screen: "v0.5.1", with news when there is some: "v0.5.1 · v0.6.0
/// installed, restart ah", or "v0.5.1 · v0.6.0 available".
pub fn label() -> String {
    label_for(&state(), current(), auto_enabled())
}

fn label_for(s: &Value, running: Version, auto: bool) -> String {
    let here = c(format!("v{running}"), DIM);
    let installed = s["installed"].as_str().and_then(Version::parse).filter(|v| *v > running);
    let latest = s["latest"].as_str().and_then(Version::parse).filter(|v| *v > running);
    match (installed, latest) {
        (Some(v), _) => format!("{here} {} {}", c("·", DIM), c(format!("v{v} installed, restart ah"), ui::GREEN)),
        // with automatic updates on, it's on its way; say so only when it isn't
        (None, Some(v)) if !auto || s["error"].is_string() => format!("{here} {} {}", c("·", DIM), c(format!("v{v} available: ah update"), ui::BLUE)),
        _ => here,
    }
}

// ------------------------------------------------------------------------- ah update

/// `ah update`: install the newest release now; `--check`: only say whether there is one; `--auto on|off`.
pub fn command(check: bool, auto: Option<bool>, background: bool) -> crate::CmdResult {
    if background {
        background_work();
        return Ok(());
    }
    if let Some(on) = auto {
        write(&settings_file(), &json!({"auto": on}));
        ui::success(if on {
            "Automatic updates are on: ah looks for a new release once a day and installs it by itself."
        } else {
            "Automatic updates are off. ah still says when there's a new release; `ah update` installs it."
        });
        return Ok(());
    }
    let release = crate::commands::with_spinner("Looking for a new release…", latest).map_err(|e| crate::fail(&format!("✗ {e}")))?;
    update_state(|s| {
        s["checked"] = json!(api::now());
        s["latest"] = json!(release.version.to_string());
        s["page"] = json!(release.page);
    });
    let running = current();
    if release.version <= running {
        ui::success(&format!("ah {VERSION} is the newest version."));
        return Ok(());
    }
    if check {
        println!("ah v{} is available (you have {VERSION}): {}", release.version, release.page);
        println!("{}", c("Install it with: ah update", DIM));
        return Ok(());
    }
    crate::commands::with_spinner(&format!("Installing v{}…", release.version), || install(&release))
        .map_err(|e| crate::fail(&format!("✗ {e}")))?;
    update_state(|s| {
        s["installed"] = json!(release.version.to_string());
        s["from"] = json!(VERSION);
        s["told"] = json!(format!("{:?}", Notice::Updated { from: VERSION.to_string(), to: release.version }));
        s["error"] = Value::Null;
    });
    ui::success(&format!("Updated ah from {VERSION} to v{}. What's new: {}", release.version, release.page));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_numbers() {
        assert_eq!(Version::parse("v0.10.2"), Some(Version(0, 10, 2)));
        assert!(Version::parse("0.10.0").unwrap() > Version::parse("0.9.9").unwrap());
        assert!(Version::parse("1.0.0").unwrap() > Version::parse("0.99.99").unwrap());
        for bad in ["", "1.2", "1.2.3.4", "v1.x.0", "1.2.3-beta"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert_eq!(Version(1, 2, 3).to_string(), "1.2.3");
        assert!(Version::parse(VERSION).is_some(), "Cargo.toml's version is plain semver");
    }

    #[test]
    fn the_release_server_follows_the_repository() {
        assert_eq!(
            releases_api("https://git.clovercloud.cc/JordyDevrix/ah-cli").as_deref(),
            Some("https://git.clovercloud.cc/api/v1/repos/JordyDevrix/ah-cli/releases")
        );
        assert_eq!(releases_api("https://example.org/me/fork.git/").as_deref(), Some("https://example.org/api/v1/repos/me/fork/releases"));
        assert_eq!(releases_api("https://example.org/just-a-page"), None);
        assert!(releases_api(REPOSITORY).is_some());
    }

    #[test]
    fn a_release_gives_this_platforms_binary_and_checksum() {
        let r = json!({"tag_name": "v0.5.0", "html_url": "https://h/o/r/releases/tag/v0.5.0", "assets": [
            {"name": "ah-0.5.0-x86_64-linux-gnu", "browser_download_url": "https://h/bin"},
            {"name": "ah-0.5.0-x86_64-linux-gnu.sha256", "browser_download_url": "https://h/sum"},
            {"name": "ah-0.5.0-aarch64-apple-darwin", "browser_download_url": "https://h/mac"}
        ]});
        let rel = parse_release(&r, Some("x86_64-linux-gnu")).unwrap();
        assert_eq!(rel.version, Version(0, 5, 0));
        assert_eq!(rel.binary, Some(("https://h/bin".into(), "https://h/sum".into())));
        assert_eq!(parse_release(&r, Some("aarch64-apple-darwin")).unwrap().binary, None, "no checksum, no install");
        assert_eq!(parse_release(&r, None).unwrap().binary, None);
        assert!(parse_release(&json!({"tag_name": "latest"}), None).is_none());
    }

    #[test]
    fn the_release_workflow_builds_every_platform_the_updater_knows() {
        let workflow = include_str!("../.forgejo/workflows/release.yml");
        for platform in ["x86_64-linux-gnu", "aarch64-apple-darwin", "x86_64-apple-darwin"] {
            assert!(workflow.contains(platform), "release.yml publishes ah-<version>-{platform}");
        }
        if let Some(p) = PLATFORM {
            assert!(workflow.contains(p));
        }
    }

    #[test]
    fn checksums_are_read_and_checked() {
        let sum = sha256_hex(b"abc");
        assert_eq!(sum, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(expected_sum(&format!("{}  ah-0.5.0-x86_64-linux-gnu\n", sum.to_uppercase())), Some(sum));
        assert_eq!(expected_sum("not a checksum"), None);
        assert_eq!(expected_sum(""), None);
    }

    #[test]
    fn development_builds_are_left_to_cargo() {
        let root = std::env::temp_dir().join(format!("ah-update-test-{}", std::process::id()));
        fs::create_dir_all(root.join("target/release")).unwrap();
        fs::write(root.join("Cargo.toml"), "").unwrap();
        assert!(is_dev_build(&root.join("target/release/ah")));
        assert!(!is_dev_build(&root.join("bin/ah")));
        assert!(!is_dev_build(Path::new("/usr/local/bin/ah")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checks_happen_daily_and_failures_retry_hourly() {
        let now = 10_000_000.0;
        assert!(check_due(&json!({}), now));
        assert!(!check_due(&json!({"checked": now - 3600.0, "tried": now - 3600.0}), now));
        assert!(check_due(&json!({"checked": now - CHECK_EVERY, "tried": now - CHECK_EVERY}), now));
        assert!(!check_due(&json!({"checked": 0.0, "tried": now - 60.0}), now), "a failed check waits an hour");
        assert!(check_due(&json!({"checked": 0.0, "tried": now - RETRY_AFTER}), now));
        // an install that was cut short is tried again an hour later, without waiting for the next daily check
        let v = |s| Version::parse(s).unwrap();
        let found = json!({"checked": now - 60.0, "tried": now - RETRY_AFTER, "latest": "0.6.0"});
        assert!(install_due(&found, v("0.5.0"), true, now));
        assert!(!install_due(&found, v("0.5.0"), false, now), "not with automatic updates off");
        assert!(!install_due(&found, v("0.6.0"), true, now), "not when it's already running");
        assert!(!install_due(&json!({"latest": "0.6.0", "installed": "0.6.0", "tried": 0.0}), v("0.5.0"), true, now), "not twice");
        assert!(!install_due(&json!({"latest": "0.6.0", "tried": now - 60.0}), v("0.5.0"), true, now), "not right after a try");
    }

    #[test]
    fn leftovers_of_cut_short_updates_are_removed() {
        let dir = std::env::temp_dir().join(format!("ah-update-left-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (old, fresh, other) = (dir.join(".ah-update-1"), dir.join(".ah-update-2"), dir.join("ah"));
        for f in [&old, &fresh, &other] {
            fs::write(f, "x").unwrap();
        }
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        fs::File::options().write(true).open(&old).unwrap().set_modified(hour_ago).unwrap();
        fs::File::options().write(true).open(&other).unwrap().set_modified(hour_ago).unwrap();
        remove_leftovers(&dir);
        assert!(!old.exists(), "an old temp file goes");
        assert!(fresh.exists(), "one being written right now by another update stays");
        assert!(other.exists(), "nothing else is touched");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn notices_say_what_happened() {
        let v = |s| Version::parse(s).unwrap();
        let updated = json!({"installed": "0.5.0", "from": "0.4.0", "latest": "0.5.0"});
        assert_eq!(notice_for(&updated, v("0.5.0"), true), Some(Notice::Updated { from: "0.4.0".into(), to: v("0.5.0") }));
        // installed in the background while this older binary still runs: nothing to say yet
        assert_eq!(notice_for(&updated, v("0.4.0"), true), None);
        let newer = json!({"latest": "0.6.0"});
        assert_eq!(notice_for(&newer, v("0.5.0"), false), Some(Notice::Available { version: v("0.6.0"), auto: false }));
        assert_eq!(notice_for(&newer, v("0.5.0"), true), None, "automatic updates will install it");
        let failed = json!({"latest": "0.6.0", "error": "no space"});
        assert_eq!(notice_for(&failed, v("0.5.0"), true), Some(Notice::Available { version: v("0.6.0"), auto: true }));
        assert_eq!(notice_for(&json!({"latest": "0.5.0"}), v("0.5.0"), false), None, "up to date");
        assert!(strip_text(Notice::Available { version: v("0.6.0"), auto: false }.text("")).contains("ah update"));
    }

    #[test]
    fn the_corner_shows_the_version_and_news() {
        let v = |s| Version::parse(s).unwrap();
        let label = |s: Value, auto| ui::strip(&label_for(&s, v("0.5.1"), auto));
        assert_eq!(label(json!({}), true), "v0.5.1");
        assert_eq!(label(json!({"latest": "0.5.1", "installed": "0.5.1"}), true), "v0.5.1", "up to date");
        assert_eq!(label(json!({"latest": "0.6.0", "installed": "0.6.0"}), true), "v0.5.1 · v0.6.0 installed, restart ah");
        assert_eq!(label(json!({"latest": "0.6.0"}), false), "v0.5.1 · v0.6.0 available: ah update");
        assert_eq!(label(json!({"latest": "0.6.0"}), true), "v0.5.1", "being installed by itself");
        assert_eq!(label(json!({"latest": "0.6.0", "error": "disk full"}), true), "v0.5.1 · v0.6.0 available: ah update");
    }

    fn strip_text(s: String) -> String {
        ui::strip(&s)
    }
}
