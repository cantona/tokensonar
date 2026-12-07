// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

mod config;
mod icons;
mod login;
mod mail;
mod post;
mod provider;
mod render;
mod state;
mod usage;
mod watch;
mod x;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;

use config::{Config, UsageSettings};
use mail::Mailer;
use provider::Provider;
use state::StateStore;
use usage::Profile;
use x::XClient;

static VERBOSE: AtomicBool = AtomicBool::new(false);

pub fn verbose() -> bool {
    VERBOSE.load(Ordering::Relaxed)
}

#[macro_export]
macro_rules! log {
    ($level:literal, $($arg:tt)*) => {
        eprintln!("{} {} {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), $level, format_args!($($arg)*))
    };
}
#[macro_export]
macro_rules! info { ($($arg:tt)*) => { $crate::log!("INFO", $($arg)*) }; }
#[macro_export]
macro_rules! warn { ($($arg:tt)*) => { $crate::log!("WARNING", $($arg)*) }; }
#[macro_export]
macro_rules! error { ($($arg:tt)*) => { $crate::log!("ERROR", $($arg)*) }; }
#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {
        if $crate::verbose() {
            $crate::log!("DEBUG", $($arg)*)
        }
    };
}

const USAGE: &str = "\
Usage:
  tokensonar [watch] [--once | --daemon | --test-email] [--dry-run]
  tokensonar usage [--json] [--no-account] [--provider NAME]... [--profile SPEC]...
  tokensonar profiles [--json] [--provider NAME]... [--profile SPEC]...
  tokensonar login codex|claude [--name NAME] [--code] [--no-browser] [--json]
  tokensonar logout codex|claude [--name NAME]
  tokensonar icons fetch
Common options: [--env-file PATH] [--verbose]

Shows Codex and Claude usage limits, and watches X accounts for news about
limit resets (banked and global), reporting them by email. The GNOME top-bar
extension reads `tokensonar usage --json`.

Commands:
  watch             check the WATCH accounts on X and email reset posts (default;
                    with no command typed, a single round is followed by
                    usage, even if X fails, unless --dry-run)
    --once          run one round and exit (default)
    --daemon        keep running, polling every POLL_INTERVAL_SECONDS
    --test-email    send a test email only
    --dry-run       read and filter posts, but send nothing and keep state unchanged
  usage             print usage windows, banked resets, extra usage and the latest reset post
    --json          print it as JSON
    --no-account    leave out the signed-in account (name, email, organization)
    --provider NAME codex or claude; repeat for both (default: both)
    --profile SPEC  a sign-in directory, PROVIDER:PATH or PROVIDER:NAME=PATH,
                    or a usage file, PROVIDER:NAME=file:PATH; repeatable;
                    replaces the detected ones
  profiles          list the sign-ins usage shows: PROFILES from the settings,
                    else the detected ones (~/.codex*, ~/.claude*, CODEX_HOME,
                    CLAUDE_CONFIG_DIR, and those made with login)
  login             sign in to Codex or Claude in the browser, without their
                    command-line tools; detected like the other sign-ins
    --name NAME     a name for this sign-in (default: connected)
    --code          for a browser that cannot reach this machine: paste a code
                    (Claude) or enter one at a web page (Codex)
    --no-browser    print the address instead of opening the browser
    --json          report progress as JSON lines
  logout            remove a sign-in made with login
  icons fetch       save the official Claude and Codex logos from LobeHub Icons
                    for the GNOME extension to show instead of its own icons;
                    they are trademarks of their owners, for your own use

  --env-file PATH   settings file (default ./.env, else ~/.config/tokensonar/config.env)
  --verbose         show debug logs
  -h, --help        show this help
  -V, --version     show the version";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Watch,
    Usage,
    Profiles,
    Login,
    Logout,
    Icons,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Once,
    Daemon,
    TestEmail,
}

#[derive(Debug)]
struct Args {
    command: Command,
    mode: Mode,
    dry_run: bool,
    json: bool,
    no_account: bool,
    verbose: bool,
    env_file: Option<PathBuf>,
    providers: Vec<Provider>,
    profiles: Vec<Profile>,
    /// The provider `login` and `logout` act on.
    account_provider: Option<Provider>,
    name: Option<String>,
    code: bool,
    no_browser: bool,
    /// `icons fetch`, the one thing `icons` does.
    fetch: bool,
    /// No command was typed: after one watch round, print usage as well.
    then_usage: bool,
}

enum Parsed {
    Run(Args),
    Help,
    Version,
}

impl Command {
    fn name(self) -> &'static str {
        match self {
            Command::Watch => "watch",
            Command::Usage => "usage",
            Command::Profiles => "profiles",
            Command::Login => "login",
            Command::Logout => "logout",
            Command::Icons => "icons",
        }
    }
}

fn parse_args(argv: impl IntoIterator<Item = String>) -> Result<Parsed> {
    let mut iter = argv.into_iter().peekable();
    let command = match iter.peek().map(String::as_str) {
        Some("watch") => Command::Watch,
        Some("usage") => Command::Usage,
        Some("profiles") => Command::Profiles,
        Some("login") => Command::Login,
        Some("logout") => Command::Logout,
        Some("icons") => Command::Icons,
        Some(other) if !other.starts_with('-') => {
            bail!("unknown command {other:?}\n\n{USAGE}")
        }
        _ => Command::Watch,
    };
    let named = iter.peek().is_some_and(|a| !a.starts_with('-'));
    if named {
        iter.next();
    }

    let mut mode = None;
    let mut args = Args {
        command,
        mode: Mode::Once,
        dry_run: false,
        json: false,
        no_account: false,
        verbose: false,
        env_file: None,
        providers: Vec::new(),
        profiles: Vec::new(),
        account_provider: None,
        name: None,
        code: false,
        no_browser: false,
        fetch: false,
        then_usage: false,
    };
    let takes_provider = matches!(command, Command::Login | Command::Logout);
    while let Some(arg) = iter.next() {
        // login and logout name the provider anywhere among the options.
        if takes_provider && !arg.starts_with('-') && args.account_provider.is_none() {
            args.account_provider = Some(Provider::parse(&arg)?);
            continue;
        }
        if command == Command::Icons && arg == "fetch" && !args.fetch {
            args.fetch = true;
            continue;
        }
        use Command::*;
        let allowed: &[Command] = match arg.as_str() {
            "--once" | "--daemon" | "--test-email" | "--dry-run" => &[Watch],
            "--json" => &[Usage, Profiles, Login],
            "--provider" | "--profile" => &[Usage, Profiles],
            "--no-account" => &[Usage],
            "--name" => &[Login, Logout],
            "--code" | "--no-browser" => &[Login],
            _ => &[Watch, Usage, Profiles, Login, Logout, Icons],
        };
        if !allowed.contains(&command) {
            let names: Vec<&str> = allowed.iter().map(|c| c.name()).collect();
            let names = match names.split_last() {
                Some((last, [])) => format!("the {last} command"),
                Some((last, rest)) => {
                    format!("the {} and {last} commands", rest.join(", "))
                }
                None => "no command".to_string(),
            };
            bail!("{arg} only applies to {names}");
        }
        let selected = match arg.as_str() {
            "--once" => Some(Mode::Once),
            "--daemon" => Some(Mode::Daemon),
            "--test-email" => Some(Mode::TestEmail),
            "--dry-run" => {
                args.dry_run = true;
                None
            }
            "--json" => {
                args.json = true;
                None
            }
            "--no-account" => {
                args.no_account = true;
                None
            }
            "--code" => {
                args.code = true;
                None
            }
            "--no-browser" => {
                args.no_browser = true;
                None
            }
            "--name" => {
                let Some(name) = iter.next() else {
                    bail!("--name needs a name")
                };
                login::check_name(&name)?;
                args.name = Some(name);
                None
            }
            "--verbose" => {
                args.verbose = true;
                None
            }
            "--env-file" => {
                let Some(path) = iter.next() else {
                    bail!("--env-file needs a path")
                };
                args.env_file = Some(PathBuf::from(path));
                None
            }
            "--provider" => {
                let Some(name) = iter.next() else {
                    bail!("--provider needs codex or claude")
                };
                let provider = Provider::parse(&name)?;
                if !args.providers.contains(&provider) {
                    args.providers.push(provider);
                }
                None
            }
            "--profile" => {
                let Some(spec) = iter.next() else {
                    bail!("--profile needs PROVIDER:PATH")
                };
                args.profiles.push(Profile::parse_spec(&spec)?);
                None
            }
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            other => {
                let Some(path) = other.strip_prefix("--env-file=") else {
                    bail!("unknown argument {other:?}\n\n{USAGE}");
                };
                args.env_file = Some(PathBuf::from(path));
                None
            }
        };
        if let Some(selected) = selected {
            if mode.is_some_and(|m| m != selected) {
                bail!("--once, --daemon and --test-email are mutually exclusive");
            }
            mode = Some(selected);
        }
    }
    if takes_provider && args.account_provider.is_none() {
        bail!("{USAGE}\n\nlogin and logout need codex or claude");
    }
    if command == Command::Icons && !args.fetch {
        bail!("{USAGE}\n\nicons needs fetch");
    }
    args.mode = mode.unwrap_or(Mode::Once);
    args.then_usage = !named && args.mode == Mode::Once && !args.dry_run;
    Ok(Parsed::Run(args))
}

fn run_watch(args: &Args, config: &Config) -> Result<()> {
    if args.mode == Mode::TestEmail {
        if !config.mail_enabled {
            bail!("email is turned off (MAIL_ENABLED=false)");
        }
        config.validate(false, true)?;
        Mailer::from_config(config)?.send(&mail::test_message(config)?)?;
        info!("test email sent to {}", config.mail_to.join(", "));
        return Ok(());
    }

    config.validate(true, !args.dry_run && config.mail_enabled)?;
    let source = XClient::new(&config.x_bearer_token);
    let notifier: Box<dyn mail::Notifier> = if config.mail_enabled {
        Box::new(Mailer::from_config(config)?)
    } else {
        info!("email is off (MAIL_ENABLED=false): posts are recorded, not sent");
        Box::new(mail::NoMail)
    };
    if args.mode == Mode::Once {
        let (seen, matching) =
            watch::process_once(config, &source, notifier.as_ref(), args.dry_run)?;
        info!("round done: read {seen}, matched {matching}");
        return Ok(());
    }

    info!("polling every {} seconds", config.poll_interval_seconds);
    loop {
        match watch::process_once(config, &source, notifier.as_ref(), args.dry_run) {
            Ok((seen, matching)) => info!("round done: read {seen}, matched {matching}"),
            Err(e) => error!("round failed, retrying next round: {e:#}"),
        }
        std::thread::sleep(Duration::from_secs(config.poll_interval_seconds));
    }
}

/// `--profile`, else PROFILES from the settings, else the detected sign-ins;
/// `--provider` narrows the last two.
fn selected_profiles(args: &Args, settings: &UsageSettings) -> Result<Vec<Profile>> {
    if !args.profiles.is_empty() {
        return Ok(args.profiles.clone());
    }
    let providers = if args.providers.is_empty() {
        Provider::ALL.to_vec()
    } else {
        args.providers.clone()
    };
    if !settings.profiles.is_empty() {
        return Ok(settings
            .profiles
            .iter()
            .filter(|p| providers.contains(&p.provider))
            .cloned()
            .collect());
    }
    usage::detect(&providers)
}

fn run_usage(args: &Args, settings: &UsageSettings) -> Result<()> {
    let profiles = selected_profiles(args, settings)?;
    if profiles.is_empty() {
        bail!(
            "no Codex or Claude sign-in found; sign in with `codex login`, `claude` or `tokensonar login`"
        );
    }
    // The posts are an extra; a broken state file is the watcher's problem.
    let posts = match StateStore::new(&settings.state_file).load() {
        Ok(state) => state.last_matches(),
        Err(e) => {
            warn!("reset posts left out: {e:#}");
            Vec::new()
        }
    };
    let mut overview = usage::overview(&profiles, &usage::cache_dir()?, &posts);
    if args.no_account {
        for profile in &mut overview.profiles {
            profile.account = None;
        }
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&overview)?);
        return Ok(());
    }
    println!(
        "{}",
        render::overview(&overview, &render::Style::for_stdout())
    );
    if overview.profiles.iter().all(|p| p.report.is_none()) {
        bail!("no usage could be read");
    }
    Ok(())
}

/// A profile as `profiles --json` lists it, for the Settings window.
#[derive(Serialize)]
struct Listed<'a> {
    #[serde(flatten)]
    profile: &'a Profile,
    spec: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sign_in_ends_at: Option<DateTime<Utc>>,
}

fn run_profiles(args: &Args, settings: &UsageSettings) -> Result<()> {
    let profiles = selected_profiles(args, settings)?;
    if args.json {
        let listed: Vec<Listed> = profiles
            .iter()
            .map(|profile| Listed {
                profile,
                spec: profile.spec(),
                sign_in_ends_at: profile.sign_in_ends_at(),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&listed)?);
        return Ok(());
    }
    if profiles.is_empty() {
        println!("no Codex or Claude sign-in found");
    }
    for profile in &profiles {
        let (path, kind) = match &profile.usage_file {
            Some(file) => (file.display(), " (usage file)"),
            None if profile.connected => (profile.home.display(), " (login)"),
            None => (profile.home.display(), ""),
        };
        println!(
            "{:<7} {:<16} {path}{kind}",
            profile.provider.id(),
            profile.name,
        );
    }
    Ok(())
}

fn account_provider(args: &Args) -> Result<Provider> {
    args.account_provider
        .ok_or_else(|| anyhow::anyhow!("login and logout need codex or claude"))
}

fn run_login(args: &Args) -> Result<()> {
    login::login(&login::Options {
        provider: account_provider(args)?,
        name: args
            .name
            .clone()
            .unwrap_or_else(|| login::DEFAULT_NAME.to_string()),
        code: args.code,
        json: args.json,
        open_browser: !args.no_browser,
    })
}

fn run_logout(args: &Args) -> Result<()> {
    let name = args.name.as_deref().unwrap_or(login::DEFAULT_NAME);
    let home = login::logout(account_provider(args)?, name)?;
    println!("Signed out: removed {}", home.display());
    Ok(())
}

fn run(args: &Args) -> Result<()> {
    let env_file = match &args.env_file {
        Some(path) => path.clone(),
        None => config::default_env_file()?,
    };
    debug!("settings from {}", env_file.display());
    match args.command {
        Command::Watch => {
            let watched = Config::from_env_file(&env_file)
                .and_then(|config| run_watch(args, &config));
            // An X failure (no credits, no token) must not hide the usage. A
            // usage failure is reported, but the exit status stays the round's.
            if args.then_usage
                && let Err(e) = UsageSettings::from_env_file(&env_file)
                    .and_then(|settings| run_usage(args, &settings))
            {
                let message = format!("{e:#}");
                // A broken settings file fails both parts the same way.
                if watched
                    .as_ref()
                    .err()
                    .is_none_or(|w| format!("{w:#}") != message)
                {
                    error!("{message}");
                }
            }
            watched
        }
        Command::Usage => run_usage(args, &UsageSettings::from_env_file(&env_file)?),
        Command::Profiles => {
            run_profiles(args, &UsageSettings::from_env_file(&env_file)?)
        }
        Command::Login => run_login(args),
        Command::Logout => run_logout(args),
        Command::Icons => icons::run(),
    }
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Run(args)) => args,
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            println!("tokensonar {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    VERBOSE.store(args.verbose, Ordering::Relaxed);
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(list: &[&str]) -> Result<Parsed> {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    fn args(list: &[&str]) -> Result<Option<Args>> {
        parse(list).map(|parsed| match parsed {
            Parsed::Run(args) => Some(args),
            Parsed::Help | Parsed::Version => None,
        })
    }

    #[test]
    fn parses_watch_arguments() {
        let a = args(&[]).unwrap().unwrap();
        assert_eq!((a.command, a.mode), (Command::Watch, Mode::Once));
        assert_eq!(a.env_file, None);
        assert!(a.then_usage);
        for typed in [
            &["watch"][..],
            &["--daemon"],
            &["--test-email"],
            &["watch", "--once"],
        ] {
            assert!(!args(typed).unwrap().unwrap().then_usage, "{typed:?}");
        }
        assert!(!args(&["--dry-run"]).unwrap().unwrap().then_usage);
        assert!(args(&["--once", "--verbose"]).unwrap().unwrap().then_usage);
        let a = args(&[
            "--daemon",
            "--dry-run",
            "--verbose",
            "--env-file",
            "/x/.env",
        ])
        .unwrap()
        .unwrap();
        assert!(
            a.command == Command::Watch
                && a.mode == Mode::Daemon
                && a.dry_run
                && a.verbose
        );
        assert_eq!(a.env_file, Some(PathBuf::from("/x/.env")));
        let a = args(&["watch", "--test-email", "--env-file=/y"])
            .unwrap()
            .unwrap();
        assert_eq!(a.mode, Mode::TestEmail);
        assert_eq!(a.env_file, Some(PathBuf::from("/y")));
        assert!(matches!(parse(&["--help"]), Ok(Parsed::Help)));
        assert!(matches!(parse(&["login", "--help"]), Ok(Parsed::Help)));
        assert!(matches!(parse(&["logout", "-V"]), Ok(Parsed::Version)));
        assert!(matches!(
            parse(&["usage", "--version"]),
            Ok(Parsed::Version)
        ));
        assert!(matches!(parse(&["-V"]), Ok(Parsed::Version)));
        assert!(args(&["--once", "--daemon"]).is_err());
        assert!(args(&["--env-file"]).is_err());
        assert!(args(&["--bogus"]).is_err());
    }

    #[test]
    fn parses_subcommands() {
        let a = args(&["usage", "--json"]).unwrap().unwrap();
        assert!(a.command == Command::Usage && a.json);
        assert!(args(&["usage", "--verbose"]).unwrap().unwrap().verbose);
        assert!(args(&["usage", "--daemon"]).is_err());
        assert!(args(&["tray"]).is_err());
        assert!(args(&["watch", "--json"]).is_err());
        assert!(args(&["watch", "--provider", "codex"]).is_err());
        let a = args(&["profiles", "--profile", "codex:n=file:/x.json"])
            .unwrap()
            .unwrap();
        assert_eq!(a.profiles[0].usage_file, Some(PathBuf::from("/x.json")));
        let a = args(&[
            "usage",
            "--provider",
            "claude",
            "--provider",
            "claude",
            "--profile",
            "codex:work=/x/.codex-work",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(a.providers, vec![Provider::Claude]);
        assert_eq!(a.profiles[0].name, "work");
        assert!(args(&["usage", "--provider", "gemini"]).is_err());
        assert!(args(&["usage", "--profile"]).is_err());
        let a = args(&["usage", "--no-account"]).unwrap().unwrap();
        assert!(a.command == Command::Usage && a.no_account);
        assert!(args(&["profiles", "--no-account"]).is_err());
        assert!(args(&["watch", "--no-account"]).is_err());

        let a = args(&["profiles", "--json"]).unwrap().unwrap();
        assert!(a.command == Command::Profiles && a.json);
        assert!(args(&["status"]).is_err());
    }

    #[test]
    fn parses_login_and_logout() {
        let a = args(&["login", "claude", "--name", "work", "--code", "--json"])
            .unwrap()
            .unwrap();
        assert!(a.command == Command::Login && a.code && a.json && !a.no_browser);
        assert_eq!(a.account_provider, Some(Provider::Claude));
        assert_eq!(a.name.as_deref(), Some("work"));
        let a = args(&["login", "codex", "--no-browser"]).unwrap().unwrap();
        assert!(a.no_browser && a.name.is_none());
        assert!(args(&["login"]).is_err());
        assert!(args(&["login", "--code"]).is_err());
        assert!(args(&["login", "gemini"]).is_err());
        assert!(args(&["login", "claude", "--name", "../x"]).is_err());
        assert!(args(&["login", "claude", "--provider", "codex"]).is_err());
        let a = args(&["logout", "codex", "--name", "team"])
            .unwrap()
            .unwrap();
        assert!(a.command == Command::Logout && a.name.as_deref() == Some("team"));
        assert!(args(&["logout", "codex", "--code"]).is_err());
        assert!(args(&["usage", "--name", "x"]).is_err());
        // The provider may follow the options.
        let a = args(&["logout", "--verbose", "--name", "team", "codex"])
            .unwrap()
            .unwrap();
        assert_eq!(a.account_provider, Some(Provider::Codex));
        assert!(args(&["login", "claude", "codex"]).is_err());
    }

    #[test]
    fn parses_icons_fetch() {
        let a = args(&["icons", "fetch", "--verbose"]).unwrap().unwrap();
        assert!(a.command == Command::Icons && a.fetch && a.verbose);
        assert!(args(&["icons"]).is_err());
        assert!(args(&["icons", "fetch", "fetch"]).is_err());
        assert!(args(&["icons", "fetch", "--json"]).is_err());
        assert!(args(&["usage", "fetch"]).is_err());
    }
}
