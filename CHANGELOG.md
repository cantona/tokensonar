# Changelog

What changed in each release of Token Sonar.

## [Unreleased]

### Added
- `tokensonar usage`: every signed-in Codex and Claude profile, with each
  usage window (5-hour, weekly, per-model weekly, code review), the time
  until it resets, the projected usage at reset, banked resets, Codex
  credits and Claude extra usage. `--json` for scripts, `--no-account` to
  leave out the signed-in name and email.
- `tokensonar profiles`: the sign-ins `usage` shows, found in `~/.codex`,
  `~/.claude`, `~/.codex-*`, `~/.claude-*` (or `_` in place of `-`),
  `CODEX_HOME` and `CLAUDE_CONFIG_DIR`, or set with `PROFILES`.
- `tokensonar watch`: reads the X accounts in `WATCH` (by default
  `@thsottiaux` for Codex and `@ClaudeDevs` for Claude), labels each reset
  post as a banked reset, a global reset or other reset news, and emails it,
  through the local sendmail or an SMTP server. `--once`, `--daemon`,
  `--dry-run` and `--test-email`.
- `tokensonar --version`.
- GNOME Shell extension (47 to 51): one top-bar item per provider, with a
  usage gauge and a pace dot that turns amber when the current pace heads
  for the limit, and red when it would lock you out for a real stretch
  before the reset. The popup has a meter per window,
  the account, plan, banked resets, credits or extra usage, the latest reset
  post, and a switch between sign-ins.
- A Settings window that sets everything up without the command line:
  panel layout, colours, sign-ins, and an Alerts page for the accounts to
  follow, the X API token, email, a test email and a background check
  (a systemd user timer, every 30 minutes by default).
- A desktop notification for a new reset post, and a switch to turn email
  off (`MAIL_ENABLED=false`) and keep only the popup and the notification.
- A Debian package, built with `cargo deb`.

[Unreleased]: https://github.com/cantona/tokensonar/commits/master
