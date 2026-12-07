// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

//! The terminal view of `tokensonar usage`: a section per window with a wide
//! block bar, the share used, and when it resets.

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};

use crate::post::format_time;
use crate::provider::Provider;
use crate::usage::{
    Account, ErrorKind, Level, Overview, ProfileReport, Report, Source, WindowView,
    format_duration,
};

const BAR_WIDTH: usize = 50;
const PARTIAL_BLOCKS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];

#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub color: bool,
    /// Columns of the bar; the rest of a line is the percentage.
    pub bar_width: usize,
}

impl Style {
    /// Colour on a terminal unless NO_COLOR is set; a bar that fits COLUMNS.
    pub fn for_stdout() -> Self {
        use std::io::IsTerminal;
        let color = std::io::stdout().is_terminal()
            && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
        let columns = std::env::var("COLUMNS")
            .ok()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(80);
        Self {
            color,
            bar_width: columns.saturating_sub(16).clamp(10, BAR_WIDTH),
        }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    fn bold(&self, text: &str) -> String {
        self.paint("1", text)
    }

    fn dim(&self, text: &str) -> String {
        self.paint("2", text)
    }

    fn level(&self, level: Level, text: &str) -> String {
        let code = match level {
            Level::Ok => "32",
            Level::Warn => "33",
            Level::Crit => "31",
        };
        self.paint(code, text)
    }

    fn line_width(&self) -> usize {
        self.bar_width + 12
    }
}

/// Full blocks plus one eighth-block for the remainder, padded with a light
/// track so the bar keeps its length.
fn bar(percent: f64, width: usize) -> (String, String) {
    let eighths =
        ((percent.clamp(0.0, 100.0) / 100.0) * (width * 8) as f64).round() as usize;
    let full = eighths / 8;
    let mut filled = "█".repeat(full);
    let mut used = full;
    if full < width && !eighths.is_multiple_of(8) {
        filled.push(PARTIAL_BLOCKS[eighths % 8]);
        used += 1;
    }
    (filled, "░".repeat(width - used))
}

/// "Current session" and friends, as each provider names its windows.
fn window_title(provider: Provider, label: &str) -> String {
    let scoped = label.strip_prefix("Weekly · ");
    match (provider, label, scoped) {
        (Provider::Claude, "5h", _) => "Current session".to_string(),
        (Provider::Claude, "Weekly", _) => "Current week (all models)".to_string(),
        (Provider::Claude, _, Some(model)) => format!("Current week ({model} only)"),
        (Provider::Codex, "5h", _) => "5-hour limit".to_string(),
        (Provider::Codex, "Weekly", _) => "Weekly limit".to_string(),
        (_, _, Some(model)) => format!("Weekly limit ({model})"),
        (_, other, None) => match other.split_once(" · ") {
            Some((name, span)) => format!("{name} ({})", span.to_lowercase()),
            None => format!("{other} limit"),
        },
    }
}

/// "5pm", "5:30pm", with the date when it is not today: "Dec 10, 5pm".
fn reset_time<Tz: TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let local = at.with_timezone(zone);
    let today = now.with_timezone(zone).date_naive();
    let clock = if local.format("%M").to_string() == "00" {
        local.format("%-I%P").to_string()
    } else {
        local.format("%-I:%M%P").to_string()
    };
    if local.date_naive() == today {
        clock
    } else if local.year() == today.year() {
        format!("{}, {clock}", local.format("%b %-d"))
    } else {
        format!("{}, {clock}", local.format("%b %-d %Y"))
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn meter(out: &mut String, style: &Style, title: &str, percent: f64, level: Level) {
    let (filled, track) = bar(percent, style.bar_width);
    out.push_str(&format!("  {}\n", style.bold(title)));
    out.push_str(&format!(
        "  {}{}  {}\n",
        style.level(level, &filled),
        style.dim(&track),
        style.level(level, &format!("{percent:>3.0}% used"))
    ));
}

fn window_section<Tz: TimeZone>(
    out: &mut String,
    style: &Style,
    provider: Provider,
    window: &WindowView,
    now: DateTime<Utc>,
    zone: &Tz,
) where
    Tz::Offset: std::fmt::Display,
{
    meter(
        out,
        style,
        &window_title(provider, &window.label),
        window.used_percent,
        window.level,
    );
    // Each note is painted on its own, so no colour code nests in another.
    let mut notes = Vec::new();
    if let Some(at) = window.resets_at {
        notes.push(style.dim(&if at <= now {
            "Resetting now".to_string()
        } else {
            format!(
                "Resets {} (in {})",
                reset_time(at, now, zone),
                format_duration(at - now)
            )
        }));
    }
    let just_before_reset = |secs: i64| {
        window.resets_at.is_some_and(|at| {
            (at - now).num_seconds() - secs < crate::usage::MIN_LOCKOUT_SECS
        })
    };
    // At the limit there is no pace left to tell; the bar says it all.
    let pace = if window.used_percent >= 100.0 {
        (None, None)
    } else {
        (window.runs_out_in_seconds, window.projected_percent)
    };
    match pace {
        // A countdown only when running out leaves a wait before the reset;
        // the colour comes from the pace level.
        (Some(secs), _) if just_before_reset(secs) => notes.push(style.level(
            window.projected_level,
            "on pace to run out just before reset",
        )),
        (Some(secs), _) => notes.push(style.level(
            window.projected_level,
            &format!(
                "out in ~{} at this rate",
                format_duration(chrono::Duration::seconds(secs))
            ),
        )),
        (None, Some(projected)) => {
            let text = format!("on track for ~{projected:.0}%");
            notes.push(match window.projected_level {
                Level::Ok => style.dim(&text),
                level => style.level(level, &text),
            })
        }
        _ => {}
    }
    if !notes.is_empty() {
        out.push_str(&format!("  {}\n", notes.join(&style.dim(" · "))));
    }
    out.push('\n');
}

fn source_note<Tz: TimeZone>(report: &Report, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let at = |t: DateTime<Utc>| t.with_timezone(zone).format("%H:%M").to_string();
    match &report.source {
        Source::Live => format!("live · {}", at(report.observed_at)),
        Source::SessionLog { .. } => {
            format!(
                "session log · {}",
                report.observed_at.with_timezone(zone).format("%m-%d %H:%M")
            )
        }
        Source::Cache { saved_at } => format!("cached · {}", at(*saved_at)),
        Source::File { .. } => format!("usage file · {}", at(report.observed_at)),
    }
}

fn header(out: &mut String, style: &Style, profile: &ProfileReport, right: &str) {
    let mut left = profile.provider.title().to_string();
    if profile.name != profile.provider.id() {
        left += &format!(" · {}", profile.name);
    }
    let plan = profile
        .report
        .as_ref()
        .and_then(|r| r.plan.as_deref())
        .map(plan_badge);
    let shown = left.chars().count() + plan.as_ref().map_or(0, |p| p.chars().count() + 3);
    // The right-hand note ends where the rule below ends.
    let gap = style
        .line_width()
        .saturating_sub(shown + right.chars().count())
        .max(2);
    let mut line = format!(" {}", style.bold(&left));
    if let Some(plan) = plan {
        // Reverse video in colour; the padding then reads as part of the badge.
        let badge = if style.color {
            style.paint("7", &format!(" {plan} "))
        } else {
            format!(" {plan} ")
        };
        line += &format!(" {badge}");
    }
    out.push_str(&format!("{line}{}{}\n", " ".repeat(gap), style.dim(right)));
    if let Some(who) = profile.account.as_ref().and_then(account_label) {
        out.push_str(&format!(" {}\n", style.dim(&who)));
    }
    out.push_str(&format!(
        " {}\n\n",
        style.dim(&"─".repeat(style.line_width()))
    ));
}

/// "Ada · Example Co": the name, or the email without one, and the organization.
fn account_label(account: &Account) -> Option<String> {
    let who = account.name.as_ref().or(account.email.as_ref())?;
    Some(match &account.organization {
        Some(org) => format!("{who} · {org}"),
        None => who.clone(),
    })
}

/// "self_serve_business_plus" -> "PLUS"; "Max 5x" -> "MAX 5X".
fn plan_badge(plan: &str) -> String {
    plan.rsplit('_').next().unwrap_or(plan).to_uppercase()
}

fn profile_section<Tz: TimeZone>(
    out: &mut String,
    style: &Style,
    profile: &ProfileReport,
    now: DateTime<Utc>,
    zone: &Tz,
) where
    Tz::Offset: std::fmt::Display,
{
    let Some(report) = &profile.report else {
        let error = profile.error.as_ref();
        let kind = error.map_or(ErrorKind::Other, |e| e.kind);
        let right = match kind {
            ErrorKind::SignIn => "sign-in needed",
            ErrorKind::RateLimited => "rate limited",
            ErrorKind::Network => "offline",
            ErrorKind::Other => "error",
        };
        header(out, style, profile, right);
        let message = error.map_or("no data", |e| e.message.as_str());
        for line in wrap(message, style.line_width() - 2) {
            out.push_str(&format!("  {}\n", style.level(Level::Crit, &line)));
        }
        if kind == ErrorKind::SignIn {
            out.push_str(&format!(
                "  {}\n",
                style.dim(&format!("Sign in: {}", profile.sign_in.argv.join(" ")))
            ));
        }
        out.push('\n');
        return;
    };

    header(out, style, profile, &source_note(report, zone));
    if let Some(e) = &report.live_error {
        for line in wrap(&format!("Live request failed: {e}"), style.line_width() - 2) {
            out.push_str(&format!("  {}\n", style.level(Level::Warn, &line)));
        }
        out.push('\n');
    }
    for window in &report.windows {
        window_section(out, style, profile.provider, window, now, zone);
    }
    if let Some(spend) = &report.spend {
        let currency = spend
            .currency
            .as_deref()
            .map(|c| format!("{c} "))
            .unwrap_or_default();
        let mut amount = format!("{currency}{:.2}", spend.used);
        if let Some(limit) = spend.limit {
            amount += &format!(" of {limit:.2} spent");
        } else {
            amount += " spent";
        }
        match spend.percent {
            Some(percent) => meter(out, style, "Extra usage", percent, spend.level),
            None => out.push_str(&format!("  {}\n", style.bold("Extra usage"))),
        }
        out.push_str(&format!("  {}\n\n", style.dim(&amount)));
    }
    let mut facts = Vec::new();
    if report.limit_reached {
        facts.push(style.level(Level::Crit, "Limit reached"));
    }
    if let Some(banked) = &report.banked_resets {
        facts.push(format!(
            "Banked resets: {} available, {} usable now",
            style.bold(&banked.available.to_string()),
            banked.usable_now
        ));
    }
    if let Some(credits) = &report.credits {
        facts.push(match (credits.unlimited, credits.balance) {
            (true, _) => "Credits: unlimited".to_string(),
            (false, Some(balance)) => format!("Credits: {balance:.2}"),
            (false, None) => "Credits: available".to_string(),
        });
    }
    for fact in &facts {
        out.push_str(&format!("  {fact}\n"));
    }
    if !facts.is_empty() {
        out.push('\n');
    }
    if let Some(post) = &report.latest_reset_post {
        out.push_str(&format!(
            "  {} {}\n",
            style.bold("Latest reset post"),
            style.dim(&format!(
                "· {} · @{} · {}",
                post.label,
                post.username,
                format_time(post.created_at)
            ))
        ));
        for line in wrap(&post.text, style.line_width() - 2) {
            out.push_str(&format!("  {line}\n"));
        }
        out.push_str(&format!("  {}\n\n", style.paint("4", &post.url)));
    }
}

pub fn overview(overview: &Overview, style: &Style) -> String {
    render_in(overview, style, Utc::now(), &Local)
}

fn render_in<Tz: TimeZone>(
    overview: &Overview,
    style: &Style,
    now: DateTime<Utc>,
    zone: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let mut out = String::new();
    for profile in &overview.profiles {
        profile_section(&mut out, style, profile, now, zone);
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{ErrorInfo, SignIn, Spend};
    use chrono::FixedOffset;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    const PLAIN: Style = Style {
        color: false,
        bar_width: 20,
    };

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn window(
        label: &str,
        used: f64,
        resets: &str,
        projected: Option<f64>,
        out: Option<i64>,
    ) -> WindowView {
        WindowView {
            label: label.into(),
            used_percent: used,
            window_seconds: 18_000,
            resets_at: Some(at(resets)),
            pace_percent: None,
            projected_percent: projected,
            runs_out_in_seconds: out,
            level: Level::Ok,
            projected_level: Level::Ok,
        }
    }

    fn profile(
        provider: Provider,
        name: &str,
        report: Option<Report>,
        error: Option<ErrorInfo>,
    ) -> ProfileReport {
        ProfileReport {
            provider,
            name: name.into(),
            home: PathBuf::from("/h"),
            usage_file: None,
            connected: false,
            sign_in_ends_at: None,
            account: None,
            sign_in: SignIn {
                argv: vec!["claude".into()],
                env: BTreeMap::new(),
            },
            report,
            error,
        }
    }

    #[test]
    fn bars_keep_their_width_and_use_eighths() {
        assert_eq!(bar(0.0, 10), (String::new(), "░".repeat(10)));
        assert_eq!(bar(100.0, 10), ("█".repeat(10), String::new()));
        assert_eq!(bar(140.0, 10), ("█".repeat(10), String::new()));
        assert_eq!(bar(35.0, 10), ("███▌".to_string(), "░".repeat(6)));
        for p in 0..=100 {
            let (filled, track) = bar(p as f64, 17);
            assert_eq!(filled.chars().count() + track.chars().count(), 17, "{p}");
        }
    }

    #[test]
    fn names_windows_like_each_provider() {
        assert_eq!(window_title(Provider::Claude, "5h"), "Current session");
        assert_eq!(
            window_title(Provider::Claude, "Weekly"),
            "Current week (all models)"
        );
        assert_eq!(
            window_title(Provider::Claude, "Weekly · Opus"),
            "Current week (Opus only)"
        );
        assert_eq!(window_title(Provider::Codex, "5h"), "5-hour limit");
        assert_eq!(
            window_title(Provider::Codex, "Code review · Weekly"),
            "Code review (weekly)"
        );
        assert_eq!(window_title(Provider::Codex, "2d"), "2d limit");
    }

    #[test]
    fn reset_times_read_like_a_clock() {
        let zone = FixedOffset::east_opt(5 * 3600).unwrap();
        let now = at("2026-12-04T07:00:00Z");
        assert_eq!(reset_time(at("2026-12-04T12:00:00Z"), now, &zone), "5pm");
        assert_eq!(reset_time(at("2026-12-04T12:30:00Z"), now, &zone), "5:30pm");
        assert_eq!(
            reset_time(at("2026-12-10T04:00:00Z"), now, &zone),
            "Dec 10, 9am"
        );
        assert_eq!(
            reset_time(at("2027-01-02T04:00:00Z"), now, &zone),
            "Jan 2 2027, 9am"
        );
    }

    #[test]
    fn running_out_just_before_reset_is_not_a_countdown() {
        let zone = FixedOffset::east_opt(0).unwrap();
        let now = at("2026-12-04T07:00:00Z");
        let mut out = String::new();
        // 3 of 5 hours gone at 61%: out about 5 minutes before the reset.
        let close = WindowView {
            projected_level: Level::Warn,
            ..window("5h", 61.0, "2026-12-04T09:00:00Z", Some(101.7), Some(6905))
        };
        window_section(&mut out, &PLAIN, Provider::Claude, &close, now, &zone);
        assert!(
            out.contains("on pace to run out just before reset"),
            "{out}"
        );
        assert!(!out.contains("out in ~"), "{out}");
        // 5 of 7 days gone at 75%: out 8 hours before the reset, under a
        // tenth of the week, so amber, with a countdown in amber.
        let colour = Style {
            color: true,
            bar_width: 20,
        };
        let mut out = String::new();
        let early = WindowView {
            window_seconds: 7 * 86400,
            projected_level: Level::Warn,
            ..window(
                "7d",
                75.0,
                "2026-12-06T07:00:00Z",
                Some(105.0),
                Some(144_000),
            )
        };
        window_section(&mut out, &colour, Provider::Claude, &early, now, &zone);
        assert!(
            out.contains("\x1b[33mout in ~1d 16h at this rate\x1b[0m"),
            "{out:?}"
        );
        assert!(!out.contains("just before reset"), "{out}");
        // Already at the limit: no pace caption at all.
        let mut out = String::new();
        let full = WindowView {
            projected_level: Level::Crit,
            ..window("5h", 100.0, "2026-12-04T07:20:00Z", Some(140.0), Some(0))
        };
        window_section(&mut out, &PLAIN, Provider::Claude, &full, now, &zone);
        assert!(
            !out.contains("just before reset") && !out.contains("out in"),
            "{out}"
        );
    }

    #[test]
    fn renders_a_claude_profile() {
        let zone = FixedOffset::east_opt(5 * 3600).unwrap();
        let now = at("2026-12-04T07:00:00Z");
        let report = Report {
            source: Source::Cache {
                saved_at: at("2026-12-04T06:58:00Z"),
            },
            observed_at: at("2026-12-04T06:58:00Z"),
            plan: Some("Max 5x".into()),
            limit_reached: false,
            banked_resets: None,
            credits: None,
            spend: Some(Spend {
                used: 12.5,
                limit: Some(50.0),
                currency: Some("USD".into()),
                percent: Some(25.0),
                level: Level::Ok,
            }),
            live_error: Some("rate limited".into()),
            windows: vec![
                window("5h", 35.0, "2026-12-04T12:00:00Z", Some(61.0), None),
                WindowView {
                    projected_level: Level::Crit,
                    ..window(
                        "Weekly · Opus",
                        80.0,
                        "2026-12-10T04:00:00Z",
                        None,
                        Some(3600),
                    )
                },
            ],
            headline: Some(1),
            latest_reset_post: None,
        };
        let doc = Overview {
            schema: crate::usage::SCHEMA,
            generated_at: now,
            profiles: vec![profile(Provider::Claude, "claude", Some(report), None)],
        };
        let text = render_in(&doc, &PLAIN, now, &zone);
        let expected = format!(
            " Claude  MAX 5X {}cached · 11:58\n {}\n\n  Live request failed: rate\n  limited\n\n  Current session\n  {}   35% used\n  Resets 5pm (in 5h 0m) · on track for ~61%\n\n  Current week (Opus only)\n  {}   80% used\n  Resets Dec 10, 9am (in 5d 21h) · out in ~1h 0m at this rate\n\n  Extra usage\n  {}   25% used\n  USD 12.50 of 50.00 spent\n",
            " ".repeat(32 - 15 - 14),
            "─".repeat(32),
            "███████░░░░░░░░░░░░░",
            "████████████████░░░░",
            "█████░░░░░░░░░░░░░░░",
        );
        assert_eq!(text, expected);
        assert!(!text.contains('\x1b'));
    }

    /// The terminal sample in the README: two live profiles at 10:00 UTC.
    fn readme_sample(color: bool) -> String {
        let now = at("2027-01-05T10:00:00Z");
        let live = |plan: &str, windows, spend| Report {
            source: Source::Live,
            observed_at: now,
            plan: Some(plan.into()),
            limit_reached: false,
            banked_resets: None,
            credits: None,
            spend,
            live_error: None,
            windows,
            headline: Some(0),
            latest_reset_post: None,
        };
        let week = |label, used, resets, projected, out| WindowView {
            window_seconds: 7 * 86400,
            ..window(label, used, resets, projected, out)
        };
        let mut codex = profile(
            Provider::Codex,
            "codex",
            Some(live(
                "plus",
                vec![
                    window("5h", 35.0, "2027-01-05T12:10:00Z", Some(62.0), None),
                    WindowView {
                        projected_level: Level::Crit,
                        ..week(
                            "Weekly",
                            30.0,
                            "2027-01-11T10:00:00Z",
                            None,
                            Some(201_600),
                        )
                    },
                ],
                None,
            )),
            None,
        );
        codex.account = Some(Account {
            name: Some("Ada Example".into()),
            email: None,
            organization: None,
        });
        let mut claude = profile(
            Provider::Claude,
            "claude",
            Some(live(
                "pro",
                vec![
                    window("5h", 62.0, "2027-01-05T11:05:00Z", Some(79.0), None),
                    week("Weekly", 28.0, "2027-01-08T10:00:00Z", Some(49.0), None),
                    week(
                        "Weekly · Fable",
                        12.0,
                        "2027-01-08T10:00:00Z",
                        Some(21.0),
                        None,
                    ),
                ],
                Some(Spend {
                    used: 12.5,
                    limit: Some(50.0),
                    currency: Some("USD".into()),
                    percent: Some(25.0),
                    level: Level::Ok,
                }),
            )),
            None,
        );
        claude.account = Some(Account {
            name: Some("Ada".into()),
            email: None,
            organization: Some("Example Co".into()),
        });
        let doc = Overview {
            schema: crate::usage::SCHEMA,
            generated_at: now,
            profiles: vec![codex, claude],
        };
        let style = Style {
            color,
            bar_width: 30,
        };
        render_in(&doc, &style, now, &FixedOffset::east_opt(0).unwrap())
    }

    /// Writes the sample in colour to `$README_SAMPLE_OUT`, for
    /// scripts/terminal_sample.py to draw terminal.png from.
    #[test]
    #[ignore]
    fn readme_sample_in_colour() {
        let path =
            std::env::var_os("README_SAMPLE_OUT").expect("README_SAMPLE_OUT is not set");
        std::fs::write(path, readme_sample(true)).unwrap();
    }

    #[test]
    fn readme_has_the_sample_as_plain_text() {
        let readme = include_str!("../README.md");
        let sample = format!("```\n{}```\n", readme_sample(false));
        assert!(readme.contains(&sample), "README.md lacks:\n{sample}");
    }

    #[test]
    fn readme_sample_is_coloured_by_level() {
        let text = readme_sample(true);
        assert!(
            text.contains("\x1b[31mout in ~2d 8h at this rate\x1b[0m"),
            "{text}"
        );
        assert!(text.contains("\x1b[32m 35% used\x1b[0m"), "{text}");
    }

    #[test]
    fn renders_errors_with_the_sign_in_command() {
        let doc = Overview {
            schema: crate::usage::SCHEMA,
            generated_at: Utc::now(),
            profiles: vec![profile(
                Provider::Claude,
                "claude-work",
                None,
                Some(ErrorInfo {
                    kind: ErrorKind::SignIn,
                    message: "the Claude sign-in has expired".into(),
                }),
            )],
        };
        let text = render_in(&doc, &PLAIN, Utc::now(), &Utc);
        assert!(text.starts_with(" Claude · claude-work "), "{text}");
        assert!(text.contains("sign-in needed"));
        assert!(text.contains("  the Claude sign-in has expired\n  Sign in: claude\n"));
    }

    #[test]
    fn shows_the_account_under_the_title() {
        let mut signed_in = profile(Provider::Claude, "claude", None, None);
        signed_in.account = Some(Account {
            name: Some("Ada".into()),
            email: Some("ada@example.com".into()),
            organization: Some("Example Co".into()),
        });
        let mut email_only = profile(Provider::Codex, "codex", None, None);
        email_only.account = Some(Account {
            name: None,
            email: Some("ada@example.com".into()),
            organization: None,
        });
        let doc = Overview {
            schema: crate::usage::SCHEMA,
            generated_at: Utc::now(),
            profiles: vec![signed_in, email_only],
        };
        let text = render_in(&doc, &PLAIN, Utc::now(), &Utc);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with(" Claude"), "{text}");
        assert_eq!(lines[1], " Ada · Example Co");
        assert!(lines[2].starts_with(" ─"), "{text}");
        assert!(text.contains("\n ada@example.com\n ─"), "{text}");
    }

    #[test]
    fn colour_only_when_asked() {
        let style = Style {
            color: true,
            bar_width: 10,
        };
        assert_eq!(style.level(Level::Crit, "x"), "\x1b[31mx\x1b[0m");
        assert_eq!(style.dim(""), "");
    }

    #[test]
    fn wraps_words() {
        assert_eq!(wrap("aa bb cc", 5), ["aa bb", "cc"]);
        assert_eq!(wrap("  ", 5), Vec::<String>::new());
    }
}
