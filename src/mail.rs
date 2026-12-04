// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use lettre::message::{Mailbox, MultiPart, SinglePart, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Message, SendmailTransport, SmtpTransport, Transport as _};

use crate::config::{Config, Transport, WatchTarget};
use crate::post::{Classification, Post, format_time};

/// Delivers one matching post. An error leaves the post unconfirmed, so the
/// watcher retries it next round.
pub trait Notifier {
    fn notify(
        &self,
        target: &WatchTarget,
        post: &Post,
        kind: Classification,
    ) -> Result<()>;
}

enum MailTransport {
    Sendmail(SendmailTransport),
    Smtp(SmtpTransport),
}

pub struct Mailer {
    transport: MailTransport,
    config: Config,
}

impl Mailer {
    pub fn from_config(config: &Config) -> Result<Self> {
        let transport = if config.transport == Transport::Sendmail {
            MailTransport::Sendmail(SendmailTransport::new_with_command(
                &config.sendmail_command,
            ))
        } else {
            let builder = if config.smtp_use_ssl {
                SmtpTransport::relay(&config.smtp_host)?
            } else if config.smtp_starttls {
                SmtpTransport::starttls_relay(&config.smtp_host)?
            } else {
                SmtpTransport::builder_dangerous(&config.smtp_host)
            };
            let mut builder = builder
                .port(config.smtp_port)
                .timeout(Some(Duration::from_secs(30)));
            if !config.smtp_username.is_empty() {
                builder = builder.credentials(Credentials::new(
                    config.smtp_username.clone(),
                    config.smtp_password.clone(),
                ));
            }
            MailTransport::Smtp(builder.build())
        };
        Ok(Self {
            transport,
            config: config.clone(),
        })
    }

    pub fn send(&self, message: &Message) -> Result<()> {
        match &self.transport {
            MailTransport::Sendmail(t) => {
                t.send(message).context("sendmail delivery failed")
            }
            MailTransport::Smtp(t) => {
                t.send(message).map(|_| ()).context("SMTP delivery failed")
            }
        }
    }
}

/// For `MAIL_ENABLED=false`: sends nothing; the watcher still records the
/// post and logs it.
pub struct NoMail;

impl Notifier for NoMail {
    fn notify(&self, _: &WatchTarget, _: &Post, _: Classification) -> Result<()> {
        Ok(())
    }
}

impl Notifier for Mailer {
    fn notify(
        &self,
        target: &WatchTarget,
        post: &Post,
        kind: Classification,
    ) -> Result<()> {
        self.send(&post_message(&self.config, target, post, kind)?)
    }
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(c),
        }
    }
    out
}

fn envelope(config: &Config, subject: String) -> Result<lettre::message::MessageBuilder> {
    let from: Mailbox = config
        .mail_from
        .parse()
        .with_context(|| format!("invalid MAIL_FROM {:?}", config.mail_from))?;
    let mut builder = Message::builder().from(from).subject(subject);
    for to in &config.mail_to {
        builder = builder.to(to
            .parse()
            .with_context(|| format!("invalid MAIL_TO entry {to:?}"))?);
    }
    Ok(builder)
}

struct Bodies {
    subject: String,
    plain: String,
    html: String,
}

fn post_bodies(target: &WatchTarget, post: &Post, kind: Classification) -> Bodies {
    let timestamp = format_time(post.created_at);
    let url = post.url(&target.username);
    let label = kind.label();
    let product = target.provider.title();
    let subject = format!(
        "[{product} reset] {label} · @{} · {}",
        target.username,
        post.created_at
            .with_timezone(&chrono::Local)
            .format("%m-%d %H:%M")
    );
    let plain = format!(
        "@{user} posted about {product} usage-limit resets.\n\n\
         Type: {label}\n\
         Posted: {timestamp}\n\
         Text:\n{text}\n\n\
         Post: {url}\n\n\
         This alert comes from keyword matching. Check the post and your {product} usage page for what actually changed.",
        user = target.username,
        text = post.text,
    );
    let html = format!(
        r#"<!doctype html>
<html lang="en"><body style="font-family:system-ui,-apple-system,Segoe UI,sans-serif;line-height:1.6;color:#1f2937">
  <h2 style="margin-bottom:8px">{product} reset · {label}</h2>
  <p>@{user} posted about {product} usage-limit resets.</p>
  <p><strong>Type:</strong> {label}</p>
  <p><strong>Posted:</strong> {timestamp}</p>
  <blockquote style="margin:16px 0;padding:12px 16px;border-left:4px solid #111827;background:#f3f4f6;white-space:pre-wrap">{text}</blockquote>
  <p><a href="{url}">Open the post on X</a></p>
  <p style="font-size:12px;color:#6b7280">This alert comes from keyword matching. Check the post and your {product} usage page for what actually changed.</p>
</body></html>"#,
        user = html_escape(&target.username),
        label = html_escape(label),
        timestamp = html_escape(&timestamp),
        text = html_escape(&post.text),
        url = html_escape(&url),
    );
    Bodies {
        subject,
        plain,
        html,
    }
}

pub fn post_message(
    config: &Config,
    target: &WatchTarget,
    post: &Post,
    kind: Classification,
) -> Result<Message> {
    let Bodies {
        subject,
        plain,
        html,
    } = post_bodies(target, post, kind);
    Ok(envelope(config, subject)?
        .multipart(MultiPart::alternative_plain_html(plain, html))?)
}

pub fn test_message(config: &Config) -> Result<Message> {
    let now = format_time(Utc::now());
    let transport = match config.transport {
        Transport::Sendmail => format!("sendmail ({})", config.sendmail_command),
        Transport::Smtp => format!("SMTP ({}:{})", config.smtp_host, config.smtp_port),
    };
    Ok(
        envelope(config, "[Token Sonar] Mail test".to_string())?.singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_PLAIN)
                .body(format!(
                    "Mail delivery works.\nTransport: {transport}\nSent: {now}\n"
                )),
        )?,
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::config::Keywords;
    use crate::provider::Provider;
    use chrono::TimeZone;
    use std::path::PathBuf;

    pub fn codex_target() -> WatchTarget {
        WatchTarget {
            provider: Provider::Codex,
            username: "thsottiaux".into(),
        }
    }

    pub fn config(state_file: PathBuf) -> Config {
        Config {
            x_bearer_token: "token".into(),
            watch: vec![codex_target()],
            mail_enabled: true,
            transport: Transport::Sendmail,
            sendmail_command: "/usr/sbin/sendmail".into(),
            smtp_host: String::new(),
            smtp_port: 465,
            smtp_username: String::new(),
            smtp_password: String::new(),
            smtp_use_ssl: true,
            smtp_starttls: false,
            mail_from: "from@example.com".into(),
            mail_to: vec!["to@example.com".into(), "two@example.com".into()],
            poll_interval_seconds: 300,
            first_run_lookback_hours: 24,
            state_file,
            keywords: Keywords::default(),
        }
    }

    #[test]
    fn message_contains_time_url_and_kind() {
        let cfg = config(PathBuf::new());
        let post = Post {
            id: "123".into(),
            text: "Codex usage limits reset <b>".into(),
            created_at: Utc.with_ymd_and_hms(2026, 8, 24, 1, 2, 3).unwrap(),
        };
        let kind = Classification {
            related: true,
            banked: true,
            global: false,
        };
        let target = codex_target();
        let bodies = post_bodies(&target, &post, kind);
        let local = post.created_at.with_timezone(&chrono::Local);
        assert_eq!(
            bodies.subject,
            format!(
                "[Codex reset] Banked reset · @thsottiaux · {}",
                local.format("%m-%d %H:%M")
            )
        );
        for body in [&bodies.plain, &bodies.html] {
            assert!(body.contains(&format_time(post.created_at)));
            assert!(body.contains("https://x.com/thsottiaux/status/123"));
            assert!(body.contains("Banked reset"));
        }
        assert!(bodies.html.contains("reset &lt;b&gt;"));

        let claude = WatchTarget {
            provider: Provider::Claude,
            username: "someone".into(),
        };
        let other = post_bodies(&claude, &post, kind);
        assert!(
            other
                .subject
                .starts_with("[Claude reset] Banked reset · @someone")
        );
        assert!(other.plain.contains("Claude usage page"));

        let message = post_message(&cfg, &target, &post, kind).unwrap();
        let raw = String::from_utf8(message.formatted()).unwrap();
        assert!(raw.contains("To: to@example.com, two@example.com"), "{raw}");
        assert!(raw.contains("multipart/alternative"));
        assert_eq!(message.envelope().to().len(), 2);
    }

    #[test]
    fn escapes_html() {
        assert_eq!(
            html_escape(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#x27;"
        );
    }

    #[test]
    fn rejects_bad_address() {
        let mut cfg = config(PathBuf::new());
        cfg.mail_to = vec!["not an address".into()];
        assert!(test_message(&cfg).is_err());
    }

    #[test]
    fn smtp_mailer_builds_for_each_security_mode() {
        let mut cfg = config(PathBuf::new());
        cfg.transport = Transport::Smtp;
        cfg.smtp_host = "localhost".into();
        for (ssl, starttls) in [(true, false), (false, true), (false, false)] {
            cfg.smtp_use_ssl = ssl;
            cfg.smtp_starttls = starttls;
            assert!(matches!(
                Mailer::from_config(&cfg).unwrap().transport,
                MailTransport::Smtp(_)
            ));
        }
    }
}
