// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;

use super::files::{Lock, write_private};
use super::{
    Account, BankedResets, Credits, ErrorKind, Source, Usage, Window, duration_label,
    fail, http_agent, network_error, non_blank, read_body, renewal_agent,
};
use crate::post::parse_x_datetime;
use crate::{debug, warn};

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
pub const ISSUER: &str = "https://auth.openai.com";
const REFRESH_URL: &str = "https://auth.openai.com/oauth/token";
/// The public OAuth client id of the Codex CLI, which issued the stored token.
pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const REFRESH_MARGIN_SECS: i64 = 300;
const MAX_LOGS_SCANNED: usize = 30;
const TAIL_CHUNK: u64 = 64 * 1024;

fn epoch(value: &Value) -> Option<DateTime<Utc>> {
    Utc.timestamp_opt(value.as_i64()?, 0).single()
}

fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

fn live_window(value: &Value, prefix: &str) -> Option<Window> {
    let window_seconds = value.get("limit_window_seconds")?.as_u64()?;
    let span = duration_label(window_seconds);
    Some(Window {
        label: if prefix.is_empty() {
            span
        } else {
            format!("{prefix} · {span}")
        },
        used_percent: number(value.get("used_percent")?)?,
        window_seconds,
        resets_at: value.get("reset_at").and_then(epoch),
        severity: None,
    })
}

fn limit_windows(limits: &Value, prefix: &str) -> Vec<Window> {
    ["primary_window", "secondary_window"]
        .iter()
        .filter_map(|key| limits.get(*key).and_then(|w| live_window(w, prefix)))
        .collect()
}

fn reached(limits: &Value) -> bool {
    limits
        .get("limit_reached")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn parse_live(payload: &Value, now: DateTime<Utc>) -> Result<Usage> {
    let limits = payload
        .get("rate_limit")
        .filter(|v| v.is_object())
        .ok_or_else(|| anyhow!("usage response has no rate_limit"))?;
    let mut usage = Usage::new(Source::Live, now);
    usage.plan = payload
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::to_string);
    usage.windows = limit_windows(limits, "");
    usage.limit_reached = reached(limits)
        || payload
            .get("rate_limit_reached_type")
            .is_some_and(|v| !v.is_null());
    if let Some(review) = payload
        .get("code_review_rate_limit")
        .filter(|v| v.is_object())
    {
        usage.windows.extend(limit_windows(review, "Code review"));
    }
    for extra in payload
        .get("additional_rate_limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = extra
            .get("limit_name")
            .or_else(|| extra.get("metered_feature"))
            .and_then(Value::as_str)
            .unwrap_or("Extra");
        if let Some(limits) = extra.get("rate_limit").filter(|v| v.is_object()) {
            usage.windows.extend(limit_windows(limits, name));
        }
    }
    usage.banked_resets = payload.get("rate_limit_reset_credits").and_then(|c| {
        Some(BankedResets {
            available: c.get("available_count")?.as_u64()?,
            usable_now: c
                .get("applicable_available_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        })
    });
    usage.credits = payload.get("credits").and_then(|c| {
        let unlimited = c.get("unlimited").and_then(Value::as_bool).unwrap_or(false);
        let has = c
            .get("has_credits")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        (unlimited || has).then(|| Credits {
            unlimited,
            balance: c.get("balance").and_then(number),
        })
    });
    Ok(usage)
}

/// The claims of a JWT, read without checking its signature: only for showing
/// who signed in, never for trusting anything.
pub fn jwt_claims(token: &str) -> Option<Value> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Name and email from the ID token Codex keeps in `auth.json`.
pub fn account(codex_home: &Path) -> Option<Account> {
    let auth: Value =
        serde_json::from_slice(&fs::read(codex_home.join("auth.json")).ok()?).ok()?;
    let claims = jwt_claims(auth.pointer("/tokens/id_token")?.as_str()?)?;
    Some(Account {
        name: non_blank(claims.get("name").and_then(Value::as_str)),
        email: non_blank(claims.get("email").and_then(Value::as_str)),
        organization: None,
    })
}

fn read_auth(auth_path: &Path) -> Result<Value> {
    let raw = fs::read_to_string(auth_path).map_err(|e| {
        fail(
            ErrorKind::SignIn,
            format!(
                "cannot read {} ({e}); sign in with `codex login`",
                auth_path.display()
            ),
        )
    })?;
    serde_json::from_str(&raw)
        .with_context(|| format!("cannot parse {}", auth_path.display()))
}

fn access_token(auth: &Value, auth_path: &Path) -> Result<String> {
    auth.pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            fail(
                ErrorKind::SignIn,
                format!(
                    "{} has no ChatGPT sign-in (API-key mode has no usage limits)",
                    auth_path.display()
                ),
            )
        })
}

/// Expired or about to: the access token is a JWT with an `exp` claim.
fn expires_within(token: &str, seconds: i64) -> bool {
    jwt_claims(token)
        .and_then(|c| c.get("exp")?.as_i64())
        .is_some_and(|exp| exp - Utc::now().timestamp() < seconds)
}

fn expires_soon(token: &str) -> bool {
    expires_within(token, REFRESH_MARGIN_SECS)
}

/// Renews the access token in `auth.json` the way the Codex CLI does, under
/// the same kind of lock as the Claude renewal. `rejected` is a token the usage
/// endpoint just refused: renew unless another process already replaced it.
/// Returns the token with the account it belongs to, both read under the
/// lock, since a new sign-in may have replaced the account too.
fn renew(auth_path: &Path, rejected: Option<&str>) -> Result<(String, Option<String>)> {
    let _lock = Lock::acquire(auth_path)?;
    let mut auth = read_auth(auth_path)?;
    let current = access_token(&auth, auth_path)?;
    let replaced = rejected.is_some_and(|bad| bad != current);
    if replaced || (rejected.is_none() && !expires_soon(&current)) {
        return Ok((current, account_id(&auth)));
    }
    // A token that still works is used until the server refuses it, even
    // with nothing to renew it by.
    let still_works = rejected.is_none() && !expires_within(&current, 0);
    let Some(refresh_token) = auth
        .pointer("/tokens/refresh_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
    else {
        if still_works {
            return Ok((current, account_id(&auth)));
        }
        return Err(fail(
            ErrorKind::SignIn,
            "the Codex sign-in has no refresh token",
        ));
    };
    let tokens = match request_tokens(
        REFRESH_URL,
        &serde_json::json!({
            "client_id": CLIENT_ID,
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
            "scope": "openid profile email",
        }),
    ) {
        Ok(tokens) => tokens,
        // Early renewal is a courtesy: a token that still works is used, and
        // a refusal of it renews again.
        Err(e) if still_works => {
            warn!("cannot renew the Codex token yet, using the current one: {e:#}");
            return Ok((current, account_id(&auth)));
        }
        Err(e) => return Err(e),
    };
    if tokens
        .get("access_token")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        if still_works {
            warn!("the Codex token renewal gave no access token, using the current one");
            return Ok((current, account_id(&auth)));
        }
        bail!("the Codex token renewal gave no access token");
    }
    let entry = auth
        .get_mut("tokens")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| anyhow!("auth.json lost its tokens"))?;
    for key in ["id_token", "access_token", "refresh_token"] {
        if let Some(value) = tokens
            .get(key)
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            entry.insert(key.into(), Value::from(value));
        }
    }
    auth["last_refresh"] = Value::from(Utc::now().to_rfc3339());
    write_private(auth_path, &serde_json::to_string_pretty(&auth)?)?;
    debug!("renewed the Codex token in {}", auth_path.display());
    Ok((access_token(&auth, auth_path)?, account_id(&auth)))
}

fn account_id(auth: &Value) -> Option<String> {
    auth.pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// POSTs a token request as JSON and returns the answer, mapping a refusal
/// to a sign-in error.
fn request_tokens(url: &str, body: &Value) -> Result<Value> {
    debug!("POST {url}");
    let mut response = renewal_agent()
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(body.to_string())
        .map_err(|e| network_error("auth.openai.com", e))?;
    let status = response.status().as_u16();
    let text = read_body("auth.openai.com", response.body_mut())?;
    match status {
        200..=299 => serde_json::from_str(&text).context("token response is not JSON"),
        400 | 401 => Err(fail(ErrorKind::SignIn, "the Codex sign-in has expired")),
        429 => Err(fail(
            ErrorKind::RateLimited,
            "token renewal rate limited (HTTP 429)",
        )),
        _ => bail!("token renewal failed: HTTP {status}"),
    }
}

fn call_usage(token: &str, account: Option<&str>) -> Result<(u16, String)> {
    let mut request = http_agent()
        .get(USAGE_URL)
        .header("Authorization", format!("Bearer {token}"));
    if let Some(account) = account {
        request = request.header("ChatGPT-Account-Id", account);
    }
    debug!("GET {USAGE_URL}");
    let mut response = request
        .call()
        .map_err(|e| network_error("chatgpt.com", e))?;
    let status = response.status().as_u16();
    let body = response.body_mut().read_to_string().map_err(|e| {
        fail(
            ErrorKind::Network,
            format!("reading usage response failed: {e}"),
        )
    })?;
    Ok((status, body))
}

/// `renew`: the sign-in is tokensonar's own, so an expiring token is renewed
/// here; the Codex CLI renews its own file itself.
pub fn fetch_live(codex_home: &Path, renew_token: bool) -> Result<Usage> {
    let auth_path = codex_home.join("auth.json");
    let auth = read_auth(&auth_path)?;
    let mut account = account_id(&auth);
    let mut token = access_token(&auth, &auth_path)?;
    if renew_token && expires_soon(&token) {
        (token, account) = renew(&auth_path, None)?;
    }
    let (mut status, mut body) = call_usage(&token, account.as_deref())?;
    if renew_token && status == 401 {
        (token, account) = renew(&auth_path, Some(&token))?;
        (status, body) = call_usage(&token, account.as_deref())?;
    }
    match status {
        200..=299 => {}
        401 | 403 => {
            return Err(fail(
                ErrorKind::SignIn,
                format!(
                    "usage request refused (HTTP {status}); sign in again with `codex login`"
                ),
            ));
        }
        429 => {
            return Err(fail(
                ErrorKind::RateLimited,
                "usage request rate limited (HTTP 429)",
            ));
        }
        _ => bail!("usage request failed: HTTP {status}"),
    }
    let payload: Value =
        serde_json::from_str(&body).context("usage response is not JSON")?;
    parse_live(&payload, Utc::now())
}

fn log_window(value: &Value, observed_at: DateTime<Utc>) -> Option<Window> {
    let resets_at = value.get("resets_at").and_then(epoch).or_else(|| {
        let secs = value.get("resets_in_seconds")?.as_i64()?;
        Some(observed_at + chrono::Duration::seconds(secs))
    });
    let window_seconds = value.get("window_minutes")?.as_u64()? * 60;
    Some(Window {
        label: duration_label(window_seconds),
        used_percent: value.get("used_percent")?.as_f64()?,
        window_seconds,
        resets_at,
        severity: None,
    })
}

/// Reads one session-log line; Some only for a token_count event with limits.
pub fn parse_log_line(line: &str, path: &Path) -> Option<Usage> {
    if !line.contains("\"rate_limits\"") {
        return None;
    }
    let event: Value = serde_json::from_str(line).ok()?;
    let limits = event
        .pointer("/payload/rate_limits")
        .filter(|v| v.is_object())?;
    let observed_at = event
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|t| parse_x_datetime(t).ok())?;
    let windows: Vec<Window> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| limits.get(*key).and_then(|w| log_window(w, observed_at)))
        .collect();
    if windows.is_empty() {
        return None;
    }
    let mut usage = Usage::new(
        Source::SessionLog {
            path: path.to_path_buf(),
        },
        observed_at,
    );
    usage.plan = limits
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::to_string);
    usage.limit_reached = limits
        .get("rate_limit_reached_type")
        .is_some_and(|v| !v.is_null());
    usage.windows = windows;
    Some(usage)
}

fn collect_logs(dir: &Path, out: &mut Vec<(SystemTime, PathBuf)>) -> Result<()> {
    for entry in
        fs::read_dir(dir).with_context(|| format!("cannot list {}", dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_logs(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            out.push((entry.metadata()?.modified()?, path));
        }
    }
    Ok(())
}

/// The newest usage line in a log. Logs grow to megabytes and the wanted
/// line is near the end, so this reads backwards a chunk at a time.
fn last_usage_in(path: &Path) -> Result<Option<Usage>> {
    let mut file =
        File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut end = file.seek(SeekFrom::End(0))?;
    // Bytes after the last newline seen so far: the tail of a line whose
    // start is in an earlier chunk.
    let mut carry: Vec<u8> = Vec::new();
    let mut chunk = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(TAIL_CHUNK);
        chunk.resize((end - start) as usize, 0);
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&carry);
        let mut lines = chunk.rsplit(|b| *b == b'\n');
        // The first piece may be cut by the chunk start, unless this is the file start.
        let head = if start > 0 { lines.next_back() } else { None };
        for line in lines {
            if let Ok(text) = std::str::from_utf8(line)
                && let Some(usage) = parse_log_line(text, path)
            {
                return Ok(Some(usage));
            }
        }
        carry = head.map(<[u8]>::to_vec).unwrap_or_default();
        end = start;
    }
    Ok(None)
}

pub fn latest_from_logs(codex_home: &Path) -> Result<Usage> {
    let sessions = codex_home.join("sessions");
    let mut logs = Vec::new();
    collect_logs(&sessions, &mut logs)?;
    logs.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in logs.iter().take(MAX_LOGS_SCANNED) {
        if let Some(usage) = last_usage_in(path)? {
            return Ok(usage);
        }
    }
    bail!(
        "no rate-limit data in the {} newest logs under {}",
        MAX_LOGS_SCANNED,
        sessions.display()
    )
}

/// Live numbers when chatgpt.com answers, else the newest session log, which
/// records the limits Codex saw on its last request.
pub fn current(codex_home: &Path, renew_token: bool) -> Result<Usage> {
    let live = match fetch_live(codex_home, renew_token) {
        Ok(usage) => return Ok(usage),
        Err(e) => e,
    };
    debug!("live Codex usage failed: {live:#}");
    // A sign-in made with `tokensonar login` has no Codex session logs.
    if renew_token {
        return Err(live);
    }
    match latest_from_logs(codex_home) {
        Ok(mut usage) => {
            usage.live_error = Some(format!("{live:#}"));
            Ok(usage)
        }
        Err(log_error) => {
            Err(live.context(format!("no session log fallback either: {log_error:#}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::error_kind;
    use crate::usage::tests::at;
    use serde_json::json;
    use std::time::Duration;

    fn jwt(claims: &Value) -> String {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        format!("h.{}.s", b64.encode(claims.to_string()))
    }

    #[test]
    fn renewal_keeps_a_valid_or_replaced_token() {
        let soon = jwt(&json!({"exp": Utc::now().timestamp() + 60}));
        let later = jwt(&json!({"exp": Utc::now().timestamp() + 86_400}));
        assert!(expires_soon(&soon));
        assert!(!expires_soon(&later));
        assert!(!expires_soon("opaque"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        fs::write(
            &path,
            json!({"tokens": {"access_token": later, "refresh_token": "r"}}).to_string(),
        )
        .unwrap();
        // Not expiring and not refused: kept, with no request.
        assert_eq!(renew(&path, None).unwrap().0, later);
        // Refused, but another process already replaced it: the new one.
        assert_eq!(renew(&path, Some("old")).unwrap().0, later);
        // The lock is free again.
        fs::File::options()
            .write(true)
            .open(dir.path().join("auth.json.tokensonar-lock"))
            .unwrap()
            .try_lock()
            .unwrap();

        // Nothing to renew with: used while it works, a sign-in once refused.
        fs::write(&path, json!({"tokens": {"access_token": soon}}).to_string()).unwrap();
        assert_eq!(renew(&path, None).unwrap().0, soon);
        let err = renew(&path, Some(&soon)).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
        let expired = jwt(&json!({"exp": Utc::now().timestamp() - 60}));
        fs::write(
            &path,
            json!({"tokens": {"access_token": expired}}).to_string(),
        )
        .unwrap();
        let err = renew(&path, None).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
    }

    #[test]
    fn reads_the_account_from_the_id_token() {
        use base64::Engine as _;
        let b64 = |v: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
        };
        let token = format!(
            "{}.{}.sig",
            b64(&json!({"alg": "none"})),
            b64(&json!({"name": " Ada Example ", "email": "ada@example.com"}))
        );
        let home = tempfile::tempdir().unwrap();
        fs::write(
            home.path().join("auth.json"),
            json!({"tokens": {"id_token": token}}).to_string(),
        )
        .unwrap();
        let account = account(home.path()).unwrap();
        assert_eq!(account.name.as_deref(), Some("Ada Example"));
        assert_eq!(account.email.as_deref(), Some("ada@example.com"));

        fs::write(home.path().join("auth.json"), r#"{"OPENAI_API_KEY": "x"}"#).unwrap();
        assert_eq!(super::account(home.path()), None);
        fs::write(
            home.path().join("auth.json"),
            r#"{"tokens": {"id_token": "not-a-jwt"}}"#,
        )
        .unwrap();
        assert_eq!(super::account(home.path()), None);
    }

    #[test]
    fn parses_live_response() {
        let payload = json!({
            "plan_type": "pro",
            "rate_limit": {
                "limit_reached": false,
                "primary_window": {"used_percent": 14, "limit_window_seconds": 604800, "reset_after_seconds": 10, "reset_at": 1796894585},
                "secondary_window": {"used_percent": 40.5, "limit_window_seconds": 18000, "reset_at": 1796800000}
            },
            "rate_limit_reset_credits": {"available_count": 2, "applicable_available_count": 0},
            "credits": {"has_credits": false, "unlimited": false, "balance": null}
        });
        let usage = parse_live(&payload, at(0)).unwrap();
        assert_eq!(usage.plan.as_deref(), Some("pro"));
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "Weekly");
        assert_eq!(usage.windows[0].resets_at, Some(at(1796894585)));
        assert_eq!(usage.windows[1].label, "5h");
        assert_eq!(
            usage.banked_resets,
            Some(BankedResets {
                available: 2,
                usable_now: 0
            })
        );
        assert_eq!(usage.credits, None);
    }

    #[test]
    fn parses_review_extra_limits_and_credits() {
        let payload = json!({
            "rate_limit": {"limit_reached": false, "primary_window": {"used_percent": 1, "limit_window_seconds": 18000, "reset_at": 1}},
            "code_review_rate_limit": {"primary_window": {"used_percent": 30, "limit_window_seconds": 604800, "reset_at": 2}},
            "additional_rate_limits": [
                {"limit_name": "GPT-Fast", "rate_limit": {"primary_window": {"used_percent": 50, "limit_window_seconds": 18000, "reset_at": 3}}},
                {"limit_name": "broken", "rate_limit": null}
            ],
            "rate_limit_reached_type": "primary",
            "credits": {"has_credits": true, "unlimited": false, "balance": "12.5"}
        });
        let usage = parse_live(&payload, at(0)).unwrap();
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5h", "Code review · Weekly", "GPT-Fast · 5h"]);
        assert!(usage.limit_reached);
        assert_eq!(
            usage.credits,
            Some(Credits {
                unlimited: false,
                balance: Some(12.5)
            })
        );
    }

    #[test]
    fn live_response_with_null_secondary() {
        let payload = json!({"rate_limit": {"primary_window": {"used_percent": 1, "limit_window_seconds": 18000, "reset_at": null}, "secondary_window": null}});
        let usage = parse_live(&payload, at(0)).unwrap();
        assert_eq!(usage.windows.len(), 1);
        assert_eq!(usage.windows[0].resets_at, None);
        assert_eq!(usage.banked_resets, None);
    }

    #[test]
    fn live_response_without_rate_limit_is_error() {
        assert!(parse_live(&json!({"detail": "nope"}), at(0)).is_err());
    }

    #[test]
    fn missing_auth_is_a_sign_in_error() {
        let home = tempfile::tempdir().unwrap();
        let err = current(home.path(), false).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
        fs::write(home.path().join("auth.json"), r#"{"OPENAI_API_KEY": "x"}"#).unwrap();
        let err = fetch_live(home.path(), false).unwrap_err();
        assert_eq!(error_kind(&err), ErrorKind::SignIn);
        assert!(err.to_string().contains("API-key mode"), "{err}");
    }

    #[test]
    fn parses_session_log_line() {
        let line = r#"{"timestamp":"2026-11-26T07:40:00.000Z","type":"event_msg","payload":{"type":"token_count","info":{},"rate_limits":{"primary":{"used_percent":6.0,"window_minutes":10080,"resets_at":1796894585},"secondary":null,"plan_type":"plus","rate_limit_reached_type":null}}}"#;
        let usage = parse_log_line(line, Path::new("/x.jsonl")).unwrap();
        assert_eq!(usage.windows[0].label, "Weekly");
        assert_eq!(usage.windows[0].used_percent, 6.0);
        assert_eq!(usage.plan.as_deref(), Some("plus"));
        assert!(!usage.limit_reached);
        assert_eq!(
            usage.source,
            Source::SessionLog {
                path: PathBuf::from("/x.jsonl")
            }
        );
    }

    #[test]
    fn parses_older_log_with_relative_reset() {
        let line = r#"{"timestamp":"2026-01-01T00:00:00Z","payload":{"rate_limits":{"primary":{"used_percent":50,"window_minutes":300,"resets_in_seconds":600}}}}"#;
        let usage = parse_log_line(line, Path::new("/x")).unwrap();
        assert_eq!(usage.windows[0].label, "5h");
        assert_eq!(
            usage.windows[0].resets_at.unwrap().to_rfc3339(),
            "2026-01-01T00:10:00+00:00"
        );
    }

    #[test]
    fn ignores_log_lines_without_limits() {
        assert!(
            parse_log_line(r#"{"payload":{"type":"message"}}"#, Path::new("/x"))
                .is_none()
        );
        assert!(
            parse_log_line(
                r#"{"timestamp":"2026-01-01T00:00:00Z","payload":{"rate_limits":null}}"#,
                Path::new("/x")
            )
            .is_none()
        );
    }

    #[test]
    fn latest_from_logs_prefers_newest_file_and_last_line() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join("sessions/2026/11/26");
        fs::create_dir_all(&day).unwrap();
        let line = |pct: u32| {
            format!(
                r#"{{"timestamp":"2026-11-26T07:40:00Z","payload":{{"rate_limits":{{"primary":{{"used_percent":{pct},"window_minutes":300,"resets_at":1796894585}}}}}}}}"#
            )
        };
        fs::write(day.join("old.jsonl"), line(1) + "\n").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            day.join("new.jsonl"),
            format!("{}\n{}\n{{\"payload\":{{}}}}\n", line(2), line(3)),
        )
        .unwrap();
        let usage = latest_from_logs(home.path()).unwrap();
        assert_eq!(usage.windows[0].used_percent, 3.0);
    }

    #[test]
    fn reads_the_last_usage_line_across_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.jsonl");
        let line = |pct: u32| {
            format!(
                r#"{{"timestamp":"2026-11-26T07:40:00Z","payload":{{"rate_limits":{{"primary":{{"used_percent":{pct},"window_minutes":300,"resets_at":1796894585}}}}}}}}"#
            )
        };
        // Usage lines straddle chunk edges, then plain lines fill the last chunks.
        let mut body = String::new();
        for pct in 0..3000 {
            body += &line(pct % 100);
            body.push('\n');
        }
        body += &line(77);
        body += "\n";
        let filler = format!("{{\"payload\":{{\"text\":\"{}\"}}}}\n", "x".repeat(900));
        for _ in 0..200 {
            body += &filler;
        }
        fs::write(&path, &body).unwrap();
        assert!(body.len() as u64 > 3 * TAIL_CHUNK);
        assert_eq!(
            last_usage_in(&path).unwrap().unwrap().windows[0].used_percent,
            77.0
        );

        // Same answer as a forward scan for every cut of the file.
        for cut in [
            1,
            100,
            5000,
            TAIL_CHUNK as usize - 3,
            TAIL_CHUNK as usize + 7,
            body.len() / 2,
        ] {
            let text = &body[..cut.min(body.len())];
            fs::write(&path, text).unwrap();
            let forward = text
                .lines()
                .filter_map(|l| parse_log_line(l, &path))
                .fold(None, |_, usage| Some(usage));
            assert_eq!(last_usage_in(&path).unwrap(), forward, "cut {cut}");
        }
        fs::write(&path, "").unwrap();
        assert_eq!(last_usage_in(&path).unwrap(), None);
    }

    /// Compares the backward reader with a plain forward scan over real logs:
    /// `CODEX_LOG_CORPUS=~/.codex/sessions cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn backward_read_matches_forward_scan_on_corpus() {
        let dir = std::env::var_os("CODEX_LOG_CORPUS").expect("CODEX_LOG_CORPUS");
        let mut logs = Vec::new();
        collect_logs(Path::new(&dir), &mut logs).unwrap();
        assert!(!logs.is_empty());
        for (_, path) in &logs {
            let text = fs::read_to_string(path).unwrap();
            let forward = text
                .lines()
                .filter_map(|l| parse_log_line(l, path))
                .fold(None, |_, usage| Some(usage));
            assert_eq!(last_usage_in(path).unwrap(), forward, "{}", path.display());
        }
        eprintln!("{} logs agree", logs.len());
    }

    #[test]
    fn latest_from_logs_errors_without_data() {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir_all(home.path().join("sessions")).unwrap();
        assert!(latest_from_logs(home.path()).is_err());
        assert!(latest_from_logs(&home.path().join("missing")).is_err());
    }
}
