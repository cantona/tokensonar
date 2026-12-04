// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use anyhow::{Result, bail};
use chrono::{Duration as ChronoDuration, Utc};

use crate::config::{Config, WatchTarget};
use crate::mail::Notifier;
use crate::post::{classify, format_time};
use crate::state::{Account, LastMatch, StateStore};
use crate::x::PostSource;
use crate::{error, info};

/// Processes new posts of every watched account. Returns (posts_seen,
/// matching_posts). One account failing does not stop the others; the round
/// still fails so the caller sees it.
pub fn process_once(
    config: &Config,
    source: &dyn PostSource,
    notifier: &dyn Notifier,
    dry_run: bool,
) -> Result<(usize, usize)> {
    let store = StateStore::new(&config.state_file);
    // A dry run writes nothing, so it need not wait for a real round.
    let _lock = if dry_run { None } else { Some(store.lock()?) };
    let mut totals = (0, 0);
    let mut failed = Vec::new();
    for target in &config.watch {
        match process_account(config, target, &store, source, notifier, dry_run) {
            Ok((seen, matching)) => {
                totals.0 += seen;
                totals.1 += matching;
            }
            Err(e) => {
                error!("@{} ({}): {e:#}", target.username, target.provider.title());
                failed.push(target.key());
            }
        }
    }
    if !failed.is_empty() {
        bail!("watching failed for {}", failed.join(", "));
    }
    Ok(totals)
}

/// The cursor only moves past a matching post after it was delivered, so a
/// failed send is retried next round.
fn process_account(
    config: &Config,
    target: &WatchTarget,
    store: &StateStore,
    source: &dyn PostSource,
    notifier: &dyn Notifier,
    dry_run: bool,
) -> Result<(usize, usize)> {
    let key = target.key();
    let account = store.load()?.accounts.remove(&key).unwrap_or_default();
    let save = |account: &Account| -> Result<()> {
        // Reload so progress saved for other accounts this round is kept.
        let mut state = store.load()?;
        state.accounts.insert(key.clone(), account.clone());
        store.save(&state)
    };

    let user_id = match &account.user_id {
        Some(id) => id.clone(),
        None => source.user_id(&target.username)?,
    };
    let start_time = if account.last_seen_id.is_none() {
        info!(
            "first run for @{}: reading posts from the last {} hours",
            target.username, config.first_run_lookback_hours
        );
        Some(Utc::now() - ChronoDuration::hours(config.first_run_lookback_hours))
    } else {
        None
    };

    let mut posts =
        source.posts(&user_id, account.last_seen_id.as_deref(), start_time)?;
    // Post ids are decimal snowflakes: shorter means older, equal length compares as text.
    posts.sort_by(|a, b| (a.id.len(), &a.id).cmp(&(b.id.len(), &b.id)));

    let mut account = account;
    if posts.is_empty() {
        info!("@{}: no new posts", target.username);
        if !dry_run && account.user_id.as_deref() != Some(user_id.as_str()) {
            account.user_id = Some(user_id);
            account.updated_at = Some(Utc::now().to_rfc3339());
            save(&account)?;
        }
        return Ok((0, 0));
    }

    let mut matching = 0;
    for post in &posts {
        let url = post.url(&target.username);
        let kind = classify(
            &post.text,
            &config.keywords,
            target.provider,
            target.is_official(),
        );
        if kind.should_notify() {
            matching += 1;
            if dry_run {
                println!(
                    "[DRY-RUN {} · {}] {}\n{}\n{}\n",
                    target.provider.title(),
                    kind.label(),
                    format_time(post.created_at),
                    post.text,
                    url
                );
            } else {
                notifier.notify(target, post, kind)?;
                if config.mail_enabled {
                    info!("delivered ({}): {url}", kind.label());
                } else {
                    info!("recorded, email off ({}): {url}", kind.label());
                }
                account.last_match = Some(LastMatch {
                    provider: target.provider,
                    username: target.username.clone(),
                    id: post.id.clone(),
                    url: url.clone(),
                    label: kind.label().to_string(),
                    text: post.text.clone(),
                    created_at: post.created_at,
                });
            }
        } else {
            info!("ignoring unrelated post: {url}");
        }

        if !dry_run {
            account.user_id = Some(user_id.clone());
            account.last_seen_id = Some(post.id.clone());
            account.updated_at = Some(Utc::now().to_rfc3339());
            save(&account)?;
        }
    }
    Ok((posts.len(), matching))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail;
    use crate::post::{Classification, Post};
    use crate::provider::Provider;
    use anyhow::bail;
    use chrono::{DateTime, TimeZone};
    use std::cell::{Cell, RefCell};

    struct FakeSource {
        posts: Vec<Post>,
        user_id_calls: Cell<usize>,
        since: RefCell<Vec<Option<String>>>,
    }

    impl FakeSource {
        fn new(posts: Vec<Post>) -> Self {
            Self {
                posts,
                user_id_calls: Cell::new(0),
                since: RefCell::new(Vec::new()),
            }
        }
    }

    impl PostSource for FakeSource {
        fn user_id(&self, username: &str) -> Result<String> {
            if username == "broken" {
                bail!("no such user");
            }
            self.user_id_calls.set(self.user_id_calls.get() + 1);
            Ok("42".into())
        }
        fn posts(
            &self,
            _: &str,
            since_id: Option<&str>,
            _: Option<DateTime<Utc>>,
        ) -> Result<Vec<Post>> {
            self.since.borrow_mut().push(since_id.map(str::to_string));
            Ok(self.posts.clone())
        }
    }

    struct FakeNotifier {
        sent: RefCell<Vec<(String, &'static str)>>,
        fail: bool,
    }

    impl Notifier for FakeNotifier {
        fn notify(
            &self,
            target: &WatchTarget,
            post: &Post,
            kind: Classification,
        ) -> Result<()> {
            if self.fail {
                bail!("temporary failure");
            }
            self.sent
                .borrow_mut()
                .push((format!("{}/{}", target.username, post.id), kind.label()));
            Ok(())
        }
    }

    fn post(id: &str, text: &str) -> Post {
        Post {
            id: id.into(),
            text: text.into(),
            created_at: Utc.with_ymd_and_hms(2026, 8, 24, 1, 2, 3).unwrap(),
        }
    }

    fn account(config: &Config, key: &str) -> Account {
        StateStore::new(&config.state_file)
            .load()
            .unwrap()
            .accounts
            .get(key)
            .cloned()
            .unwrap_or_default()
    }

    fn notifier(fail: bool) -> FakeNotifier {
        FakeNotifier {
            sent: RefCell::new(Vec::new()),
            fail,
        }
    }

    #[test]
    fn sends_match_and_advances_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let config = mail::tests::config(dir.path().join("state.json"));
        let source =
            FakeSource::new(vec![post("123", "Codex usage limits have been reset.")]);
        let sent = notifier(false);
        assert_eq!(
            process_once(&config, &source, &sent, false).unwrap(),
            (1, 1)
        );
        assert_eq!(sent.sent.borrow().len(), 1);
        let state = account(&config, "codex:thsottiaux");
        assert_eq!(state.last_seen_id.as_deref(), Some("123"));
        assert_eq!(state.user_id.as_deref(), Some("42"));
        let last = state.last_match.unwrap();
        assert_eq!(last.url, "https://x.com/thsottiaux/status/123");
        assert_eq!(last.label, "Global reset");
    }

    #[test]
    fn send_failure_does_not_advance_failed_post() {
        let dir = tempfile::tempdir().unwrap();
        let config = mail::tests::config(dir.path().join("state.json"));
        let source =
            FakeSource::new(vec![post("456", "Codex usage limits have been reset.")]);
        assert!(process_once(&config, &source, &notifier(true), false).is_err());
        assert!(!config.state_file.exists());
    }

    #[test]
    fn earlier_posts_advance_before_a_failed_send() {
        let dir = tempfile::tempdir().unwrap();
        let config = mail::tests::config(dir.path().join("state.json"));
        let source = FakeSource::new(vec![
            post("20", "Codex limits reset for everyone"),
            post("9", "lunch"),
        ]);
        assert!(process_once(&config, &source, &notifier(true), false).is_err());
        let state = account(&config, "codex:thsottiaux");
        assert_eq!(state.last_seen_id.as_deref(), Some("9"));
        assert_eq!(state.last_match, None);
    }

    #[test]
    fn processes_in_numeric_id_order_and_reuses_state() {
        let dir = tempfile::tempdir().unwrap();
        let config = mail::tests::config(dir.path().join("state.json"));
        let source = FakeSource::new(vec![
            post("100", "We gave everyone a banked reset"),
            post("99", "Codex usage limits reset across all plans"),
            post("98", "unrelated"),
        ]);
        let sent = notifier(false);
        assert_eq!(
            process_once(&config, &source, &sent, false).unwrap(),
            (3, 2)
        );
        assert_eq!(
            *sent.sent.borrow(),
            vec![
                ("thsottiaux/99".to_string(), "Global reset"),
                ("thsottiaux/100".to_string(), "Banked reset")
            ]
        );
        let state = account(&config, "codex:thsottiaux");
        assert_eq!(state.last_seen_id.as_deref(), Some("100"));
        assert_eq!(state.last_match.unwrap().id, "100");

        let again = FakeSource::new(Vec::new());
        process_once(&config, &again, &sent, false).unwrap();
        assert_eq!(again.user_id_calls.get(), 0);
        assert_eq!(again.since.borrow()[0].as_deref(), Some("100"));
    }

    #[test]
    fn unrelated_post_keeps_previous_last_match() {
        let dir = tempfile::tempdir().unwrap();
        let config = mail::tests::config(dir.path().join("state.json"));
        process_once(
            &config,
            &FakeSource::new(vec![post("5", "Codex usage limits reset")]),
            &notifier(false),
            false,
        )
        .unwrap();
        process_once(
            &config,
            &FakeSource::new(vec![post("6", "lunch")]),
            &notifier(false),
            false,
        )
        .unwrap();
        let state = account(&config, "codex:thsottiaux");
        assert_eq!(state.last_seen_id.as_deref(), Some("6"));
        assert_eq!(state.last_match.unwrap().id, "5");
    }

    #[test]
    fn dry_run_sends_nothing_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let config = mail::tests::config(dir.path().join("state.json"));
        let source = FakeSource::new(vec![post("1", "Codex usage limits reset")]);
        let sent = notifier(false);
        assert_eq!(process_once(&config, &source, &sent, true).unwrap(), (1, 1));
        assert!(sent.sent.borrow().is_empty());
        assert!(!config.state_file.exists());
    }

    #[test]
    fn accounts_keep_their_own_cursor_and_keywords() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = mail::tests::config(dir.path().join("state.json"));
        config.watch.push(WatchTarget {
            provider: Provider::Claude,
            username: "someone".into(),
        });
        let source = FakeSource::new(vec![post(
            "7",
            "Claude Code limits have been reset for everyone",
        )]);
        let sent = notifier(false);
        assert_eq!(
            process_once(&config, &source, &sent, false).unwrap(),
            (2, 1)
        );
        assert_eq!(
            *sent.sent.borrow(),
            vec![("someone/7".to_string(), "Global reset")]
        );
        let codex = account(&config, "codex:thsottiaux");
        let claude = account(&config, "claude:someone");
        assert_eq!(codex.last_seen_id.as_deref(), Some("7"));
        assert_eq!(codex.last_match, None);
        let last = claude.last_match.unwrap();
        assert_eq!(
            (last.provider, last.url.as_str()),
            (Provider::Claude, "https://x.com/someone/status/7")
        );
    }

    #[test]
    fn one_failing_account_does_not_stop_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = mail::tests::config(dir.path().join("state.json"));
        config.watch.insert(
            0,
            WatchTarget {
                provider: Provider::Codex,
                username: "broken".into(),
            },
        );
        let source = FakeSource::new(vec![post("8", "Codex usage limits reset")]);
        let sent = notifier(false);
        let err = process_once(&config, &source, &sent, false).unwrap_err();
        assert!(err.to_string().contains("codex:broken"), "{err}");
        assert_eq!(sent.sent.borrow().len(), 1);
        assert_eq!(
            account(&config, "codex:thsottiaux").last_seen_id.as_deref(),
            Some("8")
        );
    }
}
