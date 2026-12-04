// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lettre::message::Mailbox;

use crate::provider::Provider;
use crate::usage::Profile;

pub const DEFAULT_WATCH: &str = "codex:thsottiaux,claude:ClaudeDevs";
/// Accounts that post only about their provider, so a post of theirs needs no
/// product word: `@ClaudeDevs` writes "we've reset limits for all users"
/// without naming Claude. Anyone else still needs one.
pub const OFFICIAL_ACCOUNTS: &[(Provider, &str)] = &[(Provider::Claude, "ClaudeDevs")];
pub const DEFAULT_CODEX_PRODUCT_KEYWORDS: &[&str] = &["codex", "chatgpt work"];
pub const DEFAULT_CLAUDE_PRODUCT_KEYWORDS: &[&str] = &["claude", "anthropic"];
pub const DEFAULT_RESET_KEYWORDS: &[&str] = &[
    "reset",
    "usage limit",
    "usage limits",
    "rate limit",
    "rate limits",
    "weekly limit",
    "weekly limits",
    "hourly limit",
    "hourly limits",
    "quota",
    "banked reset",
    "reset bank",
    "100% weekly",
    "100% hourly",
];
pub const DEFAULT_BANKED_KEYWORDS: &[&str] = &[
    "banked",
    "reset bank",
    "bank a reset",
    "bank your reset",
    "bank resets",
    "reset credit",
    "reset credits",
    "your reset is available",
    "apply your reset",
];
pub const DEFAULT_GLOBAL_KEYWORDS: &[&str] = &[
    "global reset",
    "all users",
    "all plans",
    "all paid plans",
    "everyone",
    "across the board",
    "across all",
    "for all",
    "have been reset",
    "has been reset",
    "have now been reset",
    "we reset",
    "we've reset",
    "we just reset",
    "resetting",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Sendmail,
    Smtp,
}

fn default_product_keywords(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::Codex => DEFAULT_CODEX_PRODUCT_KEYWORDS,
        Provider::Claude => DEFAULT_CLAUDE_PRODUCT_KEYWORDS,
    }
}

fn product_variable(provider: Provider) -> String {
    format!("{}_PRODUCT_KEYWORDS", provider.id().to_uppercase())
}

#[derive(Debug, Clone)]
pub struct Keywords {
    /// Words naming each provider's product; reset words are shared.
    pub product: BTreeMap<Provider, Vec<String>>,
    pub reset: Vec<String>,
    pub banked: Vec<String>,
    pub global: Vec<String>,
}

impl Default for Keywords {
    fn default() -> Self {
        let owned = |words: &[&str]| words.iter().map(|w| w.to_string()).collect();
        Self {
            product: Provider::ALL
                .iter()
                .map(|&p| (p, owned(default_product_keywords(p))))
                .collect(),
            reset: owned(DEFAULT_RESET_KEYWORDS),
            banked: owned(DEFAULT_BANKED_KEYWORDS),
            global: owned(DEFAULT_GLOBAL_KEYWORDS),
        }
    }
}

impl Keywords {
    pub fn product_for(&self, provider: Provider) -> &[String] {
        self.product.get(&provider).map_or(&[], Vec::as_slice)
    }
}

/// An X account whose posts are news about one provider's limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchTarget {
    pub provider: Provider,
    pub username: String,
}

impl WatchTarget {
    pub fn key(&self) -> String {
        format!("{}:{}", self.provider.id(), self.username)
    }

    /// X usernames compare without case.
    pub fn is_official(&self) -> bool {
        OFFICIAL_ACCOUNTS.iter().any(|&(provider, username)| {
            provider == self.provider && username.eq_ignore_ascii_case(&self.username)
        })
    }
}

fn parse_watch(raw: &str) -> Result<Vec<WatchTarget>> {
    let mut targets: Vec<WatchTarget> = Vec::new();
    for item in raw.split(',').map(str::trim).filter(|i| !i.is_empty()) {
        let Some((provider, username)) = item.split_once(':') else {
            bail!(
                "WATCH entry {item:?} must look like codex:username or claude:username"
            );
        };
        let username = username.trim().trim_start_matches('@');
        if username.is_empty()
            || !username
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            bail!("WATCH entry {item:?} has an invalid X username");
        }
        let target = WatchTarget {
            provider: Provider::parse(provider)?,
            username: username.to_string(),
        };
        if !targets
            .iter()
            .any(|t| t.key().eq_ignore_ascii_case(&target.key()))
        {
            targets.push(target);
        }
    }
    Ok(targets)
}

#[derive(Debug, Clone)]
pub struct Config {
    pub x_bearer_token: String,
    pub watch: Vec<WatchTarget>,
    /// Off: posts are still read and recorded, for the extension's popup and
    /// desktop notification, but no mail goes out.
    pub mail_enabled: bool,
    pub transport: Transport,
    pub sendmail_command: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_username: String,
    pub smtp_password: String,
    pub smtp_use_ssl: bool,
    pub smtp_starttls: bool,
    pub mail_from: String,
    pub mail_to: Vec<String>,
    pub poll_interval_seconds: u64,
    pub first_run_lookback_hours: i64,
    pub state_file: PathBuf,
    pub keywords: Keywords,
}

/// Reads KEY=VALUE lines. Values already in the process environment win, so
/// the caller layers this under env::var.
pub fn load_dotenv(path: &Path) -> Result<HashMap<String, String>> {
    let mut values = HashMap::new();
    if !path.exists() {
        return Ok(values);
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    for (index, raw_line) in raw.lines().enumerate() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }
        let Some((key, value)) = line.split_once('=') else {
            bail!(
                "{}:{} is not a valid KEY=VALUE line",
                path.display(),
                index + 1
            );
        };
        let mut value = value.trim();
        let bytes = value.as_bytes();
        if bytes.len() >= 2
            && bytes[0] == bytes[bytes.len() - 1]
            && matches!(bytes[0], b'"' | b'\'')
        {
            value = &value[1..value.len() - 1];
        }
        values
            .entry(key.trim().to_string())
            .or_insert_with(|| value.to_string());
    }
    Ok(values)
}

pub fn layered(file: HashMap<String, String>) -> impl Fn(&str) -> Option<String> {
    move |name| std::env::var(name).ok().or_else(|| file.get(name).cloned())
}

struct Lookup<'a> {
    get: &'a dyn Fn(&str) -> Option<String>,
}

impl Lookup<'_> {
    fn raw(&self, name: &str) -> Option<String> {
        (self.get)(name)
    }

    fn string(&self, name: &str, default: &str) -> String {
        self.raw(name)
            .unwrap_or_else(|| default.to_string())
            .trim()
            .to_string()
    }

    fn bool(&self, name: &str, default: bool) -> Result<bool> {
        let Some(raw) = self.raw(name).filter(|r| !r.trim().is_empty()) else {
            return Ok(default);
        };
        match raw.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => bail!("{name} must be true/false, got {raw:?}"),
        }
    }

    fn int(&self, name: &str, default: i64, minimum: i64) -> Result<i64> {
        let Some(raw) = self.raw(name).filter(|r| !r.trim().is_empty()) else {
            return Ok(default);
        };
        let value: i64 = raw
            .trim()
            .parse()
            .with_context(|| format!("{name} must be an integer, got {raw:?}"))?;
        if value < minimum {
            bail!("{name} must not be less than {minimum}");
        }
        Ok(value)
    }

    fn profiles(&self) -> Result<Vec<Profile>> {
        self.string("PROFILES", "")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|spec| Profile::parse_spec(spec).context("in PROFILES"))
            .collect()
    }

    fn state_file(&self) -> Result<PathBuf> {
        match self.raw("STATE_FILE").filter(|v| !v.trim().is_empty()) {
            Some(path) => Ok(expand_home(path.trim())),
            None => default_state_file(),
        }
    }

    fn keywords(&self, name: &str, defaults: &[&str]) -> Result<Vec<String>> {
        let Some(raw) = self.raw(name) else {
            return Ok(defaults.iter().map(|w| w.to_string()).collect());
        };
        let values: Vec<String> = raw
            .split(',')
            .map(|item| item.trim().to_lowercase())
            .filter(|item| !item.is_empty())
            .collect();
        if values.is_empty() {
            bail!("{name} needs at least one keyword");
        }
        Ok(values)
    }
}

pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

pub fn xdg_dir(variable: &str, fallback: &str) -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os(variable).filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(fallback))
}

fn default_state_file() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_STATE_HOME", ".local/state")?.join("tokensonar/state.json"))
}

/// `./.env` when present, else the per-user config file. Either may be absent.
pub fn default_env_file() -> Result<PathBuf> {
    let local = PathBuf::from(".env");
    if local.exists() {
        return Ok(local);
    }
    Ok(xdg_dir("XDG_CONFIG_HOME", ".config")?.join("tokensonar/config.env"))
}

/// What `usage` and `profiles` read: only their own two settings, so a
/// mistake in the watcher's settings does not take the usage display down.
#[derive(Debug, Clone)]
pub struct UsageSettings {
    /// Sign-ins `usage` shows; empty means the detected ones.
    pub profiles: Vec<Profile>,
    pub state_file: PathBuf,
}

impl UsageSettings {
    pub fn from_env_file(path: &Path) -> Result<Self> {
        Self::from_lookup(&layered(load_dotenv(path)?))
    }

    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let env = Lookup { get };
        Ok(Self {
            profiles: env.profiles()?,
            state_file: env.state_file()?,
        })
    }
}

const MAIL_SETTINGS: &[&str] = &[
    "MAIL_TRANSPORT",
    "SENDMAIL_COMMAND",
    "SMTP_HOST",
    "SMTP_PORT",
    "SMTP_USERNAME",
    "SMTP_PASSWORD",
    "SMTP_USE_SSL",
    "SMTP_STARTTLS",
    "MAIL_FROM",
    "MAIL_TO",
];

impl Config {
    pub fn from_env_file(path: &Path) -> Result<Self> {
        Self::from_lookup(&layered(load_dotenv(path)?))
    }

    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self> {
        let env = Lookup { get };
        // With email off the mail rows are hidden in Settings, so a stale or
        // broken value there must not stop the watcher.
        let mail_enabled = env.bool("MAIL_ENABLED", true)?;
        let mail_get = |name: &str| {
            if mail_enabled || !MAIL_SETTINGS.contains(&name) {
                get(name)
            } else {
                None
            }
        };
        let env = Lookup { get: &mail_get };
        let transport = match env
            .string("MAIL_TRANSPORT", "sendmail")
            .to_lowercase()
            .as_str()
        {
            "sendmail" => Transport::Sendmail,
            "smtp" => Transport::Smtp,
            other => bail!("MAIL_TRANSPORT must be sendmail or smtp, got {other:?}"),
        };
        let smtp_username = env.string("SMTP_USERNAME", "");
        let mut mail_from = env.string("MAIL_FROM", "");
        if mail_from.is_empty() {
            mail_from = match transport {
                Transport::Smtp => smtp_username.clone(),
                // A neutral sender: neither the login name nor the machine name leaves the host.
                Transport::Sendmail => "tokensonar@localhost".to_string(),
            };
        }
        let smtp_port = env.int("SMTP_PORT", 465, 1)?;
        let smtp_port =
            u16::try_from(smtp_port).context("SMTP_PORT must be at most 65535")?;
        Ok(Self {
            x_bearer_token: env.string("X_BEARER_TOKEN", ""),
            watch: parse_watch(&env.string("WATCH", DEFAULT_WATCH))?,
            mail_enabled,
            transport,
            sendmail_command: env.string("SENDMAIL_COMMAND", "/usr/sbin/sendmail"),
            smtp_host: env.string("SMTP_HOST", ""),
            smtp_port,
            smtp_username,
            smtp_password: env.raw("SMTP_PASSWORD").unwrap_or_default(),
            smtp_use_ssl: env.bool("SMTP_USE_SSL", true)?,
            smtp_starttls: env.bool("SMTP_STARTTLS", false)?,
            mail_from,
            mail_to: env
                .string("MAIL_TO", "")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            poll_interval_seconds: env.int("POLL_INTERVAL_SECONDS", 1800, 30)? as u64,
            first_run_lookback_hours: env.int("FIRST_RUN_LOOKBACK_HOURS", 24, 1)?,
            state_file: env.state_file()?,
            keywords: Keywords {
                product: Provider::ALL
                    .iter()
                    .map(|&p| {
                        env.keywords(&product_variable(p), default_product_keywords(p))
                            .map(|words| (p, words))
                    })
                    .collect::<Result<_>>()?,
                reset: env.keywords("RESET_KEYWORDS", DEFAULT_RESET_KEYWORDS)?,
                banked: env.keywords("BANKED_KEYWORDS", DEFAULT_BANKED_KEYWORDS)?,
                global: env.keywords("GLOBAL_KEYWORDS", DEFAULT_GLOBAL_KEYWORDS)?,
            },
        })
    }

    pub fn validate(&self, require_x: bool, require_email: bool) -> Result<()> {
        let mut missing = Vec::new();
        if require_x && self.x_bearer_token.is_empty() {
            missing.push("X_BEARER_TOKEN");
        }
        if require_x && self.watch.is_empty() {
            missing.push("WATCH");
        }
        if require_email {
            if self.transport == Transport::Smtp {
                if self.smtp_host.is_empty() {
                    missing.push("SMTP_HOST");
                }
                if !self.smtp_username.is_empty() && self.smtp_password.is_empty() {
                    missing.push("SMTP_PASSWORD");
                }
            } else if self.sendmail_command.is_empty() {
                missing.push("SENDMAIL_COMMAND");
            }
            if self.mail_from.is_empty() {
                missing.push("MAIL_FROM");
            }
            if self.mail_to.is_empty() {
                missing.push("MAIL_TO");
            }
        }
        if self.smtp_use_ssl && self.smtp_starttls {
            bail!("SMTP_USE_SSL and SMTP_STARTTLS cannot both be true");
        }
        if !missing.is_empty() {
            bail!("missing configuration: {}", missing.join(", "));
        }
        if require_email {
            for address in std::iter::once(&self.mail_from).chain(&self.mail_to) {
                address
                    .parse::<Mailbox>()
                    .with_context(|| format!("invalid email address {address:?}"))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn dotenv_parses_quotes_export_and_bom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        fs::write(
            &path,
            "\u{feff}# c\nA=from-file\nB='quoted value'\nexport C=\"x\"\n\n",
        )
        .unwrap();
        let values = load_dotenv(&path).unwrap();
        assert_eq!(values["A"], "from-file");
        assert_eq!(values["B"], "quoted value");
        assert_eq!(values["C"], "x");
    }

    #[test]
    fn dotenv_rejects_line_without_equals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        fs::write(&path, "A=1\nbroken\n").unwrap();
        let err = load_dotenv(&path).unwrap_err().to_string();
        assert!(err.ends_with(":2 is not a valid KEY=VALUE line"), "{err}");
    }

    #[test]
    fn missing_dotenv_is_empty() {
        assert!(
            load_dotenv(Path::new("/nonexistent/.env"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn process_env_wins_over_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".env");
        fs::write(&path, "PATH=from-file\n").unwrap();
        let get = layered(load_dotenv(&path).unwrap());
        assert_eq!(get("PATH").unwrap(), std::env::var("PATH").unwrap());
    }

    #[test]
    fn sendmail_needs_only_recipient() {
        let get = lookup(&[("X_BEARER_TOKEN", "t"), ("MAIL_TO", "a@example.com")]);
        let config = Config::from_lookup(&get).unwrap();
        assert_eq!(config.transport, Transport::Sendmail);
        assert_eq!(config.mail_from, "tokensonar@localhost");
        config.validate(true, true).unwrap();
    }

    #[test]
    fn smtp_requires_host_and_password_with_username() {
        let get = lookup(&[
            ("MAIL_TRANSPORT", "smtp"),
            ("SMTP_USERNAME", "me@example.com"),
            ("MAIL_TO", "a@example.com"),
        ]);
        let err = Config::from_lookup(&get)
            .unwrap()
            .validate(false, true)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "missing configuration: SMTP_HOST, SMTP_PASSWORD");
    }

    #[test]
    fn smtp_mail_from_defaults_to_username() {
        let get = lookup(&[
            ("MAIL_TRANSPORT", "smtp"),
            ("SMTP_USERNAME", "me@example.com"),
        ]);
        assert_eq!(
            Config::from_lookup(&get).unwrap().mail_from,
            "me@example.com"
        );
    }

    #[test]
    fn rejects_ssl_and_starttls_together() {
        let get = lookup(&[("SMTP_USE_SSL", "true"), ("SMTP_STARTTLS", "yes")]);
        assert!(
            Config::from_lookup(&get)
                .unwrap()
                .validate(false, false)
                .is_err()
        );
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::from_lookup(&lookup(&[("MAIL_TRANSPORT", "pigeon")])).is_err());
        assert!(
            Config::from_lookup(&lookup(&[("POLL_INTERVAL_SECONDS", "10")])).is_err()
        );
        assert!(Config::from_lookup(&lookup(&[("SMTP_PORT", "abc")])).is_err());
        assert!(Config::from_lookup(&lookup(&[("SMTP_USE_SSL", "maybe")])).is_err());
        assert!(
            Config::from_lookup(&lookup(&[("CLAUDE_PRODUCT_KEYWORDS", " , ")])).is_err()
        );
        assert!(Config::from_lookup(&lookup(&[("WATCH", "thsottiaux")])).is_err());
        assert!(Config::from_lookup(&lookup(&[("WATCH", "gemini:x")])).is_err());
        assert!(Config::from_lookup(&lookup(&[("WATCH", "codex:bad name")])).is_err());
    }

    #[test]
    fn parses_watch_list_and_lowercases_keywords() {
        let get = lookup(&[
            ("WATCH", "codex:@someone, claude:other_1,codex:SOMEONE"),
            ("RESET_KEYWORDS", "Reset, QUOTA"),
            ("CLAUDE_PRODUCT_KEYWORDS", "Claude Code"),
        ]);
        let config = Config::from_lookup(&get).unwrap();
        let keys: Vec<_> = config.watch.iter().map(WatchTarget::key).collect();
        assert_eq!(keys, ["codex:someone", "claude:other_1"]);
        assert_eq!(config.keywords.reset, vec!["reset", "quota"]);
        assert_eq!(
            config.keywords.product_for(Provider::Claude),
            ["claude code"]
        );
        assert_eq!(
            config.keywords.product_for(Provider::Codex),
            DEFAULT_CODEX_PRODUCT_KEYWORDS
        );
    }

    #[test]
    fn reads_profiles() {
        let get = lookup(&[("PROFILES", "codex:/a/.codex, claude:work=/b/.claude-work")]);
        let settings = UsageSettings::from_lookup(&get).unwrap();
        let names: Vec<_> = settings.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["codex", "work"]);
        assert!(
            UsageSettings::from_lookup(&lookup(&[]))
                .unwrap()
                .profiles
                .is_empty()
        );
        assert!(
            UsageSettings::from_lookup(&lookup(&[("PROFILES", "/a/.codex")])).is_err()
        );
    }

    #[test]
    fn usage_ignores_broken_watcher_settings() {
        let get = lookup(&[
            ("WATCH", "codex:bad name"),
            ("POLL_INTERVAL_SECONDS", "10"),
            ("SMTP_USE_SSL", "maybe"),
            ("STATE_FILE", "/tmp/s.json"),
        ]);
        assert!(Config::from_lookup(&get).is_err());
        let settings = UsageSettings::from_lookup(&get).unwrap();
        assert_eq!(settings.state_file, PathBuf::from("/tmp/s.json"));
    }

    #[test]
    fn defaults_to_watching_codex_and_claude_news() {
        let config = Config::from_lookup(&lookup(&[])).unwrap();
        let keys: Vec<String> = config.watch.iter().map(WatchTarget::key).collect();
        assert_eq!(keys, ["codex:thsottiaux", "claude:ClaudeDevs"]);
        assert!(!config.watch[0].is_official());
        assert!(config.watch[1].is_official());
        assert_eq!(config.poll_interval_seconds, 1800);
    }

    #[test]
    fn email_can_be_turned_off() {
        let on = Config::from_lookup(&lookup(&[("X_BEARER_TOKEN", "t")])).unwrap();
        assert!(on.mail_enabled);
        assert!(on.validate(true, on.mail_enabled).is_err());
        let off = Config::from_lookup(&lookup(&[
            ("X_BEARER_TOKEN", "t"),
            ("MAIL_ENABLED", "false"),
        ]))
        .unwrap();
        assert!(!off.mail_enabled);
        off.validate(true, off.mail_enabled).unwrap();
        assert!(Config::from_lookup(&lookup(&[("MAIL_ENABLED", "maybe")])).is_err());
        let empty = Config::from_lookup(&lookup(&[("MAIL_ENABLED", " ")])).unwrap();
        assert!(empty.mail_enabled);
    }

    #[test]
    fn mail_settings_are_ignored_when_email_is_off() {
        let broken = [
            ("X_BEARER_TOKEN", "t"),
            ("MAIL_TRANSPORT", "pigeon"),
            ("SMTP_USE_SSL", "true"),
            ("SMTP_STARTTLS", "true"),
        ];
        assert!(Config::from_lookup(&lookup(&broken)).is_err());
        let mut off = broken.to_vec();
        off.push(("MAIL_ENABLED", "false"));
        let config = Config::from_lookup(&lookup(&off)).unwrap();
        config.validate(true, config.mail_enabled).unwrap();
        let ssl_and_tls = [
            ("SMTP_USE_SSL", "true"),
            ("SMTP_STARTTLS", "true"),
            ("MAIL_ENABLED", "off"),
        ];
        let config = Config::from_lookup(&lookup(&ssl_and_tls)).unwrap();
        config.validate(false, false).unwrap();
    }

    #[test]
    fn empty_numbers_mean_the_default() {
        let config = Config::from_lookup(&lookup(&[
            ("POLL_INTERVAL_SECONDS", ""),
            ("SMTP_PORT", " "),
            ("FIRST_RUN_LOOKBACK_HOURS", ""),
        ]))
        .unwrap();
        assert_eq!(config.poll_interval_seconds, 1800);
        assert_eq!(config.smtp_port, 465);
        assert_eq!(config.first_run_lookback_hours, 24);
    }
}
