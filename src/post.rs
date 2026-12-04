// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Context, Result};
use chrono::{DateTime, Local, TimeZone, Utc};

use crate::config::Keywords;
use crate::provider::Provider;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Post {
    pub id: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

impl Post {
    pub fn url(&self, username: &str) -> String {
        format!("https://x.com/{username}/status/{}", self.id)
    }
}

pub fn parse_x_datetime(value: &str) -> Result<DateTime<Utc>> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Ok(parsed.with_timezone(&Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f")
        .with_context(|| format!("invalid created_at {value:?}"))?;
    Ok(naive.and_utc())
}

pub fn format_time_in<Tz: TimeZone>(value: DateTime<Utc>, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    value
        .with_timezone(zone)
        .format("%Y-%m-%d %H:%M:%S (UTC%:z)")
        .to_string()
}

/// In the machine's local time zone, with the offset so the reader never has
/// to guess which zone it is.
pub fn format_time(value: DateTime<Utc>) -> String {
    format_time_in(value, &Local)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Classification {
    pub related: bool,
    pub banked: bool,
    pub global: bool,
}

impl Classification {
    /// A banked-reset mention is specific enough to notify on its own; anything
    /// else needs both a product word and a reset word.
    pub fn should_notify(&self) -> bool {
        self.related || self.banked
    }

    pub fn label(&self) -> &'static str {
        match (self.banked, self.global) {
            (true, true) => "Global + banked reset",
            (true, false) => "Banked reset",
            (false, true) => "Global reset",
            (false, false) => "Reset news",
        }
    }
}

fn contains_any(text: &str, words: &[String]) -> bool {
    words.iter().any(|word| text.contains(&word.to_lowercase()))
}

/// `official`: the account posts only about `provider` (see
/// `config::OFFICIAL_ACCOUNTS`), so no product word is needed.
pub fn classify(
    text: &str,
    keywords: &Keywords,
    provider: Provider,
    official: bool,
) -> Classification {
    let normalized = text
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let related = (official || contains_any(&normalized, keywords.product_for(provider)))
        && contains_any(&normalized, &keywords.reset);
    Classification {
        related,
        banked: contains_any(&normalized, &keywords.banked),
        global: related && contains_any(&normalized, &keywords.global),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(text: &str) -> Classification {
        classify(text, &Keywords::default(), Provider::Codex, false)
    }

    #[test]
    fn matches_codex_reset_as_global() {
        let c = kind("Codex usage limits have now been reset across all paid plans.");
        assert!(c.should_notify());
        assert!(c.global);
        assert!(!c.banked);
    }

    #[test]
    fn matches_chatgpt_work_reset_as_global() {
        let c = kind("Another usage limit reset for all ChatGPT Work users.");
        assert!(c.should_notify() && c.global);
    }

    #[test]
    fn matches_banked_reset() {
        let c = kind(
            "You can now bank a reset and use it later. Banked resets expire after 30 days.",
        );
        assert!(c.should_notify());
        assert!(c.banked);
        assert!(!c.global);
        assert_eq!(c.label(), "Banked reset");
    }

    #[test]
    fn matches_banked_and_global_together() {
        let c =
            kind("We reset Codex limits for everyone and gave everyone a banked reset.");
        assert!(c.banked && c.global);
    }

    #[test]
    fn plain_related_post_is_still_sent() {
        let c = kind("Thinking about how Codex rate limits should work.");
        assert!(c.should_notify());
        assert_eq!(c.label(), "Reset news");
    }

    #[test]
    fn rejects_unrelated_codex_post() {
        assert!(!kind("Codex shipped a new feature today.").should_notify());
    }

    #[test]
    fn rejects_reset_without_product() {
        assert!(!kind("I reset my laptop this morning.").should_notify());
    }

    #[test]
    fn global_words_alone_do_not_notify() {
        assert!(!kind("Happy new year to everyone!").should_notify());
    }

    #[test]
    fn uses_the_provider_product_words() {
        let text = "Claude Code weekly limits have been reset for everyone";
        assert!(!kind(text).should_notify());
        let c = classify(text, &Keywords::default(), Provider::Claude, false);
        assert!(c.related && c.global);
    }

    // Reset posts of @ClaudeDevs, which seldom name Claude.
    #[test]
    fn official_account_posts_need_no_product_word() {
        let claude = |text| classify(text, &Keywords::default(), Provider::Claude, true);
        for text in [
            "Update: we've gone ahead and reset 5-hour and weekly usage limits for \
             everyone, across all plans. Enjoy your weekend!",
            "We've reset 5-hour and weekly rate limits for all users on Pro and Max \
             plans. We fixed an issue that caused some Claude Code sessions to spawn \
             excessive parallel subagents, burning through usage faster than expected.",
            "We've reset 5-hour and weekly rate limits for all users.",
            "Over the past month, some of you reported Claude Code's quality had \
             slipped. We investigated, and published a post-mortem on the three issues \
             we found. All are fixed in v2.1.116+ and we've reset usage limits for all \
             subscribers.",
            "Earlier today, ~3% of Claude Code Max and Pro users hit a bug that showed \
             an incorrect weekly usage limit, and in some cases blocked them from \
             sending messages. This is fixed, and we're resetting 5-hour and weekly \
             limits for everyone affected. Apologies for the disruption.",
        ] {
            let c = claude(text);
            assert!(c.should_notify() && c.global, "{text}");
        }
        let banked = claude(
            "If you're on Pro, Max, or Team, your reset is available today in \
             Settings → Usage. Apply it any time until Oct 22.",
        );
        assert!(banked.should_notify() && banked.banked && !banked.global);
        assert!(
            !claude("Claude Opus 5.5 is now the default for paid plans.").should_notify()
        );
    }

    #[test]
    fn other_accounts_still_need_a_product_word() {
        let c = classify(
            "We've reset 5-hour and weekly rate limits for all users.",
            &Keywords::default(),
            Provider::Claude,
            false,
        );
        assert!(!c.should_notify());
    }

    #[test]
    fn whitespace_and_case_are_normalized() {
        assert!(kind("CODEX\n\nusage   LIMITS reset").should_notify());
    }

    #[test]
    fn formats_time_with_offset() {
        let value = parse_x_datetime("2026-08-24T01:02:03.000Z").unwrap();
        let zone = chrono::FixedOffset::east_opt(5 * 3600).unwrap();
        assert_eq!(
            format_time_in(value, &zone),
            "2026-08-24 06:02:03 (UTC+05:00)"
        );
        assert_eq!(
            format_time_in(value, &Utc),
            "2026-08-24 01:02:03 (UTC+00:00)"
        );
    }

    #[test]
    fn time_crosses_date_line() {
        let value = parse_x_datetime("2026-08-24T20:00:00Z").unwrap();
        let zone = chrono::FixedOffset::east_opt(5 * 3600).unwrap();
        assert_eq!(
            format_time_in(value, &zone),
            "2026-08-25 01:00:00 (UTC+05:00)"
        );
    }

    #[test]
    fn parses_time_without_zone_as_utc() {
        let value = parse_x_datetime("2026-08-24T01:02:03").unwrap();
        assert_eq!(
            format_time_in(value, &Utc),
            "2026-08-24 01:02:03 (UTC+00:00)"
        );
    }
}
