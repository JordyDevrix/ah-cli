//! Terminal checks and a plain line prompt, for commands run from your shell.
//! (The full-screen app is in app.rs.)

use std::io::{IsTerminal, Write};

use crate::ui::{BLUE, DIM, c};

/// Both ends are a terminal (and AH_NO_INTERACTIVE isn't set): full-screen views are fine.
pub fn interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && std::env::var_os("AH_NO_INTERACTIVE").is_none()
}

/// One line of input, with a hint line above. None at the end of input.
pub fn prompt(hints: &str) -> Option<String> {
    println!("{}", c(hints, DIM));
    print!("{} ", c("›", BLUE));
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_string()),
    }
}
