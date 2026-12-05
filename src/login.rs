// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

//! `tokensonar login`: signs in to Claude or Codex in the browser without
//! their command-line tools, with the same OAuth clients those tools use, and
//! keeps the tokens in tokensonar's own folder in the shape each tool writes,
//! so the usage code reads and renews them like any other sign-in.

use std::fs;
use std::io::{BufRead as _, ErrorKind as IoErrorKind, Read as _, Write as _};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use ring::rand::SecureRandom as _;
use serde_json::{Value, json};

use crate::provider::Provider;
use crate::usage::files::{Lock, write_private};
use crate::usage::{self, Profile, claude, codex, connected_home};
use crate::{debug, warn};

const CLAUDE_AUTHORIZE_URL: &str = "https://claude.com/cai/oauth/authorize";
/// Shows the code to paste, for a browser that cannot reach this machine.
const CLAUDE_CODE_REDIRECT: &str = "https://platform.claude.com/oauth/code/callback";
const CLAUDE_SCOPES: &str = "user:profile user:inference";
const CODEX_SCOPES: &str = "openid profile email offline_access";
/// The Codex client only accepts its sign-in on these local ports.
const CODEX_PORTS: [u16; 2] = [1455, 1457];
const BROWSER_WAIT: Duration = Duration::from_secs(10 * 60);
const DEVICE_WAIT: Duration = Duration::from_secs(15 * 60);
const DEFAULT_EXPIRES_IN: i64 = 8 * 3600;

pub const DEFAULT_NAME: &str = "connected";

pub struct Options {
    pub provider: Provider,
    pub name: String,
    /// Paste a code (Claude) or enter one on another device (Codex) instead
    /// of the browser coming back to this machine.
    pub code: bool,
    pub json: bool,
    pub open_browser: bool,
}

/// A name that is safe as a folder name and in a profile spec.
pub fn check_name(name: &str) -> Result<()> {
    if !usage::is_login_name(name) {
        bail!(
            "the name {name:?} must be 1 to 32 letters, digits, - or _, starting with a letter or digit, and not codex or claude"
        );
    }
    Ok(())
}

/// Progress for a person, or JSON lines for the Settings window.
struct Reporter {
    json: bool,
}

impl Reporter {
    fn emit(&self, event: Value, text: &str) {
        if self.json {
            println!("{event}");
        } else {
            println!("{text}");
        }
        let _ = std::io::stdout().flush();
    }
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("no random source"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// PKCE S256: the challenge sent first, the verifier only with the code.
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(ring::digest::digest(
        &ring::digest::SHA256,
        verifier.as_bytes(),
    ))
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn form(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{k}={}", encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match std::str::from_utf8(&bytes[i + 1..i + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| decode(v))
}

/// The local end the browser comes back to: one port on both loopback
/// addresses, since `localhost` may resolve to either.
struct Callback {
    listeners: Vec<TcpListener>,
    port: u16,
}

impl Callback {
    fn listen(port: u16) -> std::io::Result<Self> {
        // A free port of the system's choosing may still be taken on ::1.
        let attempts = if port == 0 { 5 } else { 1 };
        let mut result = Self::listen_once(port);
        for _ in 1..attempts {
            match &result {
                Err(e) if e.kind() == IoErrorKind::AddrInUse => {
                    result = Self::listen_once(port)
                }
                _ => break,
            }
        }
        result
    }

    fn listen_once(port: u16) -> std::io::Result<Self> {
        let first = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let port = first.local_addr()?.port();
        let mut listeners = vec![first];
        // `localhost` may reach either address; a port that something else
        // holds on ::1 would take the browser's answer there.
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(v6) => listeners.push(v6),
            Err(e) if e.kind() == IoErrorKind::AddrInUse => return Err(e),
            Err(e) => debug!("no IPv6 sign-in listener: {e}"),
        }
        for listener in &listeners {
            listener.set_nonblocking(true)?;
        }
        Ok(Self { listeners, port })
    }

    /// The code the browser brings to `path`, checked against `state`.
    fn wait(&self, path: &str, state: &str, provider: Provider) -> Result<String> {
        let deadline = Instant::now() + BROWSER_WAIT;
        loop {
            for listener in &self.listeners {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if let Some(outcome) = answer(stream, path, state, provider) {
                            return outcome;
                        }
                    }
                    Err(e) if e.kind() == IoErrorKind::WouldBlock => {}
                    Err(e) => return Err(e).context("the local sign-in server failed"),
                }
            }
            if Instant::now() > deadline {
                bail!("no answer from the browser within 10 minutes");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn page(title: &str, text: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>Token Sonar</title>\
         <style>body{{font-family:sans-serif;max-width:32em;margin:4em auto;text-align:center}}</style>\
         </head><body><h1>{title}</h1><p>{text}</p></body></html>"
    )
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if let Err(e) = stream.write_all(reply.as_bytes()) {
        debug!("cannot answer the browser: {e}");
    }
}

/// None for a request that is not the sign-in (a favicon, a probe), so the
/// wait goes on; otherwise the code or why there is none.
fn answer(
    mut stream: TcpStream,
    path: &str,
    state: &str,
    provider: Provider,
) -> Option<Result<String>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => request.extend_from_slice(&chunk[..n]),
        }
    }
    let request = String::from_utf8_lossy(&request);
    let target = request
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .to_string();
    let (route, query) = target.split_once('?').unwrap_or((&target, ""));
    if route != path {
        respond(&mut stream, "404 Not Found", &page("Not found", ""));
        return None;
    }
    let failed = |stream: &mut TcpStream, why: String| {
        respond(
            stream,
            "400 Bad Request",
            &page("Sign-in failed", &html_escape(&why)),
        );
        Some(Err(anyhow!(why)))
    };
    // Anything on this machine can reach the port, so only an answer that
    // carries this sign-in's state may end it; an error carries it too.
    if query_param(query, "state").as_deref() != Some(state) {
        respond(
            &mut stream,
            "400 Bad Request",
            &page("Sign-in failed", "This answer belongs to another sign-in."),
        );
        return None;
    }
    if let Some(error) = query_param(query, "error") {
        let detail = query_param(query, "error_description").unwrap_or(error);
        return failed(&mut stream, format!("the sign-in was refused: {detail}"));
    }
    let Some(code) = query_param(query, "code").filter(|c| !c.is_empty()) else {
        return failed(&mut stream, "the browser brought no code".to_string());
    };
    respond(
        &mut stream,
        "200 OK",
        &page(
            &format!("Signed in to {}", provider.title()),
            "You can close this tab and go back to Token Sonar.",
        ),
    );
    Some(Ok(code))
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn open_browser(url: &str) {
    let opened = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(e) = opened {
        warn!("cannot open the browser ({e}); open the address above yourself");
    }
}

fn show_url(reporter: &Reporter, options: &Options, url: &str) {
    let text = if options.open_browser {
        format!("Opening the browser to sign in. If it does not open, visit:\n  {url}")
    } else {
        format!("To sign in, open this address in a browser:\n  {url}")
    };
    reporter.emit(json!({"event": "open", "url": url}), &text);
    if options.open_browser {
        open_browser(url);
    }
}

/// POSTs and returns the status with the body.
fn post(url: &str, content_type: &str, body: String) -> Result<(u16, String)> {
    debug!("POST {url}");
    let host = url.split('/').nth(2).unwrap_or(url);
    let mut response = usage::http_agent()
        .post(url)
        .header("Content-Type", content_type)
        .header("Accept", "application/json")
        .send(body)
        .map_err(|e| usage::network_error(host, e))?;
    let status = response.status().as_u16();
    let text = match response.body_mut().read_to_string() {
        Ok(text) => text,
        // An answer cut off after the server said yes cannot be asked for
        // again (a device code is approved once); anything else can.
        Err(e) if (200..300).contains(&status) => {
            bail!("the answer from {host} was cut off ({e}); sign in again")
        }
        Err(e) => {
            return Err(usage::fail(
                usage::ErrorKind::Network,
                format!("reading the answer from {host} failed: {e}"),
            ));
        }
    };
    Ok((status, text))
}

fn api_detail(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("error_description"))
                .or_else(|| v.get("message"))
                .or_else(|| v.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .map(|m| format!(": {}", m.chars().take(300).collect::<String>()))
        .unwrap_or_default()
}

fn token_answer(what: &str, (status, body): (u16, String)) -> Result<Value> {
    if !(200..300).contains(&status) {
        bail!("{what} failed: HTTP {status}{}", api_detail(&body));
    }
    serde_json::from_str(&body).with_context(|| format!("{what}: the answer is not JSON"))
}

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn prepare_home(home: &Path) -> Result<()> {
    fs::create_dir_all(home)
        .with_context(|| format!("cannot create {}", home.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(home, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot make {} private", home.display()))?;
    }
    Ok(())
}

/// A cached answer of the previous account must not show for the new one.
fn forget_cache(home: &Path) {
    if let Ok(dir) = usage::cache_dir() {
        let _ = fs::remove_file(claude::cache_file(&dir, home));
    }
}

fn claude_login(options: &Options, reporter: &Reporter, home: &Path) -> Result<()> {
    let verifier = random_token()?;
    let state = random_token()?;
    let callback = if options.code {
        None
    } else {
        Some(Callback::listen(0).context("cannot listen on localhost; try --code")?)
    };
    let redirect = match &callback {
        Some(c) => format!("http://localhost:{}/callback", c.port),
        None => CLAUDE_CODE_REDIRECT.to_string(),
    };
    let url = format!(
        "{CLAUDE_AUTHORIZE_URL}?{}",
        form(&[
            ("code", "true"),
            ("client_id", claude::CLIENT_ID),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", CLAUDE_SCOPES),
            ("code_challenge", &challenge(&verifier)),
            ("code_challenge_method", "S256"),
            ("state", &state),
        ])
    );
    show_url(reporter, options, &url);
    let code = match &callback {
        Some(c) => c.wait("/callback", &state, Provider::Claude)?,
        None => {
            reporter.emit(
                json!({"event": "paste"}),
                "Paste the code the page shows, then press Enter:",
            );
            let mut line = String::new();
            std::io::stdin()
                .lock()
                .read_line(&mut line)
                .context("cannot read the code")?;
            let line = line.trim();
            // The page shows CODE#STATE.
            let (code, pasted_state) = line.split_once('#').unwrap_or((line, ""));
            if code.is_empty() {
                bail!("no code was pasted");
            }
            if !pasted_state.is_empty() && pasted_state != state {
                bail!("the code belongs to another sign-in; start again");
            }
            code.to_string()
        }
    };

    let tokens = token_answer(
        "the token exchange",
        post(
            claude::TOKEN_URL,
            "application/json",
            json!({
                "grant_type": "authorization_code",
                "code": code,
                "state": state,
                "client_id": claude::CLIENT_ID,
                "redirect_uri": redirect,
                "code_verifier": verifier,
            })
            .to_string(),
        )?,
    )?;
    let access = text(&tokens, "/access_token")
        .ok_or_else(|| anyhow!("the token answer has no access_token"))?;
    // The plan and the account name, as Claude Code records them; a sign-in
    // works without them, so a failure here only leaves them out.
    let profile = claude_profile(access)
        .inspect_err(|e| warn!("signed in, but the account details are missing: {e:#}"))
        .ok();
    let (credentials, account) = claude_files(&tokens, profile.as_ref(), Utc::now())?;
    prepare_home(home)?;
    // A renewal of the sign-in this replaces reads and writes under this lock.
    let _lock = Lock::acquire(&claude::credentials_path(home))?;
    write_private(
        &claude::credentials_path(home),
        &serde_json::to_string_pretty(&credentials)?,
    )?;
    write_private(
        &home.join(".claude.json"),
        &serde_json::to_string_pretty(&account)?,
    )?;
    forget_cache(home);
    Ok(())
}

/// `.credentials.json` and `.claude.json` as Claude Code writes them, from
/// the token answer and the account profile.
fn claude_files(
    tokens: &Value,
    profile: Option<&Value>,
    now: DateTime<Utc>,
) -> Result<(Value, Value)> {
    let access = text(tokens, "/access_token")
        .ok_or_else(|| anyhow!("the token answer has no access_token"))?;
    let in_ms =
        |seconds: i64| (now + chrono::Duration::seconds(seconds)).timestamp_millis();
    let mut oauth = json!({
        "accessToken": access,
        "refreshToken": text(tokens, "/refresh_token").unwrap_or(""),
        "expiresAt": in_ms(tokens.get("expires_in").and_then(Value::as_i64).unwrap_or(DEFAULT_EXPIRES_IN)),
        "scopes": text(tokens, "/scope").unwrap_or(CLAUDE_SCOPES).split(' ').collect::<Vec<_>>(),
    });
    if let Some(seconds) = tokens
        .get("refresh_token_expires_in")
        .and_then(Value::as_i64)
    {
        oauth["refreshTokenExpiresAt"] = json!(in_ms(seconds));
    }
    let mut account = json!({});
    if let Some(profile) = profile {
        // Claude Code stores only the plans it knows, and nothing for the rest.
        if let Some(kind) = text(profile, "/organization/organization_type")
            .and_then(|kind| kind.strip_prefix("claude_"))
            .filter(|kind| ["max", "pro", "enterprise", "team"].contains(kind))
        {
            oauth["subscriptionType"] = json!(kind);
        }
        if let Some(tier) = text(profile, "/organization/rate_limit_tier") {
            oauth["rateLimitTier"] = json!(tier);
        }
        for (key, pointer) in [
            ("displayName", "/account/display_name"),
            ("emailAddress", "/account/email"),
            ("organizationName", "/organization/name"),
            ("accountUuid", "/account/uuid"),
        ] {
            if let Some(value) = text(profile, pointer) {
                account[key] = json!(value);
            }
        }
    }
    Ok((
        json!({"claudeAiOauth": oauth}),
        json!({"oauthAccount": account}),
    ))
}

fn claude_profile(token: &str) -> Result<Value> {
    debug!("GET {}", claude::PROFILE_URL);
    let mut response = usage::http_agent()
        .get(claude::PROFILE_URL)
        .header("Authorization", format!("Bearer {token}"))
        .header("anthropic-beta", claude::BETA_HEADER)
        .header("Accept", "application/json")
        .call()
        .map_err(|e| usage::network_error("api.anthropic.com", e))?;
    let status = response.status().as_u16();
    let body = usage::read_body("api.anthropic.com", response.body_mut())?;
    token_answer("the profile request", (status, body))
}

fn codex_device_code(reporter: &Reporter) -> Result<(String, String)> {
    let base = format!("{}/api/accounts", codex::ISSUER);
    let (status, body) = post(
        &format!("{base}/deviceauth/usercode"),
        "application/json",
        json!({"client_id": codex::CLIENT_ID}).to_string(),
    )?;
    if status == 404 {
        bail!("sign-in with a code is not available; use the browser sign-in");
    }
    let start = token_answer("the device code request", (status, body))?;
    let device_auth_id = text(&start, "/device_auth_id")
        .ok_or_else(|| anyhow!("the device code answer has no device_auth_id"))?
        .to_string();
    let user_code = text(&start, "/user_code")
        .or_else(|| text(&start, "/usercode"))
        .ok_or_else(|| anyhow!("the device code answer has no user code"))?
        .to_string();
    let interval = start
        .get("interval")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
        .unwrap_or(5)
        .clamp(1, 60);
    let url = format!("{}/codex/device", codex::ISSUER);
    reporter.emit(
        json!({"event": "device", "url": url, "code": user_code}),
        &format!("Open {url} on any device, sign in, and enter the code {user_code}"),
    );
    let deadline = Instant::now() + DEVICE_WAIT;
    loop {
        let answer = post(
            &format!("{base}/deviceauth/token"),
            "application/json",
            json!({"device_auth_id": device_auth_id, "user_code": user_code}).to_string(),
        );
        // A dropped connection is no reason to make the person start over.
        let (status, body) = match answer {
            Err(e) if usage::error_kind(&e) == usage::ErrorKind::Network => {
                warn!("{e:#}; trying again");
                (0, String::new())
            }
            answer => answer?,
        };
        match status {
            0 => {}
            200..=299 => {
                let answer: Value = serde_json::from_str(&body)
                    .context("the device answer is not JSON")?;
                let code = text(&answer, "/authorization_code").ok_or_else(|| {
                    anyhow!("the device answer has no authorization_code")
                })?;
                let verifier = text(&answer, "/code_verifier")
                    .ok_or_else(|| anyhow!("the device answer has no code_verifier"))?;
                return Ok((code.to_string(), verifier.to_string()));
            }
            // Still waiting for the person to enter the code.
            403 | 404 => {}
            _ => bail!(
                "the device sign-in failed: HTTP {status}{}",
                api_detail(&body)
            ),
        }
        if Instant::now() > deadline {
            bail!("the code was not entered within 15 minutes");
        }
        std::thread::sleep(Duration::from_secs(interval));
    }
}

/// `auth.json` as the Codex CLI writes it, from the token answer.
fn codex_auth(tokens: &Value, now: DateTime<Utc>) -> Result<Value> {
    let id_token = text(tokens, "/id_token")
        .ok_or_else(|| anyhow!("the token answer has no id_token"))?;
    let access = text(tokens, "/access_token")
        .ok_or_else(|| anyhow!("the token answer has no access_token"))?;
    let account_id = codex::jwt_claims(id_token).and_then(|claims| {
        claims
            .pointer("/https:~1~1api.openai.com~1auth/chatgpt_account_id")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    Ok(json!({
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": id_token,
            "access_token": access,
            "refresh_token": text(tokens, "/refresh_token").unwrap_or(""),
            "account_id": account_id,
        },
        "last_refresh": now.to_rfc3339(),
    }))
}

fn codex_login(options: &Options, reporter: &Reporter, home: &Path) -> Result<()> {
    let (code, verifier, redirect) = if options.code {
        let (code, verifier) = codex_device_code(reporter)?;
        (
            code,
            verifier,
            format!("{}/deviceauth/callback", codex::ISSUER),
        )
    } else {
        let mut errors = Vec::new();
        let mut callback = None;
        for &port in &CODEX_PORTS {
            match Callback::listen(port) {
                Ok(listening) => {
                    callback = Some(listening);
                    break;
                }
                Err(e) => errors.push((port, e)),
            }
        }
        let Some(callback) = callback else {
            if errors
                .iter()
                .all(|(_, e)| e.kind() == IoErrorKind::AddrInUse)
            {
                bail!(
                    "ports 1455 and 1457 are in use (is `codex login` running?); close it or use --code"
                );
            }
            let causes: Vec<String> = errors
                .iter()
                .map(|(port, e)| format!("port {port}: {e}"))
                .collect();
            bail!(
                "cannot listen for the sign-in ({}); use --code",
                causes.join(", ")
            );
        };
        let verifier = random_token()?;
        let state = random_token()?;
        let redirect = format!("http://localhost:{}/auth/callback", callback.port);
        let url = format!(
            "{}/oauth/authorize?{}",
            codex::ISSUER,
            form(&[
                ("response_type", "code"),
                ("client_id", codex::CLIENT_ID),
                ("redirect_uri", &redirect),
                ("scope", CODEX_SCOPES),
                ("code_challenge", &challenge(&verifier)),
                ("code_challenge_method", "S256"),
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("state", &state),
            ])
        );
        show_url(reporter, options, &url);
        let code = callback.wait("/auth/callback", &state, Provider::Codex)?;
        (code, verifier, redirect)
    };

    let tokens = token_answer(
        "the token exchange",
        post(
            &format!("{}/oauth/token", codex::ISSUER),
            "application/x-www-form-urlencoded",
            form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("client_id", codex::CLIENT_ID),
                ("code_verifier", &verifier),
            ]),
        )?,
    )?;
    let auth = codex_auth(&tokens, Utc::now())?;
    prepare_home(home)?;
    // A renewal of the sign-in this replaces reads and writes under this lock.
    let _lock = Lock::acquire(&home.join("auth.json"))?;
    write_private(
        &home.join("auth.json"),
        &serde_json::to_string_pretty(&auth)?,
    )?;
    Ok(())
}

pub fn login(options: &Options) -> Result<()> {
    check_name(&options.name)?;
    let home = connected_home(options.provider, &options.name)?;
    let reporter = Reporter { json: options.json };
    match options.provider {
        Provider::Claude => claude_login(options, &reporter, &home)?,
        Provider::Codex => codex_login(options, &reporter, &home)?,
    }
    let profile = Profile::new(options.provider, home.clone());
    let ends_at: Option<DateTime<Utc>> = profile.sign_in_ends_at();
    let spec = profile.spec();
    let mut note = format!("Signed in to {}. Profile: {spec}", options.provider.title());
    if let Some(end) = ends_at {
        note += &format!(
            "\nThis sign-in ends on {}; connect again before then.",
            end.with_timezone(&chrono::Local).format("%a %-d %b %Y")
        );
    }
    reporter.emit(
        json!({
            "event": "done",
            "provider": options.provider.id(),
            "name": profile.name,
            "home": home,
            "spec": spec,
            "sign_in_ends_at": ends_at,
        }),
        &note,
    );
    Ok(())
}

/// Removes a sign-in made with `login`, and nothing else.
pub fn logout(provider: Provider, name: &str) -> Result<PathBuf> {
    check_name(name)?;
    let home = connected_home(provider, name)?;
    if !home.is_dir() {
        bail!(
            "no {} sign-in named {name:?} ({} does not exist)",
            provider.title(),
            home.display()
        );
    }
    // A renewal writes under this lock; once the folder is moved away, the
    // next one finds nothing to renew instead of writing it back.
    let credentials = match provider {
        Provider::Claude => claude::credentials_path(&home),
        Provider::Codex => home.join("auth.json"),
    };
    let lock = Lock::acquire(&credentials)?;
    let removing = home.with_file_name(format!(
        ".{}-{name}.removing-{}",
        provider.id(),
        std::process::id()
    ));
    fs::rename(&home, &removing)
        .with_context(|| format!("cannot remove {}", home.display()))?;
    drop(lock);
    fs::remove_dir_all(&removing)
        .with_context(|| format!("cannot remove {}", removing.display()))?;
    forget_cache(&home);
    Ok(home)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    #[test]
    fn written_sign_ins_read_back_as_the_providers_write_them() {
        let now = Utc.timestamp_opt(1_000_000, 0).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let tokens = json!({
            "access_token": "at",
            "refresh_token": "rt",
            "expires_in": 3600,
            "refresh_token_expires_in": 86400,
            "scope": "user:profile user:inference",
        });
        let profile = json!({
            "account": {"uuid": "uuid-1", "display_name": "Ada", "email": "ada@example.com"},
            "organization": {"organization_type": "claude_max", "rate_limit_tier": "t1", "name": "Example Co"},
        });
        let (credentials, account) = claude_files(&tokens, Some(&profile), now).unwrap();
        write_private(&claude::credentials_path(home), &credentials.to_string()).unwrap();
        write_private(&home.join(".claude.json"), &account.to_string()).unwrap();
        assert!(usage::has_sign_in(Provider::Claude, home));
        assert_eq!(
            claude::sign_in_ends_at(home),
            Some(now + chrono::Duration::seconds(86400))
        );
        let oauth = &credentials["claudeAiOauth"];
        assert_eq!(oauth["expiresAt"], json!((now.timestamp() + 3600) * 1000));
        assert_eq!(oauth["scopes"], json!(["user:profile", "user:inference"]));
        assert_eq!(oauth["subscriptionType"], "max");
        assert_eq!(account["oauthAccount"]["accountUuid"], "uuid-1");
        assert_eq!(claude::account_id(home), Some(Some("uuid-1".to_string())));
        let read = claude::account(home).unwrap();
        assert_eq!(read.name.as_deref(), Some("Ada"));
        assert_eq!(read.email.as_deref(), Some("ada@example.com"));

        let claims = json!({
            "email": "ada@example.com",
            "https://api.openai.com/auth": {"chatgpt_account_id": "acct-1"},
        });
        let id_token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let auth = codex_auth(
            &json!({"id_token": id_token, "access_token": "at", "refresh_token": "rt"}),
            now,
        )
        .unwrap();
        write_private(&home.join("auth.json"), &auth.to_string()).unwrap();
        assert!(usage::has_sign_in(Provider::Codex, home));
        assert_eq!(auth["tokens"]["account_id"], "acct-1");
        assert_eq!(auth["OPENAI_API_KEY"], Value::Null);
        assert_eq!(
            codex::account(home).unwrap().email.as_deref(),
            Some("ada@example.com")
        );
    }

    #[test]
    fn names_are_folder_safe() {
        for good in ["work", "a", "team_2", "x-y"] {
            check_name(good).unwrap();
        }
        for bad in [
            "",
            "-x",
            "../x",
            "a/b",
            "a b",
            "claude",
            "codex",
            &"x".repeat(33),
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pkce_challenge_matches_rfc_7636() {
        // Appendix B of RFC 7636.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let token = random_token().unwrap();
        assert_eq!(token.len(), 43);
        assert_ne!(token, random_token().unwrap());
    }

    #[test]
    fn encodes_and_decodes_query_values() {
        assert_eq!(encode("a b/c:d~"), "a%20b%2Fc%3Ad~");
        assert_eq!(
            form(&[("scope", "user:profile user:inference")]),
            "scope=user%3Aprofile%20user%3Ainference"
        );
        assert_eq!(decode("a%20b+c%2F"), "a b c/");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
        assert_eq!(
            query_param("code=x%23y&state=s", "code").as_deref(),
            Some("x#y")
        );
        assert_eq!(query_param("code=x", "state"), None);
    }

    fn send(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn callback_takes_the_code_with_the_right_state() {
        let callback = Callback::listen(0).unwrap();
        let port = callback.port;
        let browser = std::thread::spawn(move || {
            let other = send(port, "/favicon.ico");
            let ok = send(port, "/callback?code=abc%2B1&state=s1");
            (other, ok)
        });
        let code = callback.wait("/callback", "s1", Provider::Claude).unwrap();
        let (other, ok) = browser.join().unwrap();
        assert_eq!(code, "abc+1");
        assert!(other.starts_with("HTTP/1.1 404"));
        assert!(ok.starts_with("HTTP/1.1 200") && ok.contains("Signed in to Claude"));
    }

    #[test]
    fn callback_refuses_a_wrong_state_or_an_error() {
        // A wrong state, error or not, is refused and the wait goes on.
        let callback = Callback::listen(0).unwrap();
        let port = callback.port;
        let browser = std::thread::spawn(move || {
            let forged = send(port, "/callback?error=x&error_description=Gone");
            let wrong = send(port, "/callback?code=abc&state=other");
            let ok = send(port, "/callback?code=right&state=s1");
            (forged, wrong, ok)
        });
        let code = callback.wait("/callback", "s1", Provider::Codex).unwrap();
        let (forged, wrong, ok) = browser.join().unwrap();
        assert_eq!(code, "right");
        assert!(forged.starts_with("HTTP/1.1 400") && !forged.contains("Gone"));
        assert!(wrong.starts_with("HTTP/1.1 400"));
        assert!(ok.starts_with("HTTP/1.1 200"));

        let callback = Callback::listen(0).unwrap();
        let port = callback.port;
        let browser = std::thread::spawn(move || {
            send(
                port,
                "/callback?error=access_denied&error_description=No%20thanks&state=s1",
            )
        });
        let err = callback
            .wait("/callback", "s1", Provider::Codex)
            .unwrap_err();
        assert!(err.to_string().contains("No thanks"), "{err}");
        assert!(browser.join().unwrap().contains("No thanks"));
    }
}
