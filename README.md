<p align="center"><img src="gnome-extension/icons/tokensonar.svg" alt="Token Sonar logo" width="128"></p>

<h1 align="center">Token Sonar</h1>

<p align="center"><b>See your Codex and Claude limits before they run out.</b></p>

<p align="center">
<a href="COPYING"><img src="https://img.shields.io/badge/license-GPL--2.0--or--later-blue.svg" alt="License: GPL-2.0-or-later"></a>
<img src="https://img.shields.io/badge/platform-Linux-lightgrey.svg" alt="Platform: Linux">
<img src="https://img.shields.io/badge/GNOME%20Shell-47%E2%80%9351-4a86cf.svg" alt="GNOME Shell 47-51">
<img src="https://img.shields.io/badge/built%20with-Rust-dea584.svg" alt="Built with Rust">
</p>

<p align="center">
Token Sonar puts your Codex and Claude usage in the GNOME top bar: how much
of each window you have used, when it resets, and whether your current pace
runs out first. It also watches X for limit-reset news and emails it to you.
</p>

<p align="center"><img src="preview.png" alt="Token Sonar in the GNOME top bar, with the Codex and Claude popups open; Claude has two sign-ins" width="820"></p>

## Why you want it

You are deep in a session with your coding agent, and it stops: limit
reached, back in three hours. Token Sonar tells you before that happens.

- **One look, both providers.** Codex and Claude sit side by side in the top
  bar, one gauge per sign-in, with the time until reset.
- **Pace, not just percent.** A dot appears when your current pace leads
  somewhere worse than the gauge shows now: amber at 80% or more by reset,
  red when it would run out well before the reset. The popup says, for
  example, "on track for ~N% by reset" or "runs out in ~T".
- **Every sign-in.** Work and personal accounts are found on their own and
  get a switch in the popup.
- **Never miss a reset.** Follow the X accounts that announce banked and
  global resets; new posts arrive by email and as a desktop notification.
- **No command line needed.** Everything is set up from the top bar: open
  the popup and click Settings. Accounts to follow, the X API token, email,
  a test email and the background check are on one page; sign-ins, colours
  and layout on the others. The command line is there if you prefer it.
- **Scriptable.** The same report is one command away:
  `tokensonar usage` or `tokensonar usage --json`.

## What it does

- **Usage, both providers.** `tokensonar usage` prints every signed-in Codex
  and Claude profile: each window (5-hour, weekly, per-model weekly, code
  review), the time until it resets, the projected usage at reset, banked
  resets, Codex credits and Claude extra usage.
- **GNOME top bar.** A GNOME Shell extension (`gnome-extension/`) puts one
  top-bar item per provider, Codex and Claude side by side, each with its own
  popup. A gauge is coloured by usage now; a dot beside it shows when the
  current pace leads somewhere worse: amber at 80% or more by reset, red when
  it would run out well before the reset. The popup has meters with a pace
  marker and an "on track for ~N% by reset", "runs out in ~T" or "on pace to
  run out just before reset" caption, the signed-in account, plan, banked
  resets, credits or extra usage, the latest reset post (each popup can hide
  it), a sign-in button when a sign-in has expired, the provider's usage page
  (can be hidden), Settings and Refresh; a provider with several sign-ins has
  a switch at the top. A new reset post pops up a notification. Windows that
  reset together share one countdown in the top bar, and a pooled account with
  only extra usage shows its spend as a `$` gauge. A short tag (`5h`, `W`,
  `$`) before each gauge says which window it shows. Switches show what is
  left instead of what is used, hide the `%` sign or the window tags, or put
  the percentage inside the gauge. The extension only draws: it runs
  `tokensonar usage --json`. Its Settings window has an Alerts page for the
  watcher: the accounts to follow, the X API token, email, a test email and
  the background timer.
- **Reset alerts.** Reads the timelines in `WATCH` (default `@thsottiaux` for
  Codex and `@ClaudeDevs` for Claude) through the X API, labels each matching post as a **banked reset**, a
  **global reset** announcement, or other reset news, and emails it with the
  post time in your local time zone.
- **Mail without SMTP setup.** `MAIL_TRANSPORT=sendmail` hands the message to
  the local MTA (Postfix, Exim, msmtp, nullmailer), so no SMTP host or
  password goes in this program's config. `MAIL_TRANSPORT=smtp` talks to an
  SMTP server directly (SSL, STARTTLS or plain).

### Top bar styles

Each sign-in gets its own gauge, so one provider can show several accounts:
in the picture above, Claude has the default sign-in and a `work` account
connected with `tokensonar login`, and its popup switches between them.
Settings → General changes how the gauges look, and Settings → Appearance
switches the icons to black and white (`tokensonar icons fetch` swaps in the
official logos, see [Trademarks](#trademarks)):

<p align="center"><img src="panel-styles.png" alt="Eight top-bar styles: circle, bar, number inside the circle, number inside the bar, all windows side by side, number only, usage left without tags, and black and white icons with the plan" width="827"></p>

## Install

### Debian and Ubuntu

```sh
sudo apt install ./tokensonar_0.1.0-1_amd64.deb
```

The package puts `tokensonar` in `/usr/bin` and the extension in
`/usr/share/gnome-shell/extensions/`. Log out and back in, then run
`gnome-extensions enable tokensonar@cantona.github.io`. To build the package
yourself: `cargo install cargo-deb && cargo deb`, which writes it to
`target/debian/`.

The extension needs GNOME Shell 47 or later, so Ubuntu 24.10 or Debian 13 and
newer; the release package also needs the glibc of those releases (2.39 or
later). On older systems, install the command-line tool from crates.io.

### From crates.io

```sh
cargo install tokensonar
```

This installs the command-line tool only. It needs Rust 1.89 or later; where
the distribution's cargo is older, get a current one with
[rustup](https://rustup.rs). For the top-bar extension, use the Debian
package, or install it from a checkout as below.

### From source

```sh
cargo install --path .
gnome-extension/install.sh
```

The script compiles the extension's settings schema, links `gnome-extension/`
into `~/.local/share/gnome-shell/extensions/` as `tokensonar@cantona.github.io`
and enables it. On Wayland, GNOME Shell only sees a new extension after you log
out and back in; then run `gnome-extensions enable
tokensonar@cantona.github.io` if the script could not. The extension looks for
`tokensonar` in `PATH`, `~/.cargo/bin` and `~/.local/bin` (or the path set in
its settings). It supports GNOME Shell 47 to 51.

## Profiles

A profile is one sign-in: a config directory of the provider's own CLI, an
account connected with `tokensonar login`, or a usage file.

| Provider | Directory | Credentials | Sign in with |
|---|---|---|---|
| Codex | `~/.codex`, `$CODEX_HOME`, `~/.codex-*`, `~/.codex_*` | `auth.json` | `codex login` |
| Claude | `~/.claude`, `$CLAUDE_CONFIG_DIR`, `~/.claude-*`, `~/.claude_*` | `.credentials.json` | `claude` |

A directory counts only when it holds a usable token, so an API-key Codex
setup or a Claude directory that never signed in is skipped. `tokensonar
profiles` lists what `usage` will show.

To show fewer (or other) profiles on the command line, list the ones you want
in the settings file; the rest are left out:

```dotenv
PROFILES=codex:~/.codex,claude:~/.claude
```

For one run, `--provider` and `--profile` choose instead:

```sh
tokensonar usage --provider claude
tokensonar usage --profile codex:~/.codex --profile claude:work=~/.claude-work
```

### Connect an account

`tokensonar login` signs in to a Claude or Codex account in the browser,
without Claude Code or the Codex CLI installed:

```sh
tokensonar login claude                  # profile "connected"
tokensonar login codex --name work       # profile "work"
tokensonar login claude --code           # the page shows a code to paste
tokensonar login codex --code            # a code to enter on any device
tokensonar logout codex --name work      # forget it again
```

The sign-in is kept in `~/.local/share/tokensonar/<provider>-<name>/`
(`$XDG_DATA_HOME` if set, mode 0700), in the provider's own file format,
and detected like the directories above; it keeps the name it was made
with, even in a `PROFILES` entry that names it. tokensonar renews its tokens
itself, Codex ones included. When Claude gives a sign-in an end date, the
popup reminds you three days before, and Settings shows it beside the
profile. `--no-browser` prints the address instead of opening it, `--json`
prints one event per line for scripts.

### Usage file

When another program already fetches the usage, point a profile at the file
it writes, a JSON copy of the provider's usage answer:

```sh
tokensonar usage --profile claude:shared=file:~/claude-usage.json
```

The file's `fetched_at` (RFC 3339), or else its modification time, says how
fresh it is. A file older than 30 minutes, dated more than 5 minutes ahead,
or with a `fetched_at` that is not a time is shown as an error, without
numbers.

### In the extension

**Settings → Profiles** turns each provider on or off, lists the detected
sign-ins, and lets you remove one, add another directory
(`claude:work=~/.claude-work`) or a usage file, connect a Claude or Codex
account, connect one again, or sign out of it. "Detect Again" goes back to
the detected list.
The same page sets a keyboard shortcut: it opens the first provider's popup,
and pressed again closes it. While a popup is open, Left and Right move to
the next top-bar item.

## Configure the watcher and mail

### From the Settings window

1. Click the Codex or Claude item in the top bar, then **Settings**, then the
   **Alerts** tab. Until alerts are set up, the popup also shows a
   **Set up alerts** button that opens it.
2. Under **Accounts to follow**, type an X account (`@name` or an x.com link),
   pick Codex or Claude, and press Enter. Paste your **X API token** below.
3. Under **Email**, fill in **Send to**, choose **Send with** (the local
   sendmail or an SMTP server and its details) and click **Send Test Email**.
   To skip email, turn off **Email new reset posts**: the popup and the
   desktop notification still show new posts.
4. Under **Background check**, turn on **Check in the background** and set
   **Check every**. **Check Now** runs one check at once.

Each field is saved when you press Enter, when you leave it and when the
window closes; an account to follow is added when you press Enter or the
window closes. A value that is not valid is never saved: the field turns
red and a message says what is wrong, and on close it is dropped. If the
settings file cannot be written on close, the window stays open to show
the error and closes when you dismiss it.

### By hand

```sh
mkdir -p ~/.config/tokensonar
cp config.env.example ~/.config/tokensonar/config.env
$EDITOR ~/.config/tokensonar/config.env
```

Settings are read from `--env-file PATH`, else `./.env`, else
`~/.config/tokensonar/config.env`. Variables already set in the environment
win over the file. `usage` and `profiles` read only `PROFILES` and
`STATE_FILE`, so a mistake in the watcher's settings does not stop them, and a
state file they cannot read only leaves the reset posts out.

Minimum for reset alerts with a local MTA:

```dotenv
X_BEARER_TOKEN=your_X_app_bearer_token
WATCH=codex:thsottiaux,claude:ClaudeDevs
MAIL_TRANSPORT=sendmail
MAIL_TO=you@example.com
```

`WATCH` takes several accounts, each tagged with the provider its news is
about: `WATCH=codex:thsottiaux,claude:ClaudeDevs`, the default. Each keeps its
own place in the state file. Each account is one more timeline read per check,
which counts against your X API usage.

The extension's Settings → Alerts page edits this same file: it rewrites only
the lines it changes, keeps comments and other settings, and leaves the file
readable by you alone, since it holds the X token and the SMTP password.

### Mail through the local MTA

With `sendmail`, the program runs `SENDMAIL_COMMAND` (default
`/usr/sbin/sendmail`) and the MTA does the delivery. Whether mail reaches an
outside address depends on the MTA: a Postfix with a `relayhost` (for example
`[smtp.gmail.com]:587` with SASL) relays it; a bare Postfix delivers to local
users (`MAIL_TO=you@localhost` lands in `/var/mail/you`) but outside mail
from a home IP is often rejected as spam. Check with:

```sh
tokensonar watch --test-email
```

### Mail through an SMTP server

```dotenv
MAIL_TRANSPORT=smtp
SMTP_HOST=smtp.example.com
SMTP_PORT=465
SMTP_USERNAME=you@example.com
SMTP_PASSWORD=app_password
SMTP_USE_SSL=true
SMTP_STARTTLS=false
```

For port 587 set `SMTP_USE_SSL=false` and `SMTP_STARTTLS=true`. For a local
relay on port 25 without auth, set both to `false` and leave `SMTP_USERNAME`
empty.

## Use

```sh
tokensonar usage                       # all profiles
tokensonar usage --json                # what the extension reads
tokensonar usage --no-account          # without your name and email, e.g. to paste
tokensonar profiles                    # detected sign-ins
tokensonar login claude                # connect an account in the browser
tokensonar watch --test-email          # send a test mail
tokensonar watch --dry-run --verbose   # read X and show matches; no mail, no state change
tokensonar watch                       # one round (same as --once)
tokensonar watch --daemon              # poll every POLL_INTERVAL_SECONDS (default 1800, 30 min)
```

`tokensonar` with no command runs one watch round, then prints usage as
`tokensonar usage` does, also when the X check fails (no credits, no token).
Its exit status is the round's. `--daemon`, `--test-email` and `--dry-run`
leave the usage out.

<p align="center"><img src="terminal.png" alt="tokensonar usage on a terminal: Codex Plus and Claude Pro, each window with a green usage bar and its reset time; the Codex weekly pace reads in red: out in about 2 days 8 hours at this rate" width="551"></p>

<details><summary>The same as plain text</summary>

```
 Codex  PLUS                   live · 10:00
 Ada Example
 ──────────────────────────────────────────

  5-hour limit
  ██████████▌░░░░░░░░░░░░░░░░░░░   35% used
  Resets 12:10pm (in 2h 10m) · on track for ~62%

  Weekly limit
  █████████░░░░░░░░░░░░░░░░░░░░░   30% used
  Resets Jan 11, 10am (in 6d 0h) · out in ~2d 8h at this rate

 Claude  PRO                   live · 10:00
 Ada · Example Co
 ──────────────────────────────────────────

  Current session
  ██████████████████▋░░░░░░░░░░░   62% used
  Resets 11:05am (in 1h 5m) · on track for ~79%

  Current week (all models)
  ████████▍░░░░░░░░░░░░░░░░░░░░░   28% used
  Resets Jan 8, 10am (in 3d 0h) · on track for ~49%

  Current week (Fable only)
  ███▋░░░░░░░░░░░░░░░░░░░░░░░░░░   12% used
  Resets Jan 8, 10am (in 3d 0h) · on track for ~21%

  Extra usage
  ███████▌░░░░░░░░░░░░░░░░░░░░░░   25% used
  USD 12.50 of 50.00 spent
```

</details>

On a terminal the bars are coloured by usage now and the pace caption by where
the pace leads (red above: at 30% a day into the week, the limit runs out in
~2d 8h, days before the reset). The bars fit `COLUMNS` (80 when
it is not exported; the sample above is at `COLUMNS=46`); `NO_COLOR` turns
colour off.

The first round of an account reads the last `FIRST_RUN_LOOKBACK_HOURS`
(default 24) of posts; later rounds continue from its last post id in the
state file (`~/.local/state/tokensonar/state.json` by default).

Rounds that share a state file take turns (`state.json.lock`), so the timer
and "Check Now" never mail a post twice. Still run either `watch --daemon` or
the timer below, not both, or X is polled twice.

### Run the watcher from a systemd user timer

The easy way, for any install: turn on Settings → Alerts → "Check in the
background" in the extension. It writes the two units with your binary,
settings file and interval (`POLL_INTERVAL_SECONDS`), enables the timer, and
shows the last and next check and the error of a failed one.

By hand, from a checkout:

```sh
mkdir -p ~/.config/systemd/user
cp contrib/tokensonar-watch.service contrib/tokensonar-watch.timer ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now tokensonar-watch.timer
```

The service runs `~/.cargo/bin/tokensonar`, where `cargo install` puts it; for
the Debian package, change its `ExecStart` to `/usr/bin/tokensonar`.

## Matching

A post is delivered when it has a product word of its account's provider
(Codex: `codex`, `chatgpt work`; Claude: `claude`, `anthropic`) and a reset
word (`reset`, `usage limit`, `quota`, ...), or any banked-reset word
(`banked`, `reset bank`, `your reset is available`, ...). `@ClaudeDevs` posts
only about Claude and seldom names it, so its posts need no product word. It
is labelled:

| Label | When |
|---|---|
| Banked reset | a banked-reset word |
| Global reset | related, and a global word (`everyone`, `all plans`, `have been reset`, ...) |
| Global + banked reset | both |
| Reset news | related, neither of the above |

The lists can be overridden in the config (`CODEX_PRODUCT_KEYWORDS`,
`CLAUDE_PRODUCT_KEYWORDS`, `RESET_KEYWORDS`, `BANKED_KEYWORDS`,
`GLOBAL_KEYWORDS`). Keyword matching can miss posts or flag the wrong ones;
the alert only says the account posted something relevant. Check the post and
your usage page for what actually changed.

## Usage data

**Codex** usage comes from `https://chatgpt.com/backend-api/wham/usage`, the
request Codex's `/status` makes, sent with the token Codex stores in
`auth.json`. When it fails (offline, expired sign-in), the numbers come from
the newest Codex session log, read from its end, which is only as fresh as
your last Codex run. tokensonar does not renew the token the Codex CLI keeps
(that would sign the CLI out): run `codex login` to sign in again. Accounts
connected with `tokensonar login codex` are renewed by tokensonar, under the
same kind of lock as the Claude renewal below (`auth.json.tokensonar-lock`).

**Claude** usage comes from `https://api.anthropic.com/api/oauth/usage` with
the OAuth token Claude Code stores in `.credentials.json`. The token lasts
hours; when it is within five minutes of expiring, tokensonar renews it the
way Claude Code does and writes the new token back to `.credentials.json`
(mode 0600). While renewing it holds a lock on
`.credentials.json.tokensonar-lock` (a file left in place; the lock ends
with the process) and reads the file
again once it has the lock, so two tokensonar runs never renew
at once and a token another program just renewed is used as it is. While
the token still works, a renewal the server does not answer or refuses is
only logged, and the next refresh tries again (a renewed token that cannot be
written back is an error); once it has expired, a refused renewal means the
sign-in has ended: run `claude` to sign in again. Codex sign-ins made with
`tokensonar login` are renewed by the same rule.
When Claude refuses usage outright (HTTP 403), its own message is shown.

The Claude endpoint rate-limits frequent callers. tokensonar keeps the last
answer in `~/.cache/tokensonar/`, reuses it for 60 seconds, and after an HTTP
429 waits at least five minutes (or what `Retry-After` says) before asking
again, showing the cached numbers marked as cached in the meantime (up to 24
hours old).

Both endpoints are undocumented and may change.

Two levels (`ok`, `warn`, `crit`) come with each window. `level` is usage now:
amber at 70% used, red at 90% or a reached limit. It colours bars, gauges and
percentages. `projected_level` is the worse of that and where the current pace
leads by reset: amber at 80% projected, red only when the pace locks you out
for a real stretch, at least 30 minutes and a tenth of the window, before the
reset. Running out just before the reset stays amber. It colours the
terminal's pace caption; in the top bar and the popup, the pace dot and the
popup's caption take it only when it is worse than `level`. Both levels take
the provider's own rating when it sends a worse one. The pace marker is where
usage would be now at an even rate across the window. Projections start once
5% of a window has passed.

`usage --json` is a stable document (`"schema": 4`): `generated_at` and
`profiles`, each with `provider`, `name`, `home`, `usage_file` (for a usage
file profile), `connected` (made with `login`), `sign_in_ends_at` (a
connected Claude sign-in, when Claude gives one), `sign_in` (`argv` and
`env` of the sign-in command), `account` when the provider's files name one
(`name`, `email`, `organization`, each when set) and either `error` (`kind`: `sign_in`,
`rate_limited`, `network` or `other`, and `message`) or `report`. A report
has `source` (an object whose `kind` is `live`, `session_log` with `path`,
`cache` with `saved_at`, or `file` with `path`), `observed_at`, `plan`,
`live_error`, `limit_reached`, `banked_resets`, `credits`, `spend`,
`latest_reset_post`, `headline` (index of the most used window) and
`windows`, each with `label`, `used_percent`, `window_seconds`, `resets_at`,
`pace_percent`, `projected_percent`, `runs_out_in_seconds`, `level` and
`projected_level`.

## Reliability

- Post times come from the X API `created_at` (UTC) and are shown in the
  machine's local time zone with the UTC offset, e.g.
  `2026-08-24 06:02:03 (UTC+05:00)`.
- Long posts use the full `note_tweet` text.
- The state advances past a matching post only after its email went out; a
  failed send is retried next round. One failing account does not stop the
  others.
- Unrelated posts advance the state too, so they are not read again.
- To process the lookback window again, back up and delete the state file.

## Trademarks

Claude and Anthropic, Codex and OpenAI, and X are trademarks of their
owners; Token Sonar is not affiliated with or endorsed by them. The Claude
and Codex icons in `gnome-extension/icons/` and the screenshots are drawn
for this project and are not those services' logos.

To see the official logos instead, run `tokensonar icons fetch`. It
downloads them from [LobeHub Icons](https://github.com/lobehub/lobe-icons)
into `~/.local/share/tokensonar/icons/` (`$XDG_DATA_HOME` if set) for your
own use, and refuses a file that differs from the one this version
expects. The colour Codex logo loses the white tile behind it, which would
show as a white square on a dark top bar. The top bar switches to them
within seconds; delete that folder to go back.

## Troubleshooting

- `X API HTTP 402 ... credits depleted`: add credits to your X developer
  account. `HTTP 401/403`: check the bearer token and the app's permissions.
  `HTTP 429`: raise `POLL_INTERVAL_SECONDS`.
- `sendmail delivery failed`: check `systemctl status postfix` and
  `journalctl -u postfix`; mail can be queued (`mailq`) without an error here.
- A profile says to sign in: use the popup's sign-in button, or run
  `codex login` / `claude` yourself. For a connected account, use "Connect
  Again" in Settings → Profiles or `tokensonar login <provider> --name <name>`.
- `rate limited, retry after HH:MM` (Claude): wait; the cached numbers stay on screen.
- The panel shows `!`: open it; the popup says why (for example
  `tokensonar` not found). Logs: `journalctl --user -f /usr/bin/gnome-shell`.
- The extension does not appear: check `gnome-extensions info
  tokensonar@cantona.github.io`; on Wayland log out and back in after
  installing.

## License

Copyright 2026 Su Kang Yin. Licensed under the
[GNU General Public License, version 2 or later](COPYING).
Third-party notices are in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
Icon sources and their licences are in
[gnome-extension/icons/NOTICE.md](gnome-extension/icons/NOTICE.md).
