// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

mod config;
mod mail;
mod post;
mod provider;
mod state;
mod watch;
mod x;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, bail};

use config::Config;
use mail::Mailer;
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
Common options: [--env-file PATH] [--verbose]

Watches X accounts for news about Codex and Claude limit resets (banked and
global), reporting them by email.

Commands:
  watch             check the WATCH accounts on X and email reset posts (default)
    --once          run one round and exit (default)
    --daemon        keep running, polling every POLL_INTERVAL_SECONDS
    --test-email    send a test email only
    --dry-run       read and filter posts, but send nothing and keep state unchanged

  --env-file PATH   settings file (default ./.env, else ~/.config/tokensonar/config.env)
  --verbose         show debug logs
  -h, --help        show this help
  -V, --version     show the version";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Watch,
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
    verbose: bool,
    env_file: Option<PathBuf>,
}

enum Parsed {
    Run(Args),
    Help,
    Version,
}

fn parse_args(argv: impl IntoIterator<Item = String>) -> Result<Parsed> {
    let mut iter = argv.into_iter().peekable();
    let command = match iter.peek().map(String::as_str) {
        Some("watch") => Command::Watch,
        Some(other) if !other.starts_with('-') => {
            bail!("unknown command {other:?}\n\n{USAGE}")
        }
        _ => Command::Watch,
    };
    if iter.peek().is_some_and(|a| !a.starts_with('-')) {
        iter.next();
    }

    let mut mode = None;
    let mut args = Args {
        command,
        mode: Mode::Once,
        dry_run: false,
        verbose: false,
        env_file: None,
    };
    while let Some(arg) = iter.next() {
        let selected = match arg.as_str() {
            "--once" => Some(Mode::Once),
            "--daemon" => Some(Mode::Daemon),
            "--test-email" => Some(Mode::TestEmail),
            "--dry-run" => {
                args.dry_run = true;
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
    args.mode = mode.unwrap_or(Mode::Once);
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

fn run(args: &Args) -> Result<()> {
    let env_file = match &args.env_file {
        Some(path) => path.clone(),
        None => config::default_env_file()?,
    };
    debug!("settings from {}", env_file.display());
    match args.command {
        Command::Watch => run_watch(args, &Config::from_env_file(&env_file)?),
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
        assert!(matches!(
            parse(&["watch", "--version"]),
            Ok(Parsed::Version)
        ));
        assert!(matches!(parse(&["-V"]), Ok(Parsed::Version)));
        assert!(args(&["--once", "--daemon"]).is_err());
        assert!(args(&["--env-file"]).is_err());
        assert!(args(&["--bogus"]).is_err());
    }
}
