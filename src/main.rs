//! ah – an unofficial Albert Heijn client for the terminal. A solo project: not made, maintained,
//! endorsed or sponsored by Albert Heijn.

mod api;
mod app;
mod map;
mod update;
mod barcode;
mod cache;
mod commands;
mod complete;
mod job;
mod login;
mod shell;
mod splash;
mod tui;
mod ui;

use clap::builder::styling::{Ansi256Color, AnsiColor, Color, Style, Styles};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::engine::ArgValueCompleter;

/// Shown in `ah --help`, the shell's welcome and the login steps.
pub const UNOFFICIAL: &str = "Unofficial solo project, not made, maintained or sponsored by Albert Heijn";

const AFTER_HELP: &str = "Run `ah` without arguments for the full-screen app (keys: 1–9 views, : commands, ? help). Shell completion: `ah completion --install`.\n\n\
ah-cli is an unofficial solo project. It is not made, maintained, endorsed or sponsored by Albert Heijn \
and is not affiliated with Albert Heijn B.V. or Ahold Delhaize. \"Albert Heijn\" and \"AH\" are their trademarks. \
Licensed under the AGPL-3.0-or-later.";

fn styles() -> Styles {
    let blue = Style::new().bold().fg_color(Some(Color::Ansi256(Ansi256Color(38))));
    Styles::styled()
        .header(blue)
        .usage(blue)
        .literal(Style::new().bold())
        .placeholder(Style::new().fg_color(Some(Color::Ansi(AnsiColor::BrightBlack))))
        .valid(Style::new().bold().fg_color(Some(Color::Ansi256(Ansi256Color(208)))))
        .error(Style::new().bold().fg_color(Some(Color::Ansi(AnsiColor::Red))))
}

#[derive(Parser)]
#[command(
    name = "ah",
    version,
    about = "Unofficial Albert Heijn client: search products, browse offers and manage your cart.",
    after_help = AFTER_HELP,
    styles = styles(),
    max_term_width = 110,
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Option<Cmd>,
    /// Ask AH again instead of using cached results (they're kept for up to an hour, until the next
    /// bonus week for prices and offers)
    #[arg(long, global = true)]
    pub fresh: bool,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Search products (interactive paging in a terminal)
    #[command(alias = "s")]
    Search(SearchArgs),
    /// Show everything about one product
    Product {
        /// Product id (shown in search results)
        #[arg(value_name = "ID")]
        id: u64,
        /// Open the product page in your browser
        #[arg(short, long)]
        open: bool,
        /// Print raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Browse this week's bonus offers
    #[command(alias = "b")]
    Bonus(BonusArgs),
    /// Products you bought before ("Eerder gekocht"), to buy again (needs a login)
    #[command(aliases = ["history", "eerder"])]
    Bought {
        /// Page to show
        #[arg(short, long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
        page: u64,
        /// Products per page
        #[arg(short = 'n', long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(1..=100))]
        size: u64,
        /// Print raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Search Allerhande recipes, or show one by id with its ingredients and steps
    #[command(alias = "recipes")]
    Recipe {
        /// What to cook ("lasagne", "kip curry"), or a recipe id
        #[arg(required = true)]
        query: Vec<String>,
        /// Print raw JSON
        #[arg(long)]
        json: bool,
    },
    /// AH stores near a postal code, with opening hours
    #[command(alias = "stores")]
    Store {
        /// Dutch postal code, e.g. 3584AA (remembered for next time)
        #[arg(value_name = "POSTAL_CODE")]
        postal_code: Option<String>,
        /// Stores to show
        #[arg(short = 'n', long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=50))]
        size: u64,
        /// Forget the remembered postal code
        #[arg(long)]
        forget: bool,
        /// Print raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Every AH store on a map of the Netherlands: zoom with + and - or the mouse wheel, / to find a place
    #[command(alias = "kaart")]
    Map {
        /// A town, street, postal code or store to start at, e.g. utrecht or 3584AA
        place: Vec<String>,
    },
    /// List product categories and their ids (for `search -c`)
    Categories {
        /// Only categories with matches for this search
        #[arg(add = ArgValueCompleter::new(complete::query))]
        query: Vec<String>,
        /// Print raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Show search suggestions for some text
    Suggest {
        /// Start of a product name
        #[arg(required = true, add = ArgValueCompleter::new(complete::query))]
        text: Vec<String>,
    },
    /// View and change your shopping cart
    #[command(alias = "c")]
    Cart(CartArgs),
    /// Log in with your AH account (needed to use your own cart)
    Login {
        /// Login code, or the full appie://login-exit?code=… URL
        #[arg(long)]
        code: Option<String>,
        /// Print the URL instead of opening a browser
        #[arg(long)]
        no_browser: bool,
        /// Don't register the appie:// link handler
        #[arg(long)]
        no_handler: bool,
    },
    /// Receives appie://login-exit?code=… from the browser
    #[command(hide = true)]
    LoginCallback { url: String },
    /// Show your Bonuskaart as a barcode, to scan at the till
    #[command(alias = "bonuskaart")]
    Card {
        /// Use this card number (13 digits, on the back of the card); it is remembered
        #[arg(long, value_name = "NUMBER")]
        number: Option<String>,
        /// Forget the card number kept on this machine
        #[arg(long)]
        forget: bool,
    },
    /// Forget your login (and card number) on this machine
    Logout,
    /// Show who you're logged in as
    Whoami,
    /// Print or install shell completion (commands, --options and product names)
    Completion {
        /// Shell (detected from $SHELL when omitted)
        shell: Option<ShellKind>,
        /// Install into your shell's config
        #[arg(long)]
        install: bool,
    },
    /// The full-screen app (same as `ah` with no arguments)
    #[command(visible_alias = "ui", hide = true)]
    Shell,
    /// Update ah to the newest release (automatic updates are on unless turned off)
    #[command(alias = "upgrade")]
    Update {
        /// Only say whether there is a newer release
        #[arg(long, conflicts_with = "auto")]
        check: bool,
        /// Turn automatic updates on or off
        #[arg(long, value_name = "on|off", value_parser = ["on", "off"])]
        auto: Option<String>,
        /// The daily check and install, as ah starts it by itself (silent)
        #[arg(long, hide = true, conflicts_with_all = ["check", "auto"])]
        background: bool,
    },
    /// Play the welcome animation
    #[command(hide = true)]
    Splash,
}

#[derive(Args, Clone)]
pub struct SearchArgs {
    /// What to search for
    #[arg(add = ArgValueCompleter::new(complete::query))]
    pub query: Vec<String>,
    /// Results per page
    #[arg(short = 'n', long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=100))]
    pub size: u64,
    /// Page to start at
    #[arg(short, long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    pub page: u64,
    /// Only products with a discount
    #[arg(short, long)]
    pub bonus: bool,
    /// Category id (see `ah categories`)
    #[arg(short, long, add = ArgValueCompleter::new(complete::category))]
    pub category: Option<u64>,
    /// Sort order
    #[arg(short, long, value_enum, default_value_t = Sort::Relevance)]
    pub sort: Sort,
    #[command(flatten)]
    pub diet: Diet,
    /// Print raw JSON (no paging)
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Default)]
pub struct Diet {
    /// Only organic (biologisch)
    #[arg(long)]
    pub organic: bool,
    /// Only vegetarian
    #[arg(long)]
    pub vegetarian: bool,
    /// Only vegan
    #[arg(long)]
    pub vegan: bool,
}

impl Diet {
    pub fn properties(&self) -> Vec<&'static str> {
        let mut v = vec![];
        if self.organic {
            v.push(api::PROP_ORGANIC);
        }
        if self.vegetarian {
            v.push(api::PROP_VEGETARIAN);
        }
        if self.vegan {
            v.push(api::PROP_VEGAN);
        }
        v
    }
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sort {
    Relevance,
    Price,
    PriceDesc,
    UnitPrice,
    Name,
}

#[derive(Args)]
pub struct BonusArgs {
    /// Filter offers by text
    pub text: Vec<String>,
    /// Bonus category id
    #[arg(short, long, add = ArgValueCompleter::new(complete::bonus_category))]
    pub category: Option<String>,
    /// Offers per page
    #[arg(short = 'n', long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(1..=100))]
    pub size: u64,
    /// Also show Etos/Gall, free-delivery deals and 'Feestfavoriet' labels
    #[arg(short, long)]
    pub all: bool,
    /// Only your own offers: your personal offers and the products you buy that are on offer (needs a login)
    #[arg(short, long, conflicts_with = "all")]
    pub mine: bool,
    /// List bonus categories and exit
    #[arg(long)]
    pub categories: bool,
    /// Print raw JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct CartArgs {
    #[command(subcommand)]
    pub cmd: Option<CartCmd>,
    /// Print raw JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum CartCmd {
    /// Show the cart (editable when run in a terminal)
    #[command(alias = "ls")]
    Show {
        /// Print raw JSON
        #[arg(long)]
        json: bool,
    },
    /// Add products: `ah cart add brood --bonus`, `ah cart add 2x melk, kaas`, `ah cart add 1607`
    #[command(alias = "a")]
    Add {
        /// Product id or search text. Separate several with commas; prefix '2x' or suffix 'x2' for quantity
        #[arg(required = true, add = ArgValueCompleter::new(complete::query))]
        item: Vec<String>,
        /// How many to add
        #[arg(short, long, default_value_t = 1, value_parser = clap::value_parser!(i64).range(1..))]
        quantity: i64,
        /// Prefer products with a discount
        #[arg(short, long)]
        bonus: bool,
        /// Choose from the results instead of taking the best match
        #[arg(short = 'i', long)]
        pick: bool,
        #[command(flatten)]
        diet: Diet,
    },
    /// Remove an item (or some of it) from the cart
    #[command(alias = "rm")]
    Remove {
        /// Product id, row number or part of the name
        #[arg(add = ArgValueCompleter::new(complete::cart_item))]
        target: String,
        /// Remove only this many
        #[arg(short, long, value_parser = clap::value_parser!(i64).range(1..))]
        quantity: Option<i64>,
    },
    /// Set the quantity of a cart item (or of any product id)
    Set {
        /// Product id, row number or part of the name
        #[arg(add = ArgValueCompleter::new(complete::cart_item))]
        target: String,
        /// New quantity (0 removes)
        #[arg(value_parser = clap::value_parser!(i64).range(0..))]
        quantity: i64,
    },
    /// Empty the cart
    Clear {
        /// Don't ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Open your cart on ah.nl to check out
    Open,
}

#[derive(ValueEnum, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
}

/// Exit status of a command; the message has already been printed.
pub struct Exit(pub i32);

impl From<api::ApiError> for Exit {
    fn from(e: api::ApiError) -> Self {
        ui::error(&e.to_string());
        Exit(1)
    }
}

pub type CmdResult = Result<(), Exit>;

pub fn fail(msg: &str) -> Exit {
    ui::error(msg);
    Exit(1)
}

pub fn run(cli: Cli) -> CmdResult {
    use commands as c;
    cache::set_fresh(cli.fresh);
    match cli.cmd {
        None => {
            if shell::interactive() {
                app::run(app::View::Home)
            } else {
                Cli::command().print_help().ok();
                Ok(())
            }
        }
        Some(Cmd::Search(a)) => c::search(a),
        Some(Cmd::Product { id, open, json }) => c::product(id, open, json),
        Some(Cmd::Bonus(a)) => c::bonus(a),
        Some(Cmd::Categories { query, json }) => c::categories(&query.join(" "), json),
        Some(Cmd::Bought { page, size, json }) => c::bought(page, size, json),
        Some(Cmd::Recipe { query, json }) => c::recipe(&query.join(" "), json),
        Some(Cmd::Store { postal_code, size, forget, json }) => c::store(postal_code, size, forget, json),
        Some(Cmd::Map { place }) => c::map(place.join(" ")),
        Some(Cmd::Suggest { text }) => {
            for s in api::suggestions(&text.join(" "), 10.0) {
                println!("{s}");
            }
            Ok(())
        }
        Some(Cmd::Cart(a)) => match a.cmd {
            None => c::cart_show(a.json),
            Some(CartCmd::Show { json }) => c::cart_show(json),
            Some(CartCmd::Add { item, quantity, bonus, pick, diet }) => {
                c::cart_add(&item.join(" "), quantity, bonus, pick, &diet.properties()).map(|_| ())
            }
            Some(CartCmd::Remove { target, quantity }) => c::cart_remove(&target, quantity),
            Some(CartCmd::Set { target, quantity }) => c::cart_set(&target, quantity),
            Some(CartCmd::Clear { yes }) => c::cart_clear(yes),
            Some(CartCmd::Open) => {
                let _ = open::that("https://www.ah.nl/mijnlijst");
                Ok(())
            }
        },
        Some(Cmd::Login { code, no_browser, no_handler }) => login::login(code, no_browser, no_handler),
        Some(Cmd::LoginCallback { url }) => login::callback(&url),
        Some(Cmd::Logout) => {
            api::logout();
            ui::success("Logged out.");
            Ok(())
        }
        Some(Cmd::Whoami) => login::whoami(),
        Some(Cmd::Card { number, forget }) => c::card(number, forget),
        Some(Cmd::Completion { shell, install }) => complete::completion_cmd(shell, install),
        Some(Cmd::Shell) => app::run(app::View::Home),
        Some(Cmd::Update { check, auto, background }) => update::command(check, auto.map(|a| a == "on"), background),
        Some(Cmd::Splash) => {
            splash::play();
            Ok(())
        }
    }
}

fn main() {
    // TLS for api.ah.nl; ureq is built without a default crypto backend (see Cargo.toml).
    // `ring` is deprecated only for lacking post-quantum key exchange, which this tool doesn't need.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    let cli = Cli::parse();
    // look for a new release now and then, in the background (not while updating, logging in or completing)
    if !matches!(cli.cmd, Some(Cmd::Update { .. } | Cmd::LoginCallback { .. } | Cmd::Completion { .. })) {
        update::background();
    }
    let background = matches!(cli.cmd, Some(Cmd::Update { background: true, .. }));
    let result = run(cli);
    if background {
        return; // silent, whatever happened
    }
    // a plain command's update news goes to the terminal afterwards; the app shows it on its home screen
    if std::io::IsTerminal::is_terminal(&std::io::stderr())
        && let Some(n) = update::notice()
    {
        eprintln!("{n}");
    }
    if let Err(Exit(code)) = result {
        std::process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("ah").chain(args.iter().copied()))
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_commands_and_aliases() {
        assert!(parse(&[]).unwrap().cmd.is_none());
        assert!(matches!(parse(&["s", "kaas"]).unwrap().cmd, Some(Cmd::Search(_))));
        assert!(matches!(parse(&["b"]).unwrap().cmd, Some(Cmd::Bonus(_))));
        assert!(matches!(parse(&["product", "1607", "--json"]).unwrap().cmd, Some(Cmd::Product { id: 1607, json: true, .. })));
        assert!(matches!(parse(&["logout"]).unwrap().cmd, Some(Cmd::Logout)));
        assert!(matches!(parse(&["bonuskaart"]).unwrap().cmd, Some(Cmd::Card { number: None, forget: false })));
        assert!(matches!(parse(&["history"]).unwrap().cmd, Some(Cmd::Bought { page: 1, size: 15, json: false })));
        assert!(matches!(parse(&["recipes", "kip", "curry"]).unwrap().cmd, Some(Cmd::Recipe { .. })));
        assert!(matches!(parse(&["stores", "3584AA", "-n", "3"]).unwrap().cmd, Some(Cmd::Store { size: 3, .. })));
        assert!(matches!(parse(&["kaart", "den", "haag"]).unwrap().cmd, Some(Cmd::Map { place }) if place == ["den", "haag"]));
        assert!(matches!(parse(&["upgrade", "--check"]).unwrap().cmd, Some(Cmd::Update { check: true, auto: None, background: false })));
        assert!(matches!(parse(&["update", "--auto", "off"]).unwrap().cmd, Some(Cmd::Update { auto: Some(a), .. }) if a == "off"));
        assert!(parse(&["update", "--auto", "maybe"]).is_err());
        assert!(parse(&["update", "--check", "--auto", "on"]).is_err());
        match parse(&["bonus", "--mine"]).unwrap().cmd {
            Some(Cmd::Bonus(a)) => assert!(a.mine && !a.all),
            _ => panic!("expected bonus"),
        }
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(&["product", "abc"]).is_err());
        assert!(parse(&["search", "kaas", "--sort", "cheapest"]).is_err());
        assert!(parse(&["cart", "set", "melk", "-1"]).is_err());
        assert!(parse(&["cart", "remove", "melk", "-q", "0"]).is_err());
        assert!(parse(&["suggest"]).is_err());
        assert!(parse(&["recipe"]).is_err(), "a recipe needs a text or id");
        assert!(parse(&["bonus", "--mine", "--all"]).is_err(), "--mine and --all conflict");
        assert!(parse(&["frobnicate"]).is_err());
    }

    #[test]
    fn help_carries_the_disclaimer_and_license() {
        let help = Cli::command().render_long_help().to_string();
        assert!(help.contains("not made, maintained, endorsed or sponsored by Albert"));
        assert!(help.contains("AGPL-3.0-or-later"));
        assert!(help.contains("Unofficial"));
    }
}
