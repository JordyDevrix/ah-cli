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

/// Make the browser hand appie://login-exit?code=… back to us.
fn register_url_handler() -> bool {
    if cfg!(target_os = "linux") {
        register_linux()
    } else if cfg!(target_os = "macos") {
        macos::register()
    } else {
        false
    }
}

/// Linux: a hidden .desktop entry that is the default handler for x-scheme-handler/appie.
fn register_linux() -> bool {
    if !which("xdg-mime") {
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

/// macOS: only an app bundle can claim a URL scheme, and it receives the URL as an Apple Event, not as
/// an argument. So build a tiny AppleScript app whose `open location` handler runs
/// `ah login-callback <url>`, declare the `appie` scheme in its Info.plist, sign it ad hoc (editing
/// the plist breaks osacompile's signature, and Apple Silicon refuses unsigned apps), register it with
/// LaunchServices and make it the default handler for appie://.
mod macos {
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub const BUNDLE_ID: &str = "cc.clovercloud.ah-cli.login";
    const LSREGISTER: &str =
        "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
    const PLISTBUDDY: &str = "/usr/libexec/PlistBuddy";

    fn run(cmd: &str, args: &[&str]) -> bool {
        Command::new(cmd).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
    }

    /// An AppleScript string literal.
    fn applescript_string(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn script(exe: &Path) -> String {
        format!(
            "on open location theURL\n\
             \tdo shell script (quoted form of {}) & \" login-callback \" & (quoted form of theURL)\n\
             end open location\n\
             on run\n\
             end run\n",
            applescript_string(&exe.to_string_lossy())
        )
    }

    pub fn register() -> bool {
        let Ok(exe) = std::env::current_exe() else { return false };
        let dir = crate::api::config_dir();
        let app = dir.join("ah-cli login.app");
        let source = dir.join("ah-cli-login.applescript");
        let script = script(&exe);
        // rebuild only when the script (i.e. the path to `ah`) changed
        let fresh = app.join("Contents/Info.plist").exists()
            && std::fs::read_to_string(&source).ok().as_deref() == Some(script.as_str());
        if !fresh {
            if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&source, &script).is_err() {
                return false;
            }
            let _ = std::fs::remove_dir_all(&app);
            let (app_s, src_s) = (app.to_string_lossy().into_owned(), source.to_string_lossy().into_owned());
            if !run("osacompile", &["-o", &app_s, &src_s]) {
                return false;
            }
            let plist = app.join("Contents/Info.plist").to_string_lossy().into_owned();
            let edit = |cmd: &str| run(PLISTBUDDY, &["-c", cmd, &plist]);
            for key in ["CFBundleIdentifier", "CFBundleURLTypes", "LSUIElement"] {
                edit(&format!("Delete :{key}")); // may not exist yet
            }
            let ok = edit(&format!("Add :CFBundleIdentifier string {BUNDLE_ID}"))
                && edit("Add :LSUIElement bool true") // no Dock icon
                && edit("Add :CFBundleURLTypes array")
                && edit("Add :CFBundleURLTypes:0 dict")
                && edit("Add :CFBundleURLTypes:0:CFBundleURLName string ah-cli login")
                && edit("Add :CFBundleURLTypes:0:CFBundleURLSchemes array")
                && edit("Add :CFBundleURLTypes:0:CFBundleURLSchemes:0 string appie");
            if !ok {
                return false;
            }
            run("codesign", &["--force", "--deep", "--sign", "-", &app_s]);
        }
        let app_s = app.to_string_lossy().into_owned();
        run(LSREGISTER, &["-f", &app_s]);
        set_default_handler("appie", BUNDLE_ID)
    }

    /// The two frameworks are loaded when needed, not linked: that keeps the binary buildable on Linux for
    /// macOS without Apple's SDK (Rust's standard library loads CoreFoundation the same way).
    #[cfg(target_os = "macos")]
    fn set_default_handler(scheme: &str, bundle_id: &str) -> bool {
        use std::ffi::{CStr, CString, c_char, c_void};
        type CFStringRef = *const c_void;
        type CreateString = unsafe extern "C" fn(*const c_void, *const c_char, u32) -> CFStringRef;
        type Release = unsafe extern "C" fn(*const c_void);
        type SetHandler = unsafe extern "C" fn(CFStringRef, CFStringRef) -> i32;
        const UTF8: u32 = 0x0800_0100;
        const CORE_FOUNDATION: &CStr = c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation";
        const CORE_SERVICES: &CStr = c"/System/Library/Frameworks/CoreServices.framework/CoreServices";

        /// A function from a framework, or None when it isn't there.
        unsafe fn function(framework: &CStr, name: &CStr) -> Option<*mut c_void> {
            let lib = unsafe { libc::dlopen(framework.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if lib.is_null() {
                return None;
            }
            // the framework stays loaded: it's a system library, already in every process's shared cache
            let f = unsafe { libc::dlsym(lib, name.as_ptr()) };
            (!f.is_null()).then_some(f)
        }

        let (Ok(scheme), Ok(bundle)) = (CString::new(scheme), CString::new(bundle_id)) else { return false };
        unsafe {
            let (Some(create), Some(release), Some(set)) = (
                function(CORE_FOUNDATION, c"CFStringCreateWithCString"),
                function(CORE_FOUNDATION, c"CFRelease"),
                function(CORE_SERVICES, c"LSSetDefaultHandlerForURLScheme"),
            ) else {
                return false;
            };
            let create: CreateString = std::mem::transmute(create);
            let release: Release = std::mem::transmute(release);
            let set: SetHandler = std::mem::transmute(set);
            let s = create(std::ptr::null(), scheme.as_ptr(), UTF8);
            let b = create(std::ptr::null(), bundle.as_ptr(), UTF8);
            let status = if s.is_null() || b.is_null() { -1 } else { set(s, b) };
            for cf in [s, b] {
                if !cf.is_null() {
                    release(cf);
                }
            }
            status == 0
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn set_default_handler(_scheme: &str, _bundle_id: &str) -> bool {
        false
    }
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
            steps.push(String::new());
            steps.push("You log in on AH's own site; ah never sees your password, only the login code.".into());
            steps.push(crate::UNOFFICIAL.to_string() + ".");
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

#[cfg(test)]
mod tests {
    #[test]
    fn macos_handler_script_quotes_the_path() {
        let s = super::macos::script(std::path::Path::new("/Users/jo \"x\"/.cargo/bin/ah"));
        assert!(s.starts_with("on open location theURL\n"));
        assert!(s.contains(r#"do shell script (quoted form of "/Users/jo \"x\"/.cargo/bin/ah") & " login-callback " & (quoted form of theURL)"#));
        assert!(s.contains("end open location"));
    }
}
