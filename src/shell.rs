//! Interactive shell and line prompts.

use std::borrow::Cow;
use std::io::{IsTerminal, Write};

use clap::{CommandFactory, Parser};
use rustyline::completion::{Completer, Pair};
use rustyline::highlight::{CmdKind, Highlighter};
use rustyline::hint::{Hinter, HistoryHinter};
use rustyline::history::DefaultHistory;
use rustyline::validate::Validator;
use rustyline::{CompletionType, Config, Context, Editor, Helper};

use crate::api;
use crate::complete;
use crate::ui::{self, BLUE, DIM, c};
use crate::{Cli, CmdResult, run};

pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && std::env::var_os("AH_NO_INTERACTIVE").is_none()
}

pub fn clear_screen() {
    print!("\x1b[2J\x1b[H");
    let _ = std::io::stdout().flush();
}

/// One line of input in a pager, with a hint line above. None on Ctrl-C / Ctrl-D.
pub fn prompt(hints: &str) -> Option<String> {
    println!("{}", c(hints, DIM));
    let mut ed = rustyline::DefaultEditor::new().ok()?;
    ed.readline(&format!("{} ", c("›", BLUE))).ok().map(|l| l.trim().to_string())
}

// ------------------------------------------------------------------------- completion

const BUILTINS: &[(&str, &str)] = &[("exit", "Leave the shell"), ("quit", "Leave the shell"), ("clear", "Clear the screen")];

struct ShellHelper {
    root: clap::Command,
    hinter: HistoryHinter,
}

fn about(cmd: &clap::Command) -> String {
    cmd.get_about().map(|a| a.to_string()).unwrap_or_default()
}

fn pair(value: &str, meta: &str, width: usize) -> Pair {
    let display =
        if meta.is_empty() { value.to_string() } else { format!("{value:<width$}  {}", c(ui::truncate(meta, 60), DIM)) };
    Pair { display, replacement: value.to_string() }
}

fn pairs(items: Vec<(String, String)>) -> Vec<Pair> {
    let w = items.iter().map(|(v, _)| v.len()).max().unwrap_or(0);
    items.iter().map(|(v, m)| pair(v, m, w)).collect()
}

/// Split a line into words like a shell would (quotes respected, roughly).
fn split_words(line: &str) -> Vec<String> {
    let mut words = vec![];
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        match (quote, ch) {
            (Some(q), ch) if ch == q => quote = None,
            (Some(_), ch) => cur.push(ch),
            (None, '"' | '\'') => quote = Some(ch),
            (None, ch) if ch.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            (None, ch) => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

impl ShellHelper {
    fn candidates(&self, line: &str) -> Vec<(String, String)> {
        let mut words = split_words(line);
        if line.is_empty() || line.ends_with(char::is_whitespace) {
            words.push(String::new());
        }
        let inc = words.pop().unwrap_or_default();
        let mut prev: &[String] = &words;
        let mut cmd = &self.root;
        let mut path: Vec<String> = vec![];
        while let Some(w) = prev.first() {
            match cmd.find_subcommand(w) {
                Some(sub) => {
                    path.push(sub.get_name().to_string());
                    cmd = sub;
                    prev = &prev[1..];
                }
                None => break,
            }
        }
        let leaf = path.last().map(String::as_str).unwrap_or("");
        let visible_args = || cmd.get_arguments().filter(|a| !a.is_hide_set() && !a.is_positional());

        // value of an option?
        if let Some(last) = prev.last().filter(|l| l.starts_with('-')) {
            let opt = visible_args().find(|a| {
                a.get_long().is_some_and(|l| *last == format!("--{l}"))
                    || a.get_short().is_some_and(|s| *last == format!("-{s}"))
            });
            if let Some(opt) = opt.filter(|o| o.get_action().takes_values()) {
                return match (leaf, opt.get_id().as_str()) {
                    ("search", "category") => complete::category_matches(&inc),
                    ("bonus", "category") => complete::bonus_category_matches(&inc),
                    _ => opt
                        .get_possible_values()
                        .iter()
                        .filter(|v| !v.is_hide_set() && v.get_name().starts_with(&inc))
                        .map(|v| (v.get_name().to_string(), v.get_help().map(|h| h.to_string()).unwrap_or_default()))
                        .collect(),
                };
            }
        }
        if inc.starts_with('-') {
            let mut out = vec![];
            for a in visible_args() {
                let help = a.get_help().map(|h| h.to_string()).unwrap_or_default();
                if let Some(l) = a.get_long().map(|l| format!("--{l}")).filter(|l| l.starts_with(&inc)) {
                    out.push((l, help.clone()));
                }
                if inc.len() <= 2 {
                    if let Some(s) = a.get_short().map(|s| format!("-{s}")).filter(|s| s.starts_with(&inc) && inc.len() == 2) {
                        out.push((s, help));
                    }
                }
            }
            return out;
        }
        if cmd.has_subcommands() && prev.is_empty() && leaf != "help" {
            let mut out: Vec<(String, String)> = cmd
                .get_subcommands()
                .filter(|s| !s.is_hide_set() && s.get_name().starts_with(&inc))
                .map(|s| (s.get_name().to_string(), about(s)))
                .collect();
            if path.is_empty() {
                out.extend(BUILTINS.iter().filter(|(n, _)| n.starts_with(&inc)).map(|(n, m)| (n.to_string(), m.to_string())));
            }
            return out;
        }
        if leaf == "help" {
            let mut target = &self.root;
            for w in prev {
                if let Some(s) = target.find_subcommand(w) {
                    target = s;
                }
            }
            return target
                .get_subcommands()
                .filter(|s| !s.is_hide_set() && s.get_name() != "help" && s.get_name().starts_with(&inc))
                .map(|s| (s.get_name().to_string(), about(s)))
                .collect();
        }
        match leaf {
            "search" | "add" | "categories" | "suggest" => {
                let mut plain = vec![];
                let mut skip = false;
                for w in prev {
                    if skip {
                        skip = false;
                    } else if ["-n", "--size", "-p", "--page", "-c", "--category", "-s", "--sort", "-q", "--quantity"]
                        .contains(&w.as_str())
                    {
                        skip = true;
                    } else if !w.starts_with('-') {
                        plain.push(w.clone());
                    }
                }
                let joined = plain.join(" ");
                let qty = regex::Regex::new(r"^(\d+[x×]?|[x×]\d+)$").unwrap();
                let last: Vec<String> = joined
                    .rsplit(',')
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .filter(|w| !qty.is_match(w))
                    .map(str::to_string)
                    .collect();
                complete::suggest_words(&last, &inc).into_iter().map(|w| (w, String::new())).collect()
            }
            "remove" | "set" if prev.is_empty() => complete::cart_item_matches(&inc),
            "completion" if prev.is_empty() => {
                ["bash", "zsh", "fish"].iter().filter(|s| s.starts_with(&inc)).map(|s| (s.to_string(), String::new())).collect()
            }
            _ => vec![],
        }
    }
}

impl Completer for ShellHelper {
    type Candidate = Pair;

    fn complete(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> rustyline::Result<(usize, Vec<Pair>)> {
        let before = &line[..pos];
        let start = before.rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
        Ok((start, pairs(self.candidates(before))))
    }
}

impl Hinter for ShellHelper {
    type Hint = String;
    fn hint(&self, line: &str, pos: usize, ctx: &Context<'_>) -> Option<String> {
        self.hinter.hint(line, pos, ctx)
    }
}

impl Highlighter for ShellHelper {
    fn highlight_prompt<'b, 's: 'b, 'p: 'b>(&'s self, prompt: &'p str, _default: bool) -> Cow<'b, str> {
        Cow::Owned(match prompt.split_once(' ') {
            Some((head, rest)) => format!("{} {}", c(head, BLUE), c(rest, DIM)),
            None => prompt.to_string(),
        })
    }

    fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
        Cow::Owned(c(hint, DIM))
    }

    fn highlight_char(&self, _line: &str, _pos: usize, _kind: CmdKind) -> bool {
        false
    }
}

impl Validator for ShellHelper {}
impl Helper for ShellHelper {}

// ------------------------------------------------------------------------- banner

const BANNER: &str = include_str!("../ascii-banner.txt");

/// The shopping cart from ascii-banner.txt (original art, deliberately not AH's logo): blank rows and
/// common indentation trimmed, coloured per character.
fn logo_lines() -> Vec<String> {
    let rows: Vec<&str> = BANNER.lines().map(str::trim_end).collect();
    let first = rows.iter().position(|r| !r.is_empty()).unwrap_or(0);
    let last = rows.iter().rposition(|r| !r.is_empty()).map_or(0, |i| i + 1);
    let rows = &rows[first..last.max(first)];
    let indent = rows.iter().filter(|r| !r.is_empty()).map(|r| r.len() - r.trim_start().len()).min().unwrap_or(0);
    let width = rows.iter().map(|r| r.len().saturating_sub(indent)).max().unwrap_or(0);
    rows.iter()
        .map(|r| {
            let r = format!("{:<width$}", r.get(indent..).unwrap_or(""));
            // colour runs of the same character class: '+' is the blue cart, ';:' the basket's mesh
            let mut out = String::new();
            let mut run = String::new();
            let mut style = "";
            for ch in r.chars() {
                let s = match ch {
                    '+' => BLUE,
                    ';' | ':' => "38;2;110;195;240",
                    '.' => "38;2;190;230;250",
                    _ => "",
                };
                if s != style && !run.is_empty() {
                    out += &if style.is_empty() { std::mem::take(&mut run) } else { c(std::mem::take(&mut run), style) };
                }
                style = s;
                run.push(ch);
            }
            out += &if style.is_empty() { run } else { c(run, style) };
            out
        })
        .collect()
}

fn welcome() -> String {
    let text = [
        format!("{} {}", c("ah-cli", BLUE), c("· groceries in your terminal", ui::BOLD)),
        c("Unofficial solo project: not made,", DIM),
        c("maintained or sponsored by Albert Heijn", DIM),
        String::new(),
        format!("{}  search products", c(format!("{:<22}", "search hagelslag"), ui::BOLD)),
        format!("{}  this week's offers", c(format!("{:<22}", "bonus"), ui::BOLD)),
        format!("{}  add the best deal", c(format!("{:<22}", "cart add brood --bonus"), ui::BOLD)),
        format!("{}  your cart", c(format!("{:<22}", "cart"), ui::BOLD)),
        format!("{}  everything else", c(format!("{:<22}", "help"), ui::BOLD)),
        String::new(),
        c("Tab completes commands, --options and product names", DIM),
        c("● logged in · ○ anonymous · exit or Ctrl-D to leave", DIM),
    ];
    let logo = logo_lines();
    let logo_w = logo.first().map(|l| ui::width(l)).unwrap_or(0);
    let text_w = text.iter().map(|t| ui::width(t)).max().unwrap_or(0);
    let mut out = String::from("\n");
    if logo_w + 4 + text_w <= ui::term_width() {
        let top = logo.len().saturating_sub(text.len()) / 2;
        let blank = " ".repeat(logo_w);
        for i in 0..logo.len().max(top + text.len()) {
            let l = logo.get(i).unwrap_or(&blank);
            let t = i.checked_sub(top).and_then(|j| text.get(j)).map(String::as_str).unwrap_or("");
            out += format!("  {l}  {t}").trim_end();
            out.push('\n');
        }
    } else {
        for l in logo.iter().chain(&[String::new()]).chain(text.iter()) {
            out += &format!("  {l}\n");
        }
    }
    out.push('\n');
    out
}

// ------------------------------------------------------------------------- REPL

fn status() -> String {
    let who = if api::is_logged_in() { "●" } else { "○" };
    match api::basket_summary(4.0) {
        Ok(s) => format!(
            "{who} cart {} · {}",
            s["quantity"].as_i64().unwrap_or(0),
            ui::euro(s["price"]["totalPrice"]["amount"].as_f64())
        ),
        Err(_) => who.to_string(),
    }
}

pub fn repl() -> CmdResult {
    let mut root = Cli::command();
    root.build();
    let config = Config::builder().completion_type(CompletionType::List).auto_add_history(true).build();
    let mut ed: Editor<ShellHelper, DefaultHistory> = match Editor::with_config(config) {
        Ok(e) => e,
        Err(e) => return Err(crate::fail(&e.to_string())),
    };
    ed.set_helper(Some(ShellHelper { root, hinter: HistoryHinter::new() }));
    let history = api::cache_dir().join("history");
    let _ = std::fs::create_dir_all(api::cache_dir());
    let _ = ed.load_history(&history);

    print!("{}", welcome());
    let mut state = status();
    loop {
        let line = match ed.readline(&format!("ah [{state}] › ")) {
            Ok(l) => l,
            Err(rustyline::error::ReadlineError::Interrupted) => continue,
            Err(_) => break,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match line {
            "exit" | "quit" | "q" => break,
            "clear" => {
                clear_screen();
                continue;
            }
            _ => {}
        }
        let mut argv = split_words(line);
        if argv.first().is_some_and(|w| w == "ah") {
            argv.remove(0);
        }
        if argv.first().is_some_and(|w| w == "shell") {
            continue;
        }
        match Cli::try_parse_from(std::iter::once("ah".to_string()).chain(argv)) {
            Ok(cli) if cli.cmd.is_none() => continue,
            Ok(cli) => {
                let _ = run(cli);
            }
            Err(e) => {
                let _ = e.print();
            }
        }
        state = status();
    }
    let _ = ed.save_history(&history);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_words_like_a_shell() {
        assert_eq!(split_words("cart add  2x melk"), ["cart", "add", "2x", "melk"]);
        assert_eq!(split_words(r#"search "volle melk" 'pinda kaas'"#), ["search", "volle melk", "pinda kaas"]);
        assert_eq!(split_words("say \"it's\""), ["say", "it's"]);
        assert!(split_words("   ").is_empty());
    }

    #[test]
    fn banner_is_trimmed_and_rectangular() {
        let logo = logo_lines();
        assert!(logo.len() >= 5);
        let w = ui::width(&logo[0]);
        assert!(logo.iter().all(|l| ui::width(l) == w));
        assert!(!logo.first().unwrap().trim().is_empty() && !logo.last().unwrap().trim().is_empty());
        assert!(logo.iter().any(|l| l.starts_with(|c: char| !c.is_whitespace())), "common indent removed");
    }

    #[test]
    fn welcome_says_it_is_unofficial() {
        let w = ui::strip(&welcome());
        assert!(w.contains("Unofficial solo project"));
        assert!(w.contains("sponsored by Albert Heijn"));
        assert!(w.contains("ah-cli"));
        assert!(w.contains("exit or Ctrl-D"), "no text lines dropped");
    }
}
