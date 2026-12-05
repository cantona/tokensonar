// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

pub mod claude;
pub mod codex;
pub mod files;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{expand_home, xdg_dir};
use crate::provider::Provider;
use crate::state::LastMatch;

/// `usage --json` changes this when a field changes meaning.
pub const SCHEMA: u32 = 4;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Window {
    pub label: String,
    pub used_percent: f64,
    pub window_seconds: u64,
    pub resets_at: Option<DateTime<Utc>>,
    /// The provider's own rating, when it sends one.
    pub severity: Option<Level>,
}

pub fn duration_label(seconds: u64) -> String {
    match seconds {
        18_000 => "5h".to_string(),
        604_800 => "Weekly".to_string(),
        0 => String::new(),
        s if s % 86_400 == 0 => format!("{}d", s / 86_400),
        s => format!("{}h", s.div_ceil(3600)),
    }
}

impl Window {
    pub fn remaining(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        self.resets_at
            .map(|at| (at - now).max(chrono::Duration::zero()))
    }

    fn elapsed_fraction(&self, now: DateTime<Utc>) -> Option<f64> {
        let remaining = self.remaining(now)?.num_seconds() as f64;
        let window = self.window_seconds as f64;
        if window <= 0.0 {
            return None;
        }
        Some(((window - remaining) / window).clamp(0.0, 1.0))
    }

    /// Usage at reset if the burn rate so far holds. None early in a window,
    /// where a few minutes of use would project wildly.
    pub fn projected_percent(&self, now: DateTime<Utc>) -> Option<f64> {
        let elapsed = self.elapsed_fraction(now)?;
        if elapsed < 0.05 {
            return None;
        }
        Some(self.used_percent / elapsed)
    }

    /// Where usage would be now at an even rate across the window.
    pub fn pace_percent(&self, now: DateTime<Utc>) -> Option<f64> {
        Some(self.elapsed_fraction(now)? * 100.0)
    }

    /// How long until 100% at the rate so far, when that comes before the reset.
    pub fn runs_out_in(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        if self.projected_percent(now)? < 100.0 || self.used_percent <= 0.0 {
            return None;
        }
        let remaining = self.remaining(now)?.num_seconds() as f64;
        let elapsed = self.window_seconds as f64 - remaining;
        let seconds =
            (100.0 - self.used_percent).max(0.0) / (self.used_percent / elapsed);
        Some(chrono::Duration::seconds(seconds as i64))
    }

    /// How long the limit would hold between running out and the reset.
    fn locked_out_for(&self, now: DateTime<Utc>) -> Option<chrono::Duration> {
        Some(self.remaining(now)? - self.runs_out_in(now)?)
    }

    /// Usage now, made worse by where the pace leads. Running out is red only
    /// when it costs a real stretch of the window; just before the reset it
    /// is amber.
    pub fn pace_level(&self, now: DateTime<Utc>) -> Level {
        let now_level = level(self.used_percent, self.used_percent >= 100.0);
        let long_wait = MIN_LOCKOUT_SECS.max(self.window_seconds as i64 / 10);
        let pace = if self
            .locked_out_for(now)
            .is_some_and(|d| d.num_seconds() >= long_wait)
        {
            Level::Crit
        } else if self.projected_percent(now).is_some_and(|p| p >= 80.0) {
            Level::Warn
        } else {
            Level::Ok
        };
        now_level.max(pace)
    }
}

/// The shortest lock-out before reset that turns a pace red.
pub(crate) const MIN_LOCKOUT_SECS: i64 = 1800;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Ok,
    Warn,
    Crit,
}

/// How full a window is now.
pub fn level(used: f64, limit_reached: bool) -> Level {
    if limit_reached || used >= 90.0 {
        Level::Crit
    } else if used >= 70.0 {
        Level::Warn
    } else {
        Level::Ok
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BankedResets {
    pub available: u64,
    pub usable_now: u64,
}

/// Prepaid credits (Codex).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Credits {
    pub unlimited: bool,
    pub balance: Option<f64>,
}

/// Pay-as-you-go spending on top of the plan (Claude extra usage).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Spend {
    pub used: f64,
    pub limit: Option<f64>,
    pub currency: Option<String>,
    pub percent: Option<f64>,
    pub level: Level,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    Live,
    SessionLog {
        path: PathBuf,
    },
    Cache {
        saved_at: DateTime<Utc>,
    },
    /// A usage file a script or proxy keeps up to date.
    File {
        path: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Usage {
    pub source: Source,
    pub observed_at: DateTime<Utc>,
    pub plan: Option<String>,
    pub windows: Vec<Window>,
    pub limit_reached: bool,
    pub banked_resets: Option<BankedResets>,
    pub credits: Option<Credits>,
    pub spend: Option<Spend>,
    /// Why the live request failed when the numbers come from somewhere else.
    pub live_error: Option<String>,
}

impl Usage {
    pub fn new(source: Source, observed_at: DateTime<Utc>) -> Self {
        Self {
            source,
            observed_at,
            plan: None,
            windows: Vec::new(),
            limit_reached: false,
            banked_resets: None,
            credits: None,
            spend: None,
            live_error: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    SignIn,
    RateLimited,
    Network,
    Other,
}

/// A failure the display treats differently: a sign-in button, a wait, a retry.
#[derive(Debug)]
pub struct FetchError {
    pub kind: ErrorKind,
    pub message: String,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

pub fn fail(kind: ErrorKind, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(FetchError {
        kind,
        message: message.into(),
    })
}

pub fn error_kind(error: &anyhow::Error) -> ErrorKind {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<FetchError>())
        .map_or(ErrorKind::Other, |e| e.kind)
}

pub(crate) fn http_agent() -> ureq::Agent {
    agent(Duration::from_secs(20))
}

/// For a token renewal, which holds the credentials lock while it waits.
pub(crate) fn renewal_agent() -> ureq::Agent {
    agent(files::RENEWAL_TIMEOUT)
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .user_agent(concat!("tokensonar/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

pub(crate) fn network_error(host: &str, error: ureq::Error) -> anyhow::Error {
    fail(
        ErrorKind::Network,
        format!("connecting to {host} failed: {error}"),
    )
}

/// A response body; one cut off on the way is a network failure, not an
/// answer to parse.
pub(crate) fn read_body(host: &str, body: &mut ureq::Body) -> Result<String> {
    body.read_to_string().map_err(|e| {
        fail(
            ErrorKind::Network,
            format!("reading the answer from {host} failed: {e}"),
        )
    })
}

/// A window with everything a display needs, computed at one instant.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WindowView {
    pub label: String,
    pub used_percent: f64,
    pub window_seconds: u64,
    pub resets_at: Option<DateTime<Utc>>,
    pub pace_percent: Option<f64>,
    pub projected_percent: Option<f64>,
    pub runs_out_in_seconds: Option<i64>,
    /// How full the window is now: what the bars are coloured by.
    pub level: Level,
    /// Usage now made worse by the pace: what a warning about the pace is
    /// coloured by. Red means running out with a real wait before the reset,
    /// so early in a window it can be red at 30% used.
    pub projected_level: Level,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    pub source: Source,
    pub observed_at: DateTime<Utc>,
    pub plan: Option<String>,
    pub limit_reached: bool,
    pub banked_resets: Option<BankedResets>,
    pub credits: Option<Credits>,
    pub spend: Option<Spend>,
    pub live_error: Option<String>,
    pub windows: Vec<WindowView>,
    /// Index into `windows` of the most used one.
    pub headline: Option<usize>,
    pub latest_reset_post: Option<LastMatch>,
}

pub fn report(
    usage: Usage,
    latest_reset_post: Option<LastMatch>,
    now: DateTime<Utc>,
) -> Report {
    let windows: Vec<WindowView> = usage
        .windows
        .iter()
        .map(|w| {
            let with_severity =
                |computed: Level| w.severity.map_or(computed, |s| s.max(computed));
            WindowView {
                label: w.label.clone(),
                used_percent: w.used_percent,
                window_seconds: w.window_seconds,
                resets_at: w.resets_at,
                pace_percent: w.pace_percent(now),
                projected_percent: w.projected_percent(now),
                runs_out_in_seconds: w.runs_out_in(now).map(|d| d.num_seconds()),
                level: with_severity(level(w.used_percent, w.used_percent >= 100.0)),
                projected_level: with_severity(w.pace_level(now)),
            }
        })
        .collect();
    let headline = windows
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.used_percent.total_cmp(&b.1.used_percent))
        .map(|(i, _)| i);
    Report {
        source: usage.source,
        observed_at: usage.observed_at,
        plan: usage.plan,
        limit_reached: usage.limit_reached,
        banked_resets: usage.banked_resets,
        credits: usage.credits,
        spend: usage.spend,
        live_error: usage.live_error,
        windows,
        headline,
        latest_reset_post,
    }
}

/// One sign-in of one provider: its config directory, or a usage file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Profile {
    pub provider: Provider,
    pub name: String,
    /// The config directory; the file itself for a usage-file profile.
    pub home: PathBuf,
    /// Read in place of the provider's API; such a profile has no sign-in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_file: Option<PathBuf>,
    /// Signed in with `tokensonar login`, in tokensonar's own data folder.
    pub connected: bool,
}

/// A name `tokensonar login` accepts. Not a provider's id, which names the
/// provider's own sign-in (`~/.claude` is "claude").
pub fn is_login_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && Provider::ALL.iter().all(|p| p.id() != name)
}

/// Whether `home` is a folder `tokensonar login` made for `provider`.
fn is_connected_home(provider: Provider, home: &Path, root: &Path) -> bool {
    // Through a symlink or another spelling of the same folder too.
    let real =
        |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let home = real(home);
    home.parent() == Some(real(root).as_path())
        && home
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix(&format!("{}-", provider.id())))
            .is_some_and(is_login_name)
}

/// Where `tokensonar login` keeps its sign-ins, one folder per sign-in
/// named PROVIDER-NAME.
pub fn connected_root() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_DATA_HOME", ".local/share")?.join("tokensonar"))
}

/// The folder of the sign-in NAME of `provider` made with `tokensonar login`.
pub fn connected_home(provider: Provider, name: &str) -> Result<PathBuf> {
    Ok(connected_root()?.join(format!("{}-{name}", provider.id())))
}

/// A usage file older than this shows as an error, not as old numbers.
const USAGE_FILE_MAX_AGE_MINUTES: i64 = 30;
const USAGE_FILE_MAX_SKEW_MINUTES: i64 = 5;

/// Usage from a file in the API's own shape. Its age comes from a top-level
/// `fetched_at` (RFC 3339), else from the file's modification time, so a
/// writer that stopped is noticed either way.
pub fn file_usage(provider: Provider, path: &Path, now: DateTime<Utc>) -> Result<Usage> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("cannot read usage file {}", path.display()))?;
    let payload: Value = serde_json::from_str(&raw)
        .with_context(|| format!("usage file {} is not valid JSON", path.display()))?;
    let fetched_at = match payload.get("fetched_at") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                .map(|t| t.with_timezone(&Utc))
                .with_context(|| {
                    format!(
                        "usage file {}: fetched_at {value} is not an RFC 3339 time",
                        path.display()
                    )
                })?,
        ),
    };
    let updated_at = match fetched_at {
        Some(at) => at,
        None => fs::metadata(path)
            .and_then(|m| m.modified())
            .map(DateTime::<Utc>::from)
            .with_context(|| format!("cannot read the age of {}", path.display()))?,
    };
    let age = now - updated_at;
    // A writer whose clock runs ahead would otherwise never go stale.
    if age < -chrono::Duration::minutes(USAGE_FILE_MAX_SKEW_MINUTES) {
        bail!(
            "usage file {} is dated {} in the future; check the clock of what writes it",
            path.display(),
            format_duration(-age)
        );
    }
    if age > chrono::Duration::minutes(USAGE_FILE_MAX_AGE_MINUTES) {
        bail!(
            "usage file {} is stale: last updated {} ago",
            path.display(),
            format_duration(age)
        );
    }
    let source = Source::File {
        path: path.to_path_buf(),
    };
    let usage = match provider {
        Provider::Claude => claude::parse(&payload, None, updated_at, source),
        Provider::Codex => codex::parse_live(&payload, updated_at).map(|mut usage| {
            usage.source = source;
            usage
        }),
    };
    let usage = usage.with_context(|| format!("usage file {}", path.display()))?;
    if usage.windows.is_empty()
        && usage.spend.is_none()
        && usage.credits.is_none()
        && usage.banked_resets.is_none()
    {
        bail!("usage file {} holds no usage windows yet", path.display());
    }
    Ok(usage)
}

/// `message` without the parts that send the user to the provider's own
/// CLI, which signs in a folder of its own, not a connected one.
fn without_cli_hint(message: &str) -> String {
    message
        .split("; ")
        .filter(|part| !part.contains("`codex login`") && !part.contains("`claude`"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// What to run so the user can sign in again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SignIn {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
}

fn home_variable(provider: Provider) -> &'static str {
    match provider {
        Provider::Codex => "CODEX_HOME",
        Provider::Claude => "CLAUDE_CONFIG_DIR",
    }
}

fn credential_file(provider: Provider) -> &'static str {
    match provider {
        Provider::Codex => "auth.json",
        Provider::Claude => ".credentials.json",
    }
}

/// Whether the directory holds a token usage can be read with. A Codex
/// sign-in in API-key mode, or a Claude config dir never signed in, does not.
pub(crate) fn has_sign_in(provider: Provider, dir: &Path) -> bool {
    let pointer = match provider {
        Provider::Codex => "/tokens/access_token",
        Provider::Claude => "/claudeAiOauth/accessToken",
    };
    fs::read_to_string(dir.join(credential_file(provider)))
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.pointer(pointer)?.as_str().map(|t| !t.is_empty()))
        .unwrap_or(false)
}

fn user_home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("HOME is not set"))
}

fn standard_home(provider: Provider) -> Result<PathBuf> {
    Ok(user_home()?.join(format!(".{}", provider.id())))
}

fn profile_name(provider: Provider, home: &Path, connected: bool) -> String {
    let base = home
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_start_matches('.'))
        .filter(|n| !n.is_empty())
        .unwrap_or(provider.id());
    let prefix = format!("{}-", provider.id());
    match base.strip_prefix(prefix.as_str()) {
        Some(name) if connected && !name.is_empty() => name.to_string(),
        _ => spec_safe(base),
    }
}

/// A name `spec()` can write and `parse_spec` read back: the name ends at
/// the first `=`.
fn spec_safe(name: &str) -> String {
    name.replace('=', "_")
}

impl Profile {
    pub fn new(provider: Provider, home: PathBuf) -> Self {
        Self::new_in(provider, home, connected_root().ok().as_deref())
    }

    /// `root`: where `login` keeps its sign-ins.
    fn new_in(provider: Provider, home: PathBuf, root: Option<&Path>) -> Self {
        let connected = root.is_some_and(|root| is_connected_home(provider, &home, root));
        // A connected sign-in is named by its folder, whatever path led there.
        let named = if connected {
            fs::canonicalize(&home).unwrap_or_else(|_| home.clone())
        } else {
            home.clone()
        };
        Self {
            provider,
            name: profile_name(provider, &named, connected),
            home,
            usage_file: None,
            connected,
        }
    }

    pub fn from_file(provider: Provider, path: PathBuf) -> Self {
        let name = spec_safe(
            path.file_stem()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(provider.id()),
        );
        Self {
            provider,
            name,
            home: path.clone(),
            usage_file: Some(path),
            connected: false,
        }
    }

    /// `PROVIDER:PATH` or `PROVIDER:NAME=PATH`; a PATH of `file:FILE` reads
    /// usage from FILE.
    pub fn parse_spec(spec: &str) -> Result<Self> {
        Self::parse_spec_in(spec, connected_root().ok().as_deref())
    }

    fn parse_spec_in(spec: &str, root: Option<&Path>) -> Result<Self> {
        let Some((provider, rest)) = spec.split_once(':') else {
            bail!(
                "profile {spec:?} must look like codex:~/.codex or claude:work=~/.claude-work"
            );
        };
        let provider = Provider::parse(provider)?;
        let (name, path) = match rest.split_once('=') {
            Some((name, path)) => (Some(name.trim()), path.trim()),
            None => (None, rest.trim()),
        };
        let (path, file) = match path.strip_prefix("file:") {
            Some(file) => (file.trim(), true),
            None => (path, false),
        };
        if path.is_empty() {
            bail!(
                "profile {spec:?} has no {}",
                if file { "file" } else { "directory" }
            );
        }
        let mut profile = if file {
            Self::from_file(provider, expand_home(path))
        } else {
            Self::new_in(provider, expand_home(path), root)
        };
        // A connected sign-in keeps its folder's name: `login` and `logout`
        // find it by that name.
        if let Some(name) = name.filter(|n| !n.is_empty() && !profile.connected) {
            profile.name = name.to_string();
        }
        Ok(profile)
    }

    /// What `--profile` takes to name this profile again.
    pub fn spec(&self) -> String {
        let path = match &self.usage_file {
            Some(file) => format!("file:{}", file.display()),
            None => self.home.display().to_string(),
        };
        format!("{}:{}={path}", self.provider.id(), self.name)
    }

    pub fn sign_in(&self) -> SignIn {
        if self.usage_file.is_some() {
            return SignIn {
                argv: Vec::new(),
                env: BTreeMap::new(),
            };
        }
        if self.connected {
            return SignIn {
                argv: [
                    "tokensonar",
                    "login",
                    self.provider.id(),
                    "--name",
                    self.name.as_str(),
                ]
                .map(String::from)
                .to_vec(),
                env: BTreeMap::new(),
            };
        }
        let argv = match self.provider {
            Provider::Codex => vec!["codex".to_string(), "login".to_string()],
            Provider::Claude => vec!["claude".to_string()],
        };
        let mut env = BTreeMap::new();
        if standard_home(self.provider).ok().as_deref() != Some(self.home.as_path()) {
            env.insert(
                home_variable(self.provider).to_string(),
                self.home.display().to_string(),
            );
        }
        SignIn { argv, env }
    }

    /// Who is signed in, from the provider's own files. Display only: a
    /// missing or unreadable file gives `None` and never fails the report.
    pub fn account(&self) -> Option<Account> {
        if self.usage_file.is_some() {
            return None;
        }
        let account = match self.provider {
            Provider::Codex => codex::account(&self.home),
            Provider::Claude => claude::account(&self.home),
        }?;
        (account.name.is_some() || account.email.is_some()).then_some(account)
    }

    /// When a sign-in made with `tokensonar login` stops working for good,
    /// whatever its renewals; only Claude reports the date.
    pub fn sign_in_ends_at(&self) -> Option<DateTime<Utc>> {
        if !self.connected || self.provider != Provider::Claude {
            return None;
        }
        claude::sign_in_ends_at(&self.home)
    }

    pub fn fetch(&self, cache_dir: &Path, now: DateTime<Utc>) -> Result<Usage> {
        if let Some(file) = &self.usage_file {
            return file_usage(self.provider, file, now);
        }
        match self.provider {
            // Only a sign-in of our own is renewed: rotating the token of
            // the Codex CLI's file would sign the CLI out.
            Provider::Codex => codex::current(&self.home, self.connected),
            Provider::Claude => claude::current(
                &self.home,
                &claude::cache_file(cache_dir, &self.home),
                now,
            ),
        }
    }
}

/// The provider's home from its environment variable, then `~/.codex`,
/// `~/.codex-*` and the like, then the sign-ins of `tokensonar login`,
/// keeping those that hold a sign-in.
pub fn detect(providers: &[Provider]) -> Result<Vec<Profile>> {
    detect_in(
        &user_home()?,
        &|name| std::env::var_os(name),
        providers,
        connected_root().ok().as_deref(),
    )
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map(|d| d.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    entries.sort();
    entries
}

fn detect_in(
    home: &Path,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    providers: &[Provider],
    connected: Option<&Path>,
) -> Result<Vec<Profile>> {
    if let Err(e) = fs::read_dir(home) {
        return Err(e).with_context(|| format!("cannot list {}", home.display()));
    }
    let entries = sorted_entries(home);
    let ours = connected.map(sorted_entries).unwrap_or_default();
    let mut profiles: Vec<Profile> = Vec::new();
    for &provider in providers {
        let standard = home.join(format!(".{}", provider.id()));
        let mut candidates = Vec::new();
        if let Some(dir) = env(home_variable(provider)).filter(|d| !d.is_empty()) {
            candidates.push(PathBuf::from(dir));
        }
        candidates.push(standard.clone());
        let prefixes = [
            format!(".{}-", provider.id()),
            format!(".{}_", provider.id()),
        ];
        candidates.extend(
            entries
                .iter()
                .filter(|path| {
                    path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                        prefixes.iter().any(|p| n.starts_with(p.as_str()))
                    })
                })
                .cloned(),
        );
        candidates.extend(
            ours.iter()
                .filter(|path| {
                    connected.is_some_and(|root| is_connected_home(provider, path, root))
                })
                .cloned(),
        );
        for dir in candidates {
            if !has_sign_in(provider, &dir) {
                continue;
            }
            let real = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            let duplicate = profiles.iter().position(|p| {
                p.provider == provider
                    && fs::canonicalize(&p.home).unwrap_or_else(|_| p.home.clone())
                        == real
            });
            let profile = Profile::new_in(provider, dir, connected);
            match duplicate {
                None => profiles.push(profile),
                // The same folder reached another way: keep it as one of
                // ours, so tokensonar renews it and names it by its folder.
                Some(i) if profile.connected && !profiles[i].connected => {
                    profiles[i] = profile
                }
                Some(_) => {}
            }
        }
    }
    Ok(profiles)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorInfo {
    pub kind: ErrorKind,
    pub message: String,
}

/// The signed-in account, as the provider's CLI stored it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Account {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
}

/// `Some` for a non-blank string, trimmed.
pub(crate) fn non_blank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileReport {
    pub provider: Provider,
    pub name: String,
    pub home: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_file: Option<PathBuf>,
    pub connected: bool,
    /// The day a connected sign-in stops working, as last reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in_ends_at: Option<DateTime<Utc>>,
    pub sign_in: SignIn,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<Report>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorInfo>,
}

/// The `usage --json` document.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Overview {
    pub schema: u32,
    pub generated_at: DateTime<Utc>,
    pub profiles: Vec<ProfileReport>,
}

pub fn cache_dir() -> Result<PathBuf> {
    Ok(xdg_dir("XDG_CACHE_HOME", ".cache")?.join("tokensonar"))
}

pub fn latest_post(posts: &[LastMatch], provider: Provider) -> Option<LastMatch> {
    posts
        .iter()
        .filter(|p| p.provider == provider)
        .max_by_key(|p| p.created_at)
        .cloned()
}

pub fn profile_report(
    profile: &Profile,
    outcome: Result<Usage>,
    posts: &[LastMatch],
    now: DateTime<Utc>,
) -> ProfileReport {
    let ends_at = profile.sign_in_ends_at();
    let (report, error) = match outcome {
        Ok(usage) => (
            Some(report(usage, latest_post(posts, profile.provider), now)),
            None,
        ),
        Err(e) => {
            let kind = error_kind(&e);
            // The provider's own hints name its CLI, which would sign in
            // another folder; a connected sign-in is made again with login.
            let again = format!(
                "Connect again in Settings or run `{}`.",
                profile.sign_in().argv.join(" ")
            );
            let message = match (kind, profile.connected, ends_at) {
                (ErrorKind::SignIn, true, Some(end)) if end <= now => format!(
                    "Sign-in ended on {}. {again}",
                    end.with_timezone(&chrono::Local).format("%-d %b")
                ),
                (ErrorKind::SignIn, true, _) => format!(
                    "The sign-in no longer works: {}. {again}",
                    without_cli_hint(&format!("{e:#}"))
                ),
                _ => format!("{e:#}"),
            };
            (None, Some(ErrorInfo { kind, message }))
        }
    };
    ProfileReport {
        provider: profile.provider,
        name: profile.name.clone(),
        home: profile.home.clone(),
        usage_file: profile.usage_file.clone(),
        connected: profile.connected,
        sign_in_ends_at: ends_at,
        sign_in: profile.sign_in(),
        account: profile.account(),
        report,
        error,
    }
}

/// Fetches every profile at once; one failing profile does not hide the others.
pub fn overview(profiles: &[Profile], cache_dir: &Path, posts: &[LastMatch]) -> Overview {
    let now = Utc::now();
    let outcomes: Vec<Result<Usage>> = std::thread::scope(|scope| {
        let handles: Vec<_> = profiles
            .iter()
            .map(|profile| scope.spawn(move || profile.fetch(cache_dir, now)))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(anyhow!("usage fetch panicked")))
            })
            .collect()
    });
    Overview {
        schema: SCHEMA,
        generated_at: now,
        profiles: profiles
            .iter()
            .zip(outcomes)
            .map(|(profile, outcome)| profile_report(profile, outcome, posts, now))
            .collect(),
    }
}

pub fn format_duration(duration: chrono::Duration) -> String {
    let secs = duration.num_seconds().max(0);
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => "<1m".to_string(),
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h {m}m"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use chrono::TimeZone;

    pub fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).unwrap()
    }

    fn window(used: f64, seconds: u64, resets_at: i64) -> Window {
        Window {
            label: duration_label(seconds),
            used_percent: used,
            window_seconds: seconds,
            resets_at: Some(at(resets_at)),
            severity: None,
        }
    }

    #[test]
    fn labels_durations() {
        assert_eq!(duration_label(18_000), "5h");
        assert_eq!(duration_label(604_800), "Weekly");
        assert_eq!(duration_label(172_800), "2d");
        assert_eq!(duration_label(3_000), "1h");
    }

    #[test]
    fn projection_and_remaining() {
        let w = window(20.0, 100, 150);
        assert_eq!(w.remaining(at(100)).unwrap().num_seconds(), 50);
        assert_eq!(w.projected_percent(at(100)), Some(40.0));
        assert_eq!(w.projected_percent(at(51)), None);
        assert_eq!(w.remaining(at(200)).unwrap().num_seconds(), 0);
    }

    #[test]
    fn pace_and_run_out() {
        let w = window(80.0, 1000, 1500);
        assert_eq!(w.pace_percent(at(1000)), Some(50.0));
        assert_eq!(w.runs_out_in(at(1000)).unwrap().num_seconds(), 125);
        let calm = Window {
            used_percent: 20.0,
            ..w
        };
        assert_eq!(calm.runs_out_in(at(1000)), None);
    }

    #[test]
    fn levels() {
        assert_eq!(level(10.0, false), Level::Ok);
        assert_eq!(level(75.0, false), Level::Warn);
        assert_eq!(level(95.0, false), Level::Crit);
        assert_eq!(level(1.0, true), Level::Crit);
    }

    #[test]
    fn pace_is_red_only_for_a_real_lock_out() {
        let week = 604_800;
        // Half the week gone at 85%: projects to 170% and runs out with
        // almost three days to wait.
        let w = window(85.0, week, week as i64);
        assert_eq!(w.pace_level(at(week as i64 / 2)), Level::Crit);
        // Projects to 106%: runs out about nine hours early, under a tenth of
        // the week, so amber.
        let w = window(53.0, week, week as i64);
        assert_eq!(w.pace_level(at(week as i64 / 2)), Level::Warn);
        // 5-hour window, 3 hours in at 70%: runs out ~43 minutes early.
        let w = window(70.0, 18_000, 18_000);
        assert_eq!(w.pace_level(at(10_800)), Level::Crit);
        // 3 hours in at 61%: runs out ~5 minutes early, so amber.
        let w = window(61.0, 18_000, 18_000);
        assert_eq!(w.pace_level(at(10_800)), Level::Warn);
        // Usage now still counts: 92% is red whatever the pace.
        let w = window(92.0, week, week as i64);
        assert_eq!(w.pace_level(at(week as i64 - 60)), Level::Crit);
        let w = window(10.0, week, week as i64);
        assert_eq!(w.pace_level(at(week as i64 / 2)), Level::Ok);
    }

    #[test]
    fn report_takes_worse_of_severity_and_usage() {
        let mut usage = Usage::new(Source::Live, at(1000));
        usage.windows = vec![
            Window {
                severity: Some(Level::Warn),
                ..window(10.0, 1000, 1500)
            },
            window(95.0, 1000, 1500),
        ];
        let r = report(usage, None, at(1000));
        assert_eq!(r.windows[0].level, Level::Warn);
        assert_eq!(r.windows[1].level, Level::Crit);
        assert_eq!(r.headline, Some(1));
    }

    #[test]
    fn bars_follow_usage_and_warnings_follow_the_pace() {
        // 30% used a day into the week projects to 210%.
        let mut usage = Usage::new(Source::Live, at(0));
        usage.windows = vec![window(30.0, 604_800, 604_800)];
        let r = report(usage, None, at(86_400));
        assert_eq!(r.windows[0].level, Level::Ok);
        assert_eq!(r.windows[0].projected_level, Level::Crit);
    }

    #[test]
    fn report_serializes_for_the_extension() {
        let mut usage = Usage::new(Source::Live, at(1000));
        usage.plan = Some("plus".into());
        usage.windows = vec![window(20.0, 1000, 1500)];
        usage.banked_resets = Some(BankedResets {
            available: 1,
            usable_now: 1,
        });
        let profile = Profile::new(Provider::Codex, PathBuf::from("/h/.codex-work"));
        let r = profile_report(&profile, Ok(usage), &[], at(1000));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["provider"], "codex");
        assert_eq!(json["name"], "codex-work");
        assert_eq!(json["sign_in"]["argv"][0], "codex");
        assert_eq!(json["sign_in"]["env"]["CODEX_HOME"], "/h/.codex-work");
        let report = &json["report"];
        assert_eq!(report["source"]["kind"], "live");
        assert_eq!(report["headline"], 0);
        assert_eq!(report["windows"][0]["level"], "ok");
        assert_eq!(report["windows"][0]["projected_level"], "ok");
        assert_eq!(report["windows"][0]["pace_percent"], 50.0);
        assert_eq!(report["windows"][0]["projected_percent"], 40.0);
        assert_eq!(report["windows"][0]["resets_at"], "1970-01-01T00:25:00Z");
        assert_eq!(report["banked_resets"]["usable_now"], 1);
        assert!(report["latest_reset_post"].is_null());
        assert!(json.get("error").is_none());
    }

    #[test]
    fn error_report_keeps_kind() {
        let profile = Profile::new(Provider::Claude, PathBuf::from("/h/.claude"));
        let outcome =
            Err(fail(ErrorKind::RateLimited, "slow down")).context("Claude usage");
        let r = profile_report(&profile, outcome, &[], at(0));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["error"]["kind"], "rate_limited");
        assert_eq!(json["error"]["message"], "Claude usage: slow down");
        assert!(json.get("report").is_none());
        assert_eq!(error_kind(&anyhow!("plain")), ErrorKind::Other);
    }

    #[test]
    fn picks_latest_post_of_the_provider() {
        let post = |provider, id: &str, secs| LastMatch {
            provider,
            username: "u".into(),
            id: id.into(),
            url: String::new(),
            label: String::new(),
            text: String::new(),
            created_at: at(secs),
        };
        let posts = vec![
            post(Provider::Codex, "1", 10),
            post(Provider::Codex, "2", 20),
            post(Provider::Claude, "3", 30),
        ];
        assert_eq!(latest_post(&posts, Provider::Codex).unwrap().id, "2");
        assert_eq!(latest_post(&posts, Provider::Claude).unwrap().id, "3");
        assert!(latest_post(&posts[..2], Provider::Claude).is_none());
    }

    #[test]
    fn parses_profile_specs() {
        let p = Profile::parse_spec("claude:work=/x/.claude-work").unwrap();
        assert_eq!(p.provider, Provider::Claude);
        assert_eq!(p.name, "work");
        assert_eq!(p.home, PathBuf::from("/x/.claude-work"));
        let p = Profile::parse_spec("codex:/x/.codex-b").unwrap();
        assert_eq!(p.name, "codex-b");
        assert!(Profile::parse_spec("/x/.codex").is_err());
        assert!(Profile::parse_spec("codex:").is_err());
        assert!(Profile::parse_spec("gemini:/x").is_err());
    }

    #[test]
    fn detects_signed_in_homes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let codex = r#"{"tokens": {"access_token": "t"}}"#;
        let claude = r#"{"claudeAiOauth": {"accessToken": "t"}}"#;
        for (sub, file, body) in [
            (".codex", "auth.json", codex),
            (".codex-work", "auth.json", codex),
            (".codex-empty", "other.json", codex),
            (".codex-apikey", "auth.json", r#"{"OPENAI_API_KEY": "k"}"#),
            (".claude", ".credentials.json", claude),
            (
                ".claude-blank",
                ".credentials.json",
                r#"{"claudeAiOauth": {"accessToken": ""}}"#,
            ),
            ("elsewhere", ".credentials.json", claude),
        ] {
            fs::create_dir_all(home.join(sub)).unwrap();
            fs::write(home.join(sub).join(file), body).unwrap();
        }
        let elsewhere = home.join("elsewhere");
        let env = move |name: &str| {
            (name == "CLAUDE_CONFIG_DIR").then(|| elsewhere.clone().into_os_string())
        };
        let ours = dir.path().join("data/tokensonar");
        for (sub, file, body) in [
            ("claude-work", ".credentials.json", claude),
            ("codex-team", "auth.json", codex),
            ("claude-empty", "notes.txt", claude),
            // Not a name login makes, so not one of ours.
            ("codex-Bad.Name", "auth.json", codex),
            ("claude-claude", ".credentials.json", claude),
        ] {
            fs::create_dir_all(ours.join(sub)).unwrap();
            fs::write(ours.join(sub).join(file), body).unwrap();
        }
        // Another way into a folder of ours: still one connected profile,
        // named by the folder.
        std::os::unix::fs::symlink(ours.join("codex-team"), home.join(".codex-zz"))
            .unwrap();
        let found = detect_in(home, &env, &Provider::ALL, Some(&ours)).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|p| (p.provider, p.name.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                (Provider::Codex, "codex"),
                (Provider::Codex, "codex-work"),
                (Provider::Codex, "team"),
                (Provider::Claude, "elsewhere"),
                (Provider::Claude, "claude"),
                (Provider::Claude, "work"),
            ]
        );
        let connected: Vec<_> = found.iter().map(|p| p.connected).collect();
        assert_eq!(connected, [false, false, true, false, false, true]);
        // A spec cannot rename a connected sign-in: login finds it by folder.
        let spec = format!("claude:Work={}", ours.join("claude-work").display());
        let named = Profile::parse_spec_in(&spec, Some(&ours)).unwrap();
        assert_eq!((named.name.as_str(), named.connected), ("work", true));
        assert_eq!(
            named.sign_in().argv,
            ["tokensonar", "login", "claude", "--name", "work"]
        );
        let only = detect_in(home, &|_| None, &[Provider::Claude], None).unwrap();
        assert_eq!(only.len(), 1);
    }

    #[test]
    fn reads_a_fresh_usage_file_and_refuses_a_stale_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("acct.json");
        let claude_doc = |fetched: &str| {
            serde_json::json!({
                "fetched_at": fetched,
                "five_hour": {"utilization": 12, "resets_at": null},
            })
            .to_string()
        };
        fs::write(&path, claude_doc("1970-01-01T00:20:00Z")).unwrap();
        let usage = file_usage(Provider::Claude, &path, at(1800)).unwrap();
        assert_eq!(usage.source, Source::File { path: path.clone() });
        assert_eq!(usage.observed_at, at(1200));
        assert_eq!(usage.windows[0].used_percent, 12.0);
        let err = file_usage(Provider::Claude, &path, at(1200 + 31 * 60)).unwrap_err();
        assert!(
            err.to_string().contains("is stale: last updated 31m ago"),
            "{err}"
        );
        let err = file_usage(Provider::Claude, &path, at(1200 - 6 * 60)).unwrap_err();
        assert!(
            err.to_string().contains("is dated 6m in the future"),
            "{err}"
        );
        assert!(file_usage(Provider::Claude, &path, at(1200 - 4 * 60)).is_ok());
        fs::write(&path, claude_doc("yesterday")).unwrap();
        let err = file_usage(Provider::Claude, &path, at(1800)).unwrap_err();
        assert!(err.to_string().contains("is not an RFC 3339 time"), "{err}");

        fs::write(&path, r#"{"rate_limit": {"primary_window": null}}"#).unwrap();
        let err = file_usage(Provider::Codex, &path, Utc::now()).unwrap_err();
        assert!(
            err.to_string().contains("holds no usage windows yet"),
            "{err}"
        );
        // Without fetched_at the modification time counts: just written.
        fs::write(
            &path,
            r#"{"rate_limit": {"primary_window": {"used_percent": 40, "limit_window_seconds": 18000}}}"#,
        )
        .unwrap();
        let usage = file_usage(Provider::Codex, &path, Utc::now()).unwrap();
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(usage.source, Source::File { path: path.clone() });
        let err = file_usage(
            Provider::Codex,
            &path,
            Utc::now() + chrono::Duration::hours(2),
        )
        .unwrap_err();
        assert!(err.to_string().contains("stale"), "{err}");

        fs::write(&path, "not json").unwrap();
        let err = file_usage(Provider::Claude, &path, Utc::now()).unwrap_err();
        assert!(err.to_string().contains("is not valid JSON"), "{err}");
        fs::write(&path, r#"{"error": "x"}"#).unwrap();
        let err = file_usage(Provider::Claude, &path, Utc::now()).unwrap_err();
        assert!(format!("{err:#}").contains("has no limits"), "{err:#}");
        let missing = dir.path().join("none.json");
        assert!(file_usage(Provider::Claude, &missing, Utc::now()).is_err());
    }

    #[test]
    fn usage_file_specs() {
        let p = Profile::parse_spec("claude:proxy=file:/u/acct1.json").unwrap();
        assert_eq!(p.name, "proxy");
        assert_eq!(p.usage_file, Some(PathBuf::from("/u/acct1.json")));
        assert_eq!(p.spec(), "claude:proxy=file:/u/acct1.json");
        // A name with `=` would split differently when read back.
        let odd = Profile::new(Provider::Claude, PathBuf::from("/h/.claude=old"));
        assert_eq!(odd.name, "claude_old");
        let back = Profile::parse_spec(&odd.spec()).unwrap();
        assert_eq!((back.name, back.home), (odd.name.clone(), odd.home.clone()));
        assert!(p.sign_in().argv.is_empty());
        assert_eq!(p.account(), None);
        let p = Profile::parse_spec("codex:file:/u/team.json").unwrap();
        assert_eq!(p.name, "team");
        assert!(Profile::parse_spec("codex:x=file:").is_err());
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["usage_file"], "/u/team.json");
        assert_eq!(json["connected"], false);
        let dir = Profile::parse_spec("codex:/x/.codex").unwrap();
        assert!(
            serde_json::to_value(&dir)
                .unwrap()
                .get("usage_file")
                .is_none()
        );
    }

    #[test]
    fn connected_profiles_are_named_and_signed_in_with_tokensonar() {
        assert_eq!(
            profile_name(Provider::Claude, Path::new("/d/claude-work"), true),
            "work"
        );
        assert_eq!(
            profile_name(Provider::Claude, Path::new("/d/claude-work"), false),
            "claude-work"
        );
        let profile = Profile {
            provider: Provider::Codex,
            name: "team".into(),
            home: PathBuf::from("/d/codex-team"),
            usage_file: None,
            connected: true,
        };
        assert_eq!(
            profile.sign_in().argv,
            ["tokensonar", "login", "codex", "--name", "team"]
        );
        assert!(profile.sign_in().env.is_empty());
        let refused = Err(fail(ErrorKind::SignIn, "usage request refused (HTTP 401)"));
        let r = profile_report(&profile, refused, &[], at(0));
        let error = r.error.unwrap();
        assert_eq!(error.kind, ErrorKind::SignIn);
        assert_eq!(
            error.message,
            "The sign-in no longer works: usage request refused (HTTP 401). Connect \
             again in Settings or run `tokensonar login codex --name team`."
        );
        let hinted = Err(fail(
            ErrorKind::SignIn,
            "usage request refused (HTTP 403); sign in again with `codex login`",
        ));
        let r = profile_report(&profile, hinted, &[], at(0));
        assert!(r.error.unwrap().message.starts_with(
            "The sign-in no longer works: usage request refused (HTTP 403). Connect"
        ));
        assert!(r.connected);
        // Not connected: the provider's own hint stays.
        let plain = Profile {
            connected: false,
            ..profile
        };
        let refused = Err(fail(ErrorKind::SignIn, "run `codex login`"));
        let r = profile_report(&plain, refused, &[], at(0));
        assert_eq!(r.error.unwrap().message, "run `codex login`");
    }

    #[test]
    fn formats_durations() {
        let d = chrono::Duration::seconds;
        assert_eq!(format_duration(d(30)), "<1m");
        assert_eq!(format_duration(d(45 * 60)), "45m");
        assert_eq!(format_duration(d(2 * 3600 + 10 * 60)), "2h 10m");
        assert_eq!(format_duration(d(6 * 86400 + 3 * 3600 + 59)), "6d 3h");
    }
}
