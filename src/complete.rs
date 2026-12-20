//! Shell completion: dynamic value completers (product names, categories, cart items) and `ah completion`.

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use clap_complete::engine::CompletionCandidate;
use serde_json::{Value, json};

use crate::api::{self, Category};
use crate::{CmdResult, ShellKind, fail, ui};

// ------------------------------------------------------------------------- caches

fn cached(name: &str, ttl: f64, fetch: impl FnOnce() -> api::Result<Vec<Category>>) -> Vec<Category> {
    let path = api::cache_dir().join(format!("{name}.json"));
    let fresh = fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs_f64() < ttl);
    let parse = |v: Value| -> Vec<Category> {
        v.as_array()
            .into_iter()
            .flatten()
            .map(|c| Category {
                id: c["id"].as_str().map(str::to_string).unwrap_or_else(|| c["id"].to_string()),
                // older caches used "title"
                name: c["name"].as_str().or(c["title"].as_str()).unwrap_or("").to_string(),
                count: c["count"].as_u64(),
            })
            .filter(|c| !c.name.is_empty())
            .collect()
    };
    if fresh {
        if let Some(v) = fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()) {
            return parse(v);
        }
    }
    match fetch() {
        Ok(cats) => {
            let v: Vec<Value> = cats.iter().map(|c| json!({"id": c.id, "name": c.name, "count": c.count})).collect();
            let _ = fs::create_dir_all(api::cache_dir());
            let _ = fs::write(&path, Value::from(v).to_string());
            cats
        }
        Err(_) => vec![],
    }
}

pub fn cached_categories() -> Vec<Category> {
    cached("categories", 86400.0, || api::categories(""))
}

pub fn cached_bonus_categories() -> Vec<Category> {
    cached("bonus-categories", 6.0 * 3600.0, api::bonus_categories)
}

// ------------------------------------------------------------------------- product name suggestions

/// Complete the current word of a product query using AH's search suggestions.
pub fn suggest_words(prefix: &[String], incomplete: &str) -> Vec<String> {
    let phrase = prefix.iter().map(String::as_str).chain([incomplete]).collect::<Vec<_>>().join(" ");
    let phrase = phrase.trim();
    if phrase.chars().count() < 2 {
        return vec![];
    }
    let n = prefix.len();
    let inc = incomplete.to_lowercase();
    let mut out: Vec<String> = vec![];
    for s in api::suggestions(&phrase.to_lowercase(), 2.0) {
        let words: Vec<&str> = s.split_whitespace().collect();
        if let Some(w) = words.get(n) {
            if w.to_lowercase().starts_with(&inc) && !out.iter().any(|o| o == w) {
                out.push(w.to_string());
            }
        }
    }
    out
}

/// Options whose next word is a value (so it's not part of the product query).
const VALUE_OPTS: &[&str] = &["-n", "--size", "-p", "--page", "-c", "--category", "-s", "--sort", "-q", "--quantity"];

/// Query words typed before the cursor, read from the command line clap's completion engine was given.
fn previous_query_words() -> Vec<String> {
    let args: Vec<String> = std::env::args().collect();
    let Some(dd) = args.iter().position(|a| a == "--") else { return vec![] };
    let words = &args[dd + 1..];
    let cursor = std::env::var("_CLAP_COMPLETE_INDEX").ok().and_then(|i| i.parse::<usize>().ok()).unwrap_or(words.len().saturating_sub(1));
    let before = &words[..cursor.min(words.len())];
    // drop program name and subcommands (search, cart add, …)
    let start = before
        .iter()
        .position(|w| matches!(w.as_str(), "search" | "s" | "add" | "a" | "categories" | "suggest"))
        .map(|i| i + 1)
        .unwrap_or(before.len());
    let mut out = vec![];
    let mut skip = false;
    for w in &before[start..] {
        if skip {
            skip = false;
            continue;
        }
        if VALUE_OPTS.contains(&w.as_str()) {
            skip = true;
            continue;
        }
        if w.starts_with('-') {
            continue;
        }
        out.push(w.clone());
    }
    // only the last comma-separated item (cart add 2x melk, kaas)
    let joined = out.join(" ");
    let last = joined.rsplit(',').next().unwrap_or("");
    last.split_whitespace()
        .filter(|w| !regex::Regex::new(r"^(\d+[x×]?|[x×]\d+)$").unwrap().is_match(w))
        .map(str::to_string)
        .collect()
}

pub fn query(current: &OsStr) -> Vec<CompletionCandidate> {
    let inc = current.to_string_lossy();
    suggest_words(&previous_query_words(), &inc).into_iter().map(CompletionCandidate::new).collect()
}

pub fn category_matches(inc: &str) -> Vec<(String, String)> {
    let inc = inc.to_lowercase();
    let mut cats = cached_categories();
    cats.sort_by(|a, b| a.name.cmp(&b.name));
    cats.into_iter()
        .filter(|c| c.id.starts_with(&inc) || c.name.to_lowercase().contains(&inc))
        .map(|c| (c.id, c.name))
        .collect()
}

pub fn bonus_category_matches(inc: &str) -> Vec<(String, String)> {
    cached_bonus_categories().into_iter().filter(|c| c.id.starts_with(&inc.to_lowercase())).map(|c| (c.id, c.name)).collect()
}

pub fn cart_item_matches(inc: &str) -> Vec<(String, String)> {
    let Ok(b) = api::basket() else { return vec![] };
    b["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|it| (it["id"].to_string(), it["product"]["title"].as_str().unwrap_or("").to_string()))
        .filter(|(id, _)| id.starts_with(inc))
        .collect()
}

fn candidates(v: Vec<(String, String)>) -> Vec<CompletionCandidate> {
    v.into_iter().map(|(val, help)| CompletionCandidate::new(val).help(Some(help.into()))).collect()
}

pub fn category(current: &OsStr) -> Vec<CompletionCandidate> {
    candidates(category_matches(&current.to_string_lossy()))
}

pub fn bonus_category(current: &OsStr) -> Vec<CompletionCandidate> {
    candidates(bonus_category_matches(&current.to_string_lossy()))
}

pub fn cart_item(current: &OsStr) -> Vec<CompletionCandidate> {
    candidates(cart_item_matches(&current.to_string_lossy()))
}

// ------------------------------------------------------------------------- `ah completion`

fn shell_name(kind: ShellKind) -> &'static str {
    match kind {
        ShellKind::Bash => "bash",
        ShellKind::Zsh => "zsh",
        ShellKind::Fish => "fish",
    }
}

fn detect_shell() -> Option<ShellKind> {
    let sh = std::env::var("SHELL").ok()?;
    match sh.rsplit('/').next()? {
        "bash" => Some(ShellKind::Bash),
        "zsh" => Some(ShellKind::Zsh),
        "fish" => Some(ShellKind::Fish),
        _ => None,
    }
}

/// The registration script clap_complete generates (it calls back into `ah` for every completion).
fn registration_script(shell: &str) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = Command::new(&exe).env("COMPLETE", shell).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

const ZSH_LINE: &str =
    "(( $+functions[compdef] )) || { autoload -Uz compinit && compinit }; source <(COMPLETE=zsh ah)";

fn ensure_line(rc: &PathBuf, line: &str) -> std::io::Result<()> {
    let content = fs::read_to_string(rc).unwrap_or_default();
    if !content.lines().any(|l| l.trim() == line) {
        let sep = if content.is_empty() || content.ends_with('\n') { "" } else { "\n" };
        fs::write(rc, format!("{content}{sep}{line}\n"))?;
    }
    Ok(())
}

pub fn completion_cmd(shell: Option<ShellKind>, install: bool) -> CmdResult {
    let Some(kind) = shell.or_else(detect_shell) else {
        return Err(fail("Could not detect your shell; pass bash, zsh or fish."));
    };
    let name = shell_name(kind);
    if !install {
        let script = registration_script(name).map_err(|e| fail(&e))?;
        print!("{script}");
        return Ok(());
    }
    let res: std::io::Result<PathBuf> = (|| match kind {
        ShellKind::Bash => {
            let path = home().join(".bash_completions").join("ah.sh");
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, registration_script("bash").map_err(std::io::Error::other)?)?;
            // macOS terminals start login shells, which read ~/.bash_profile instead of ~/.bashrc
            let rc = if cfg!(target_os = "macos") { ".bash_profile" } else { ".bashrc" };
            ensure_line(&home().join(rc), &format!("source '{}'", path.display()))?;
            Ok(path)
        }
        ShellKind::Zsh => {
            let rc = home().join(".zshrc");
            // a stock zsh (e.g. macOS's default) hasn't loaded the completion system, so `compdef`
            // would be missing; load it only when nothing (like oh-my-zsh) already has
            ensure_line(&rc, ZSH_LINE)?;
            Ok(rc)
        }
        ShellKind::Fish => {
            let path = dirs::config_dir().unwrap_or_else(|| home().join(".config")).join("fish/completions/ah.fish");
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(&path, "COMPLETE=fish ah | source\n")?;
            Ok(path)
        }
    })();
    match res {
        Ok(path) => {
            ui::success(&format!("Installed {name} completion ({}). Open a new shell to use it.", path.display()));
            Ok(())
        }
        Err(e) => Err(fail(&format!("Installing completion failed: {e}"))),
    }
}
