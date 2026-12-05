// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

pub mod claude;
pub mod codex;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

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
    SessionLog { path: PathBuf },
    Cache { saved_at: DateTime<Utc> },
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
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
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

/// One sign-in of one provider: its config directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Profile {
    pub provider: Provider,
    pub name: String,
    pub home: PathBuf,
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
fn has_sign_in(provider: Provider, dir: &Path) -> bool {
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

fn profile_name(provider: Provider, home: &Path) -> String {
    home.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_start_matches('.'))
        .filter(|n| !n.is_empty())
        .unwrap_or(provider.id())
        .to_string()
}

impl Profile {
    pub fn new(provider: Provider, home: PathBuf) -> Self {
        Self {
            provider,
            name: profile_name(provider, &home),
            home,
        }
    }

    /// `PROVIDER:PATH` or `PROVIDER:NAME=PATH`.
    pub fn parse_spec(spec: &str) -> Result<Self> {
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
        if path.is_empty() {
            bail!("profile {spec:?} has no directory");
        }
        let mut profile = Self::new(provider, expand_home(path));
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            profile.name = name.to_string();
        }
        Ok(profile)
    }

    pub fn sign_in(&self) -> SignIn {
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
        let account = match self.provider {
            Provider::Codex => codex::account(&self.home),
            Provider::Claude => claude::account(&self.home),
        }?;
        (account.name.is_some() || account.email.is_some()).then_some(account)
    }

    pub fn fetch(&self, cache_dir: &Path, now: DateTime<Utc>) -> Result<Usage> {
        match self.provider {
            Provider::Codex => codex::current(&self.home),
            Provider::Claude => claude::current(
                &self.home,
                &claude::cache_file(cache_dir, &self.home),
                now,
            ),
        }
    }
}

/// The provider's home from its environment variable, then `~/.codex`,
/// `~/.codex-*` and the like, keeping those that hold a sign-in.
pub fn detect(providers: &[Provider]) -> Result<Vec<Profile>> {
    detect_in(&user_home()?, &|name| std::env::var_os(name), providers)
}

fn detect_in(
    home: &Path,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    providers: &[Provider],
) -> Result<Vec<Profile>> {
    let mut entries: Vec<PathBuf> = match fs::read_dir(home) {
        Ok(dir) => dir.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(e) => {
            return Err(e).with_context(|| format!("cannot list {}", home.display()));
        }
    };
    entries.sort();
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
        for dir in candidates {
            if !has_sign_in(provider, &dir) {
                continue;
            }
            let real = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            let duplicate = profiles.iter().any(|p| {
                p.provider == provider
                    && fs::canonicalize(&p.home).unwrap_or_else(|_| p.home.clone())
                        == real
            });
            if !duplicate {
                profiles.push(Profile::new(provider, dir));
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
    let (report, error) = match outcome {
        Ok(usage) => (
            Some(report(usage, latest_post(posts, profile.provider), now)),
            None,
        ),
        Err(e) => (
            None,
            Some(ErrorInfo {
                kind: error_kind(&e),
                message: format!("{e:#}"),
            }),
        ),
    };
    ProfileReport {
        provider: profile.provider,
        name: profile.name.clone(),
        home: profile.home.clone(),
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
        let found = detect_in(home, &env, &Provider::ALL).unwrap();
        let names: Vec<_> = found
            .iter()
            .map(|p| (p.provider, p.name.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                (Provider::Codex, "codex"),
                (Provider::Codex, "codex-work"),
                (Provider::Claude, "elsewhere"),
                (Provider::Claude, "claude"),
            ]
        );
        let only = detect_in(home, &|_| None, &[Provider::Claude]).unwrap();
        assert_eq!(only.len(), 1);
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
