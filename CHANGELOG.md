# Changelog

What changed in each release of Token Sonar.

## [Unreleased]

## [0.1.1] - 2026-12-07

### Changed
- `tokensonar` with no command prints usage after its watch round, also
  when the X check fails; `--daemon`, `--test-email` and `--dry-run` leave
  it out.
- `tokensonar icons fetch` downloads the logos from LobeHub Icons instead of
  thesvg.org, which adds a colour Codex logo for the colour icon style. Run
  it again to get it.

### Fixed
- In the colour icon style, a fetched black-and-white logo no longer takes
  the place of a colour icon: with logos fetched by 0.1.0, Codex shows its
  built-in colour icon until `tokensonar icons fetch` runs again.
- In the popup, a fetched logo lines up with the meters below it instead of
  sitting 2 px to their left.

## [0.1.0] - 2026-12-06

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
- `tokensonar login` and `logout`: connect a Claude or Codex account in the
  browser, or with a code (`--code`), without Claude Code or the Codex CLI.
  tokensonar keeps the sign-in in `~/.local/share/tokensonar/` and renews
  it itself. Settings → Profiles has Connect, Connect Again and Sign Out,
  and shows the day a Claude sign-in ends; the popup reminds you before.
- Usage files: a profile `provider:name=file:PATH` reads the usage another
  program saved, and reports it as stale after 30 minutes.
- A pooled account with only extra usage shows its spend as a `$` gauge.
- When Claude refuses usage (HTTP 403), the popup shows Claude's message.
- Windows that reset together share one countdown in the top bar.
- Switches for the `%` sign, the window tags and the percentage inside the
  gauge.
- A switch to hide the popup button that opens the usage page.
- `tokensonar icons fetch`: downloads the official Claude and Codex logos
  for the top bar, in place of the extension's own icons.

[Unreleased]: https://github.com/cantona/tokensonar/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/cantona/tokensonar/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/cantona/tokensonar/releases/tag/v0.1.0
