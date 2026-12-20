//! Account login via AH's OAuth flow (redirects to appie://login-exit?code=…).

use std::fs;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::api;
use crate::commands::with_spinner;
use crate::ui::{self, BOLD, DIM, GREEN, c};
use crate::{CmdResult, fail};

const DESKTOP_NAME: &str = "ah-cli-login.desktop";

fn callback_file() -> PathBuf {
    api::cache_dir().join("login-callback")
}

fn which(cmd: &str) -> bool {
    Command::new("sh").args(["-c", &format!("command -v {cmd}")]).stdout(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Make the browser hand appie://login-exit?code=… back to us (Linux desktops).
fn register_url_handler() -> bool {
    if !cfg!(target_os = "linux") || !which("xdg-mime") {
        return false;
    }
    let Some(apps) = dirs::data_dir().map(|d| d.join("applications")) else { return false };
    let Ok(exe) = std::env::current_exe() else { return false };
    let content = format!(
        "[Desktop Entry]\nType=Application\nName=ah-cli login\nNoDisplay=true\nTerminal=false\n\
         Exec=\"{}\" login-callback %u\nMimeType=x-scheme-handler/appie;\n",
        exe.display()
    );
    let desktop = apps.join(DESKTOP_NAME);
    if fs::create_dir_all(&apps).is_err() {
        return false;
    }
    if fs::read_to_string(&desktop).ok().as_deref() != Some(content.as_str()) && fs::write(&desktop, content).is_err() {
        return false;
    }
    let ok = Command::new("xdg-mime")
        .args(["default", DESKTOP_NAME, "x-scheme-handler/appie"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok && which("update-desktop-database") {
        let _ = Command::new("update-desktop-database").arg(&apps).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    ok
}

/// Is a line waiting on stdin? Checked with select(), not a reader thread (which would be left
/// behind to steal later input) and not poll() (which doesn't work on terminals on macOS).
#[cfg(unix)]
fn stdin_ready(timeout: Duration) -> bool {
    unsafe {
        let mut set: libc::fd_set = std::mem::zeroed();
        libc::FD_ZERO(&mut set);
        libc::FD_SET(libc::STDIN_FILENO, &mut set);
        let mut tv = libc::timeval {
            tv_sec: timeout.as_secs() as libc::time_t,
            tv_usec: timeout.subsec_micros() as libc::suseconds_t,
        };
        libc::select(libc::STDIN_FILENO + 1, &mut set, std::ptr::null_mut(), std::ptr::null_mut(), &mut tv) > 0
    }
}

#[cfg(not(unix))]
fn stdin_ready(_timeout: Duration) -> bool {
    true
}

fn wait_for_code(timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    let stdin = std::io::stdin();
    while Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(callback_file()) {
            let _ = fs::remove_file(callback_file());
            if let Some(code) = api::extract_code(&text) {
                println!("{} Got the login code from your browser.", c("✓", GREEN));
                return Some(code);
            }
        }
        if !stdin_ready(Duration::from_millis(500)) {
            continue;
        }
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).ok()? == 0 {
            return None; // EOF
        }
        if line.trim().is_empty() {
            continue;
        }
        match api::extract_code(&line) {
            Some(code) => return Some(code),
            None => ui::warn("That doesn't look like a code or a URL containing code=… Try again:"),
        }
    }
    None
}

pub fn login(code: Option<String>, no_browser: bool, no_handler: bool) -> CmdResult {
    let code = match code {
        Some(c) => api::extract_code(&c).unwrap_or(c),
        None => {
            let handler = !no_handler && register_url_handler();
            let _ = fs::remove_file(callback_file());
            let mut steps = vec![
                "1. Log in with your AH account in the browser (URL below).".to_string(),
                format!("2. AH then redirects to an {} link.", c("appie://login-exit?code=…", BOLD)),
            ];
            if handler {
                steps.push("   ah is registered for those links: when the browser asks to open it, allow it".into());
                steps.push("   and this terminal continues by itself.".into());
            }
            steps.push("   Otherwise: open DevTools (F12) → Network before logging in, find the request to".into());
            steps.push(format!("   {} and paste it (or just the code) here.", c("appie://login-exit?code=…", BOLD)));
            print!("{}", ui::panel(&steps, Some("Log in to Albert Heijn")));
            println!("{}", ui::link(api::LOGIN_URL, api::LOGIN_URL));
            if !no_browser {
                let _ = open::that_detached(api::LOGIN_URL);
            }
            println!("{}", c("Waiting… paste the code/URL and press Enter (Ctrl+C to cancel)", DIM));
            match wait_for_code(Duration::from_secs(600)) {
                Some(code) => code,
                None => return Err(fail("Login cancelled.")),
            }
        }
    };
    if let Err(e) = with_spinner("Logging in…", || api::exchange_code(&code)) {
        return Err(fail(&format!("Login failed: {e}. Codes are single-use and expire quickly; try again.")));
    }
    let name = api::member().map(|m| api::member_name(&m)).unwrap_or_default();
    if name.is_empty() {
        ui::success("Logged in.");
    } else {
        ui::success(&format!("Logged in as {}.", c(&name, BOLD)));
    }
    Ok(())
}

pub fn callback(url: &str) -> CmdResult {
    api::write_private(&callback_file(), url).map_err(|e| fail(&e.to_string()))
}

pub fn whoami() -> CmdResult {
    if !api::is_logged_in() {
        ui::info(&format!("Not logged in (using an anonymous session). Run {}.", c("ah login", BOLD)));
        return Ok(());
    }
    let Some(m) = api::member() else {
        return Err(fail("Your session is no longer valid. Run `ah login`."));
    };
    let name = api::member_name(&m);
    let email = m["emailAddress"].as_str().map(|e| format!(" <{e}>")).unwrap_or_default();
    println!(
        "{} Logged in as {}{email}",
        c("●", GREEN),
        c(if name.is_empty() { m["id"].to_string() } else { name }, BOLD)
    );
    Ok(())
}
