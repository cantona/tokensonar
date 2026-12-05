// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::files::{Lock, write_private};
use super::{
    Account, ErrorKind, Level, Source, Spend, Usage, Window, error_kind, fail,
    http_agent, network_error, non_blank, read_body, renewal_agent,
};
use crate::{debug, warn};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
pub const TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";
/// The public OAuth client id of Claude Code, which issued the stored token.
pub const CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const BETA_HEADER: &str = "oauth-2025-04-20";
const REFRESH_MARGIN_SECS: i64 = 300;
/// A cached answer this young is shown without asking again; the endpoint
/// rate-limits callers that poll it often.
const FRESH_FOR_SECS: i64 = 60;
const RATE_LIMIT_BACKOFF_SECS: i64 = 300;
const SHOW_CACHE_FOR_HOURS: i64 = 24;
const SESSION_SECONDS: u64 = 18_000;
const WEEK_SECONDS: u64 = 604_800;

#[derive(Deserialize)]
struct ClaudeConfig {
    #[serde(rename = "oauthAccount")]
    oauth_account: Option<OauthAccount>,
}

#[derive(Deserialize)]
struct OauthAccount {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    #[serde(rename = "emailAddress")]
    email_address: Option<String>,
    #[serde(rename = "organizationName")]
    organization_name: Option<String>,
    #[serde(rename = "accountUuid")]
    account_uuid: Option<String>,
}

/// Claude Code keeps its settings in `.claude.json` inside a config directory
/// set with CLAUDE_CONFIG_DIR, but next to the default `~/.claude`, in the
/// home directory.
fn config_paths(home: &Path) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".claude.json")];
    if home.file_name().is_some_and(|name| name == ".claude")
        && let Some(parent) = home.parent()
    {
        paths.push(parent.join(".claude.json"));
    }
    paths
}

/// The signed-in account's id: None while `.claude.json` cannot be read
/// (being rewritten, say), Some(None) when it names none.
pub(crate) fn account_id(home: &Path) -> Option<Option<String>> {
    for path in config_paths(home) {
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        let config: ClaudeConfig = serde_json::from_slice(&raw).ok()?;
        return Some(config.oauth_account.and_then(|a| a.account_uuid));
    }
    Some(None)
}

fn oauth_account(home: &Path) -> Option<OauthAccount> {
    let config: ClaudeConfig = config_paths(home)
        .iter()
        .find_map(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())?;
    config.oauth_account
}

/// Name, email and organization of the signed-in account.
pub fn account(home: &Path) -> Option<Account> {
    let oauth = oauth_account(home)?;
    Some(Account {
        name: non_blank(oauth.display_name.as_deref()),
        email: non_blank(oauth.email_address.as_deref()),
        organization: non_blank(oauth.organization_name.as_deref()),
    })
}

pub fn credentials_path(home: &Path) -> PathBuf {
    home.join(".credentials.json")
}

/// The day a sign-in made with `tokensonar login` stops working, as the token
/// endpoint last reported it; a renewal records the date it reports.
pub fn sign_in_ends_at(home: &Path) -> Option<DateTime<Utc>> {
    let credentials: Value =
        serde_json::from_slice(&fs::read(credentials_path(home)).ok()?).ok()?;
    let millis = credentials
        .pointer("/claudeAiOauth/refreshTokenExpiresAt")?
        .as_i64()
        .filter(|ms| *ms > 0)?;
    Utc.timestamp_millis_opt(millis).single()
}

fn sign_in_error(message: String) -> anyhow::Error {
    fail(ErrorKind::SignIn, message)
}

fn read_credentials(path: &Path) -> Result<Value> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) => {
            return Err(sign_in_error(format!(
                "cannot read {} ({e}); sign in by running `claude`",
                path.display()
            )));
        }
    };
    serde_json::from_str(&raw).with_context(|| format!("cannot parse {}", path.display()))
}

fn oauth<'a>(credentials: &'a Value, path: &Path) -> Result<&'a Value> {
    credentials
        .get("claudeAiOauth")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            sign_in_error(format!(
                "{} has no Claude account sign-in; run `claude` and sign in",
                path.display()
            ))
        })
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// None for a token without an expiry: long-lived tokens store 0.
fn expires_at(oauth: &Value) -> Option<DateTime<Utc>> {
    let millis = oauth.get("expiresAt")?.as_i64().filter(|ms| *ms > 0)?;
    Utc.timestamp_millis_opt(millis).single()
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn humanize(token: &str) -> String {
    match token {
        "oauth_apps" => "OAuth Apps".to_string(),
        _ => token
            .split(['_', ' '])
            .filter(|w| !w.is_empty())
            .map(capitalize)
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// "Max 20x" from subscriptionType "max" and rateLimitTier "..._20x".
pub fn plan_label(oauth: &Value) -> Option<String> {
    let kind = text(oauth, "subscriptionType")?;
    let mut label = humanize(kind);
    if let Some(multiplier) = text(oauth, "rateLimitTier")
        .and_then(|tier| tier.rsplit('_').next())
        .filter(|last| last.len() > 1 && last.ends_with('x'))
        .filter(|last| last[..last.len() - 1].chars().all(|c| c.is_ascii_digit()))
    {
        label = format!("{label} {multiplier}");
    }
    Some(label)
}

struct Refreshed {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    refresh_token_expires_in: Option<i64>,
}

fn request_refresh(refresh_token: &str) -> Result<Refreshed> {
    let agent = renewal_agent();
    let body = json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLIENT_ID,
    });
    debug!("POST {TOKEN_URL}");
    let mut response = agent
        .post(TOKEN_URL)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body.to_string())
        .map_err(|e| network_error("platform.claude.com", e))?;
    let status = response.status().as_u16();
    let body = read_body("platform.claude.com", response.body_mut())?;
    match status {
        200..=299 => {}
        400 | 401 => {
            return Err(sign_in_error(
                "the Claude sign-in has expired; run `claude` to sign in again"
                    .to_string(),
            ));
        }
        429 => {
            return Err(fail(
                ErrorKind::RateLimited,
                "token refresh rate limited (HTTP 429)",
            ));
        }
        _ => bail!("token refresh failed: HTTP {status}"),
    }
    let answer: Value =
        serde_json::from_str(&body).context("token response is not JSON")?;
    Ok(Refreshed {
        access_token: text(&answer, "access_token")
            .ok_or_else(|| anyhow!("token response has no access_token"))?
            .to_string(),
        refresh_token: text(&answer, "refresh_token").map(str::to_string),
        expires_in: answer.get("expires_in").and_then(Value::as_i64),
        refresh_token_expires_in: answer
            .get("refresh_token_expires_in")
            .and_then(Value::as_i64),
    })
}

/// `rejected` is a token the usage endpoint just refused: refresh unless
/// someone else already replaced it.
fn needs_refresh(oauth: &Value, now: DateTime<Utc>, rejected: Option<&str>) -> bool {
    if let Some(bad) = rejected {
        return text(oauth, "accessToken") == Some(bad);
    }
    expires_at(oauth).is_some_and(|at| (at - now).num_seconds() < REFRESH_MARGIN_SECS)
}

struct Session {
    token: String,
    plan: Option<String>,
}

fn session_from(oauth: &Value, path: &Path) -> Result<Session> {
    Ok(Session {
        token: text(oauth, "accessToken")
            .ok_or_else(|| {
                sign_in_error(format!("{} has no access token", path.display()))
            })?
            .to_string(),
        plan: plan_label(oauth),
    })
}

/// The stored token, refreshed and written back when it is about to expire,
/// the way Claude Code itself would.
fn session(home: &Path, now: DateTime<Utc>, rejected: Option<&str>) -> Result<Session> {
    let path = credentials_path(home);
    let credentials = read_credentials(&path)?;
    let current = oauth(&credentials, &path)?;
    if !needs_refresh(current, now, rejected) {
        return session_from(current, &path);
    }
    let _lock = Lock::acquire(&path)?;
    // Another process may have refreshed while this one waited for the lock.
    let mut credentials = read_credentials(&path)?;
    let current = oauth(&credentials, &path)?;
    if !needs_refresh(current, now, rejected) {
        return session_from(current, &path);
    }
    let Some(refresh_token) = text(current, "refreshToken") else {
        // Nothing to renew with: let the server judge the token, and ask for
        // a sign-in only once it has refused it.
        if rejected.is_some() {
            return Err(sign_in_error(format!(
                "the token in {} was refused and there is no refresh token; run `claude` to sign in again",
                path.display()
            )));
        }
        return session_from(current, &path);
    };
    let fresh = match request_refresh(refresh_token) {
        Ok(fresh) => fresh,
        // Early renewal is a courtesy: a token that still works is used, and
        // a refusal of it renews again.
        Err(e)
            if rejected.is_none() && expires_at(current).is_some_and(|at| at > now) =>
        {
            warn!("cannot renew the Claude token yet, using the current one: {e:#}");
            return session_from(current, &path);
        }
        Err(e) => return Err(e),
    };
    let entry = credentials
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("claudeAiOauth vanished"))?;
    entry.insert("accessToken".into(), json!(fresh.access_token));
    if let Some(token) = &fresh.refresh_token {
        entry.insert("refreshToken".into(), json!(token));
    }
    if let Some(seconds) = fresh.expires_in {
        let expires = Utc::now() + chrono::Duration::seconds(seconds);
        entry.insert("expiresAt".into(), json!(expires.timestamp_millis()));
    }
    // Updated only where the file already records it, as Claude Code
    // writes it too; a file without it keeps its shape.
    if let Some(seconds) = fresh.refresh_token_expires_in
        && entry.contains_key("refreshTokenExpiresAt")
    {
        let ends = Utc::now() + chrono::Duration::seconds(seconds);
        entry.insert(
            "refreshTokenExpiresAt".into(),
            json!(ends.timestamp_millis()),
        );
    }
    write_private(&path, &serde_json::to_string(&credentials)?)?;
    debug!("refreshed the Claude token in {}", path.display());
    let current = oauth(&credentials, &path)?;
    session_from(current, &path)
}

enum Answer {
    Payload(Value),
    Unauthorized,
    RateLimited { retry_after: Option<i64> },
}

fn call_usage(token: &str) -> Result<Answer> {
    debug!("GET {USAGE_URL}");
    let mut response = http_agent()
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-beta", BETA_HEADER)
        .header("anthropic-version", "2023-06-01")
        .header("Accept", "application/json")
        .call()
        .map_err(|e| network_error("api.anthropic.com", e))?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok());
    let body = response.body_mut().read_to_string().map_err(|e| {
        fail(
            ErrorKind::Network,
            format!("reading usage response failed: {e}"),
        )
    })?;
    match status {
        200..=299 => Ok(Answer::Payload(
            serde_json::from_str(&body).context("usage response is not JSON")?,
        )),
        // 403 is a refusal a new token would not change; renewing on it
        // would rotate the refresh token on every refresh for nothing.
        401 => Ok(Answer::Unauthorized),
        429 => Ok(Answer::RateLimited { retry_after }),
        _ => Err(refused(status, &body)),
    }
}

/// The API's own words for a refusal, e.g. an account with no active
/// subscription, which a bare status code would not explain.
fn api_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let message = value
        .pointer("/error/message")
        .or_else(|| value.get("message"))
        .or_else(|| value.get("error"))
        .and_then(Value::as_str)?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!message.is_empty()).then(|| message.chars().take(300).collect())
}

fn refused(status: u16, body: &str) -> anyhow::Error {
    match (status, api_message(body)) {
        (403, Some(message)) => anyhow!("Claude refused usage: {message}"),
        (_, Some(message)) => anyhow!("usage request failed: HTTP {status}: {message}"),
        (_, None) => anyhow!("usage request failed: HTTP {status}"),
    }
}

enum Fetched {
    Payload(Value, Option<String>),
    RateLimited(Option<i64>),
}

fn fetch(home: &Path, now: DateTime<Utc>) -> Result<Fetched> {
    let first = session(home, now, None)?;
    let answer = match call_usage(&first.token)? {
        Answer::Unauthorized => {
            let retry = session(home, now, Some(&first.token))?;
            match call_usage(&retry.token)? {
                Answer::Unauthorized => {
                    return Err(sign_in_error(
                        "the usage endpoint refused the Claude token; run `claude` to sign in again"
                            .to_string(),
                    ));
                }
                answer => (answer, retry.plan),
            }
        }
        answer => (answer, first.plan),
    };
    match answer {
        (Answer::Payload(payload), plan) => Ok(Fetched::Payload(payload, plan)),
        (Answer::RateLimited { retry_after }, _) => Ok(Fetched::RateLimited(retry_after)),
        (Answer::Unauthorized, _) => unreachable!("handled above"),
    }
}

fn severity(value: &Value) -> Option<Level> {
    match value.as_str()? {
        "normal" => Some(Level::Ok),
        "warning" => Some(Level::Warn),
        "critical" => Some(Level::Crit),
        _ => None,
    }
}

fn iso(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Order: session, weekly, per-model weekly, anything else.
fn limit_window(entry: &Value) -> Option<(u8, Window)> {
    let used_percent = number(entry.get("percent")?)?;
    let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("");
    let group = entry.get("group").and_then(Value::as_str).unwrap_or("");
    let model = entry
        .pointer("/scope/model/display_name")
        .or_else(|| entry.pointer("/scope/model/id"))
        .and_then(Value::as_str);
    let (rank, mut label, window_seconds) = match (kind, group) {
        ("session", _) | (_, "session") => (0, "5h".to_string(), SESSION_SECONDS),
        ("weekly_all", _) => (1, "Weekly".to_string(), WEEK_SECONDS),
        ("weekly_scoped", _) => (
            2,
            format!("Weekly · {}", model.unwrap_or("scoped")),
            WEEK_SECONDS,
        ),
        (_, "weekly") => (1, format!("Weekly · {}", humanize(kind)), WEEK_SECONDS),
        _ => (3, humanize(if kind.is_empty() { group } else { kind }), 0),
    };
    if kind != "weekly_scoped"
        && let Some(model) = model
    {
        label = format!("{label} · {model}");
    }
    if let Some(surface) = entry.pointer("/scope/surface").and_then(Value::as_str) {
        label = format!("{label} · {}", humanize(surface));
    }
    Some((
        rank,
        Window {
            label,
            used_percent,
            window_seconds,
            resets_at: entry.get("resets_at").and_then(iso),
            severity: entry.get("severity").and_then(severity),
        },
    ))
}

fn legacy_window(value: &Value, label: String, window_seconds: u64) -> Option<Window> {
    Some(Window {
        label,
        used_percent: number(value.get("utilization")?)?,
        window_seconds,
        resets_at: value.get("resets_at").and_then(iso),
        severity: None,
    })
}

fn legacy_windows(payload: &Value) -> Vec<Window> {
    let mut windows = Vec::new();
    if let Some(w) = payload
        .get("five_hour")
        .and_then(|v| legacy_window(v, "5h".into(), SESSION_SECONDS))
    {
        windows.push(w);
    }
    if let Some(w) = payload
        .get("seven_day")
        .and_then(|v| legacy_window(v, "Weekly".into(), WEEK_SECONDS))
    {
        windows.push(w);
    }
    if let Some(map) = payload.as_object() {
        let mut scoped: Vec<_> = map
            .iter()
            .filter_map(|(key, value)| Some((key.strip_prefix("seven_day_")?, value)))
            .collect();
        scoped.sort_by_key(|(key, _)| *key);
        windows.extend(scoped.into_iter().filter_map(|(key, value)| {
            legacy_window(value, format!("Weekly · {}", humanize(key)), WEEK_SECONDS)
        }));
    }
    windows
}

fn money(value: &Value) -> Option<(f64, Option<String>)> {
    let minor = number(value.get("amount_minor")?)?;
    let exponent = value.get("exponent").and_then(Value::as_i64).unwrap_or(2);
    Some((
        minor / 10f64.powi(exponent as i32),
        value
            .get("currency")
            .and_then(Value::as_str)
            .map(str::to_string),
    ))
}

fn spend_level(percent: Option<f64>, reported: Option<Level>) -> Level {
    let from_percent = match percent {
        Some(p) if p >= 90.0 => Level::Crit,
        Some(p) if p >= 70.0 => Level::Warn,
        _ => Level::Ok,
    };
    reported.map_or(from_percent, |r| r.max(from_percent))
}

fn parse_spend(payload: &Value) -> Option<Spend> {
    if let Some(spend) = payload.get("spend").filter(|s| s.is_object()) {
        if spend.get("enabled").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let (used, currency) = spend.get("used").and_then(money)?;
        let percent = spend.get("percent").and_then(number);
        return Some(Spend {
            used,
            limit: spend.get("limit").and_then(money).map(|(v, _)| v),
            currency,
            percent,
            level: spend_level(percent, spend.get("severity").and_then(severity)),
        });
    }
    let extra = payload.get("extra_usage").filter(|s| s.is_object())?;
    if extra.get("is_enabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let scale = 10f64.powi(
        extra
            .get("decimal_places")
            .and_then(Value::as_i64)
            .unwrap_or(2) as i32,
    );
    let percent = extra.get("utilization").and_then(number);
    Some(Spend {
        used: extra.get("used_credits").and_then(number)? / scale,
        limit: extra
            .get("monthly_limit")
            .and_then(number)
            .filter(|l| *l > 0.0)
            .map(|l| l / scale),
        currency: extra
            .get("currency")
            .and_then(Value::as_str)
            .map(str::to_string),
        percent,
        level: spend_level(percent, None),
    })
}

pub fn parse(
    payload: &Value,
    plan: Option<String>,
    observed_at: DateTime<Utc>,
    source: Source,
) -> Result<Usage> {
    let mut limits: Vec<(u8, Window)> = payload
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(limit_window)
        .collect();
    limits.sort_by_key(|(rank, _)| *rank);
    let mut windows: Vec<Window> = limits.into_iter().map(|(_, w)| w).collect();
    if windows.is_empty() {
        windows = legacy_windows(payload);
    }
    let spend = parse_spend(payload);
    if windows.is_empty() && spend.is_none() {
        bail!("usage response has no limits");
    }
    let mut usage = Usage::new(source, observed_at);
    usage.plan = plan;
    usage.limit_reached = windows.iter().any(|w| w.used_percent >= 100.0);
    usage.windows = windows;
    usage.spend = spend;
    Ok(usage)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Cache {
    /// The account the answer is for: a sign-in to another account in the
    /// same folder must not be shown its numbers.
    #[serde(default)]
    account: Option<String>,
    saved_at: Option<DateTime<Utc>>,
    plan: Option<String>,
    payload: Option<Value>,
    /// Do not ask again before this, after a 429.
    retry_after: Option<DateTime<Utc>>,
}

/// One cache file per config directory, named by a hash so the path itself
/// does not leak into the cache directory listing.
pub fn cache_file(cache_dir: &Path, home: &Path) -> PathBuf {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in home.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    cache_dir.join(format!("claude-{hash:016x}.json"))
}

fn load_cache(path: &Path) -> Cache {
    let Ok(raw) = fs::read_to_string(path) else {
        return Cache::default();
    };
    serde_json::from_str(&raw).unwrap_or_else(|e| {
        warn!("ignoring unreadable cache {}: {e}", path.display());
        Cache::default()
    })
}

fn save_cache(path: &Path, cache: &Cache) {
    let result = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .map_err(anyhow::Error::from)
        .and_then(|()| write_private(path, &serde_json::to_string(cache)?));
    if let Err(e) = result {
        warn!("cannot save usage cache {}: {e:#}", path.display());
    }
}

/// The last good answer, marked as cached, or the error when there is none
/// recent enough to be worth showing.
fn from_cache(cache: &Cache, now: DateTime<Utc>, error: anyhow::Error) -> Result<Usage> {
    let (Some(saved_at), Some(payload)) = (cache.saved_at, &cache.payload) else {
        return Err(error);
    };
    if now - saved_at > chrono::Duration::hours(SHOW_CACHE_FOR_HOURS) {
        return Err(error);
    }
    let mut usage = parse(
        payload,
        cache.plan.clone(),
        saved_at,
        Source::Cache { saved_at },
    )?;
    usage.live_error = Some(format!("{error:#}"));
    Ok(usage)
}

fn rate_limited(until: DateTime<Utc>) -> anyhow::Error {
    fail(
        ErrorKind::RateLimited,
        format!(
            "rate limited, retry after {}",
            until.with_timezone(&Local).format("%H:%M")
        ),
    )
}

pub fn current(home: &Path, cache_path: &Path, now: DateTime<Utc>) -> Result<Usage> {
    // Read before the request, so an answer for an account that was
    // replaced meanwhile is saved under the old one and not used again.
    let mut cache = load_cache(cache_path);
    // Unreadable for a moment: the cache stays as it is.
    let account = account_id(home).unwrap_or_else(|| cache.account.clone());
    if cache.account != account {
        cache = Cache {
            account: account.clone(),
            ..Cache::default()
        };
    }
    if let Some(until) = cache.retry_after.filter(|t| *t > now) {
        return from_cache(&cache, now, rate_limited(until));
    }
    if let (Some(saved_at), Some(payload)) = (cache.saved_at, &cache.payload)
        && (now - saved_at).num_seconds() < FRESH_FOR_SECS
        // A sign-in that disappeared must not hide behind a fresh cache.
        && credentials_path(home).is_file()
    {
        return parse(payload, cache.plan.clone(), saved_at, Source::Live);
    }
    match fetch(home, now) {
        Ok(Fetched::Payload(payload, plan)) => {
            let usage = parse(&payload, plan.clone(), now, Source::Live)?;
            save_cache(
                cache_path,
                &Cache {
                    account,
                    saved_at: Some(now),
                    plan,
                    payload: Some(payload),
                    retry_after: None,
                },
            );
            Ok(usage)
        }
        Ok(Fetched::RateLimited(retry_after)) => {
            let wait = retry_after.unwrap_or(0).max(RATE_LIMIT_BACKOFF_SECS);
            let until = now + chrono::Duration::seconds(wait);
            cache.retry_after = Some(until);
            save_cache(cache_path, &cache);
            from_cache(&cache, now, rate_limited(until))
        }
        Err(e) if error_kind(&e) == ErrorKind::Network => from_cache(&cache, now, e),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::tests::at;

    #[test]
    fn reads_the_account_next_to_the_default_dir_or_inside_another() {
        let root = tempfile::tempdir().unwrap();
        let default = root.path().join(".claude");
        let other = root.path().join(".claude-work");
        fs::create_dir_all(&default).unwrap();
        fs::create_dir_all(&other).unwrap();
        assert_eq!(account(&default), None);

        fs::write(
            root.path().join(".claude.json"),
            r#"{"projects": {}, "oauthAccount": {"displayName": "Ada", "emailAddress": "ada@example.com", "organizationName": ""}}"#,
        )
        .unwrap();
        let found = account(&default).unwrap();
        assert_eq!(found.name.as_deref(), Some("Ada"));
        assert_eq!(found.email.as_deref(), Some("ada@example.com"));
        assert_eq!(found.organization, None);
        // Another config dir does not borrow the home directory's account.
        assert_eq!(account(&other), None);

        fs::write(
            other.join(".claude.json"),
            r#"{"oauthAccount": {"displayName": "Work", "organizationName": "Example Co"}}"#,
        )
        .unwrap();
        let work = account(&other).unwrap();
        assert_eq!(work.name.as_deref(), Some("Work"));
        assert_eq!(work.organization.as_deref(), Some("Example Co"));
    }

    fn iso_at(secs: i64) -> String {
        at(secs).to_rfc3339()
    }

    #[test]
    fn parses_limits_array() {
        let payload = json!({
            "limits": [
                {"kind": "weekly_scoped", "group": "weekly", "percent": 12, "severity": "normal", "resets_at": iso_at(900),
                 "scope": {"model": {"display_name": "Opus", "id": "x"}}, "is_active": false},
                {"kind": "session", "group": "session", "percent": 41.5, "severity": "warning", "resets_at": iso_at(100), "is_active": true},
                {"kind": "weekly_all", "group": "weekly", "percent": 20, "severity": "normal", "resets_at": iso_at(800)},
                {"kind": "weekly_all", "group": "weekly", "percent": null}
            ],
            "spend": {"enabled": true, "used": {"amount_minor": 41654, "currency": "USD", "exponent": 2},
                      "limit": {"amount_minor": 50000, "currency": "USD", "exponent": 2}, "percent": 83, "severity": "normal"}
        });
        let usage = parse(&payload, Some("Max 5x".into()), at(0), Source::Live).unwrap();
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5h", "Weekly", "Weekly · Opus"]);
        assert_eq!(usage.windows[0].window_seconds, SESSION_SECONDS);
        assert_eq!(usage.windows[0].severity, Some(Level::Warn));
        assert_eq!(usage.windows[0].resets_at, Some(at(100)));
        assert_eq!(usage.windows[2].window_seconds, WEEK_SECONDS);
        assert!(!usage.limit_reached);
        let spend = usage.spend.unwrap();
        assert_eq!(spend.used, 416.54);
        assert_eq!(spend.limit, Some(500.0));
        assert_eq!(spend.currency.as_deref(), Some("USD"));
        assert_eq!(spend.level, Level::Warn);
    }

    #[test]
    fn parses_legacy_shape() {
        let payload = json!({
            "five_hour": {"utilization": 100.0, "resets_at": iso_at(50)},
            "seven_day": {"utilization": 30.0, "resets_at": null},
            "seven_day_sonnet": {"utilization": 5.0, "resets_at": iso_at(70)},
            "seven_day_oauth_apps": null,
            "extra_usage": {"is_enabled": true, "used_credits": 1250, "monthly_limit": 0, "utilization": null, "currency": "EUR", "decimal_places": 2}
        });
        let usage = parse(&payload, None, at(0), Source::Live).unwrap();
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5h", "Weekly", "Weekly · Sonnet"]);
        assert!(usage.limit_reached);
        assert_eq!(usage.windows[1].resets_at, None);
        let spend = usage.spend.unwrap();
        assert_eq!((spend.used, spend.limit), (12.5, None));
        assert_eq!(spend.currency.as_deref(), Some("EUR"));
    }

    #[test]
    fn disabled_spend_and_empty_response() {
        let payload = json!({"five_hour": {"utilization": 1, "resets_at": null}, "spend": {"enabled": false}});
        assert!(
            parse(&payload, None, at(0), Source::Live)
                .unwrap()
                .spend
                .is_none()
        );
        assert!(parse(&json!({"error": "x"}), None, at(0), Source::Live).is_err());
    }

    #[test]
    fn refusals_carry_the_api_message() {
        let body = r#"{"type": "error", "error": {"type": "permission_error", "message": "This account has no\n active subscription."}}"#;
        assert_eq!(
            refused(403, body).to_string(),
            "Claude refused usage: This account has no active subscription."
        );
        assert_eq!(
            refused(500, r#"{"message": "boom"}"#).to_string(),
            "usage request failed: HTTP 500: boom"
        );
        assert_eq!(
            refused(403, "<html>").to_string(),
            "usage request failed: HTTP 403"
        );
        assert_eq!(
            refused(502, r#"{"error": {"message": "  "}}"#).to_string(),
            "usage request failed: HTTP 502"
        );
    }

    #[test]
    fn labels_plans() {
        let plan = |kind: &str, tier: &str| {
            plan_label(&json!({"subscriptionType": kind, "rateLimitTier": tier}))
        };
        assert_eq!(
            plan("max", "default_claude_max_20x").as_deref(),
            Some("Max 20x")
        );
        assert_eq!(plan("pro", "default_claude_pro").as_deref(), Some("Pro"));
        assert_eq!(plan_label(&json!({})), None);
    }

    #[test]
    fn refresh_decision() {
        let oauth = json!({"accessToken": "a", "expiresAt": at(1000).timestamp_millis()});
        assert!(!needs_refresh(&oauth, at(0), None));
        assert!(needs_refresh(&oauth, at(800), None));
        assert!(needs_refresh(&oauth, at(0), Some("a")));
        assert!(!needs_refresh(&oauth, at(0), Some("old")));
        assert!(!needs_refresh(&json!({"accessToken": "a"}), at(0), None));
    }

    #[test]
    fn long_lived_token_is_used_as_is() {
        let dir = tempfile::tempdir().unwrap();
        let oauth = json!({"accessToken": "long", "expiresAt": 0, "refreshToken": ""});
        assert!(!needs_refresh(&oauth, at(10_000), None));
        fs::write(
            dir.path().join(".credentials.json"),
            json!({"claudeAiOauth": {"accessToken": "old", "expiresAt": 1000}})
                .to_string(),
        )
        .unwrap();
        // Expired and nothing to renew with: still tried, never an early error.
        assert_eq!(session(dir.path(), at(10_000), None).unwrap().token, "old");
        // Not unwrap_err: Session holds a token and has no Debug on purpose.
        let err = session(dir.path(), at(10_000), Some("old")).err().unwrap();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
        // The lock is free again.
        fs::File::options()
            .write(true)
            .open(dir.path().join(".credentials.json.tokensonar-lock"))
            .unwrap()
            .try_lock()
            .unwrap();
    }

    #[test]
    fn missing_credentials_is_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.json");
        let err = current(&dir.path().join("none"), &cache, at(0)).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
        fs::write(dir.path().join(".credentials.json"), r#"{"other": 1}"#).unwrap();
        let err = current(dir.path(), &cache, at(0)).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
    }

    fn cached(dir: &Path, saved_at: i64, retry_after: Option<i64>) -> PathBuf {
        let path = dir.join("cache.json");
        let cache = Cache {
            account: None,
            saved_at: Some(at(saved_at)),
            plan: Some("Pro".into()),
            payload: Some(json!({"five_hour": {"utilization": 7, "resets_at": null}})),
            retry_after: retry_after.map(at),
        };
        fs::write(&path, serde_json::to_string(&cache).unwrap()).unwrap();
        path
    }

    #[test]
    fn fresh_cache_is_served_without_a_request() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".credentials.json"), "{}").unwrap();
        let path = cached(dir.path(), 1000, None);
        let usage = current(dir.path(), &path, at(1030)).unwrap();
        assert_eq!(usage.source, Source::Live);
        assert_eq!(usage.observed_at, at(1000));
        assert_eq!(usage.plan.as_deref(), Some("Pro"));
    }

    #[test]
    fn backoff_serves_cache_marked_stale() {
        let dir = tempfile::tempdir().unwrap();
        let path = cached(dir.path(), 1000, Some(5000));
        let usage = current(dir.path(), &path, at(2000)).unwrap();
        assert_eq!(usage.source, Source::Cache { saved_at: at(1000) });
        assert!(usage.live_error.unwrap().contains("rate limited"));
        let path = cached(dir.path(), 0, Some(100_000_000));
        let err = current(dir.path(), &path, at(90_000)).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::RateLimited);
    }

    #[test]
    fn another_accounts_cache_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = cached(dir.path(), 1000, Some(5000));
        // The folder now holds a sign-in to another account, and no token:
        // the old account's backoff and numbers are not shown for it.
        fs::write(
            dir.path().join(".claude.json"),
            json!({"oauthAccount": {"accountUuid": "new"}}).to_string(),
        )
        .unwrap();
        let err = current(dir.path(), &path, at(2000)).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
    }

    #[test]
    fn cache_file_depends_on_home() {
        let a = cache_file(Path::new("/c"), Path::new("/h/.claude"));
        let b = cache_file(Path::new("/c"), Path::new("/h/.claude-work"));
        assert_ne!(a, b);
        assert!(a.starts_with("/c"));
    }
}
