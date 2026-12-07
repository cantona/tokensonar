#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
# SPDX-License-Identifier: GPL-2.0-or-later
# release.sh: the Token Sonar release, step by step, as its maintainer runs it.
#
#   release.sh prepare <ver> <date>        bump versions, date the changelogs
#   release.sh check                       privacy scan, tests, a logo download,
#                                          package dry runs
#   release.sh commit  <ver> <msg-file>    release commit and annotated tag
#   release.sh push    <ver>               privacy scan, push master and the tag (asks)
#   release.sh deb     <ver>               build the .deb from the tag, lintian, checksum
#   release.sh gh-release <ver> <notes-file>   GitHub release with the .deb (asks)
#   release.sh publish <ver>               cargo publish from the tagged tree (asks)
#   release.sh topics                      set the GitHub repository topics (asks)
#   release.sh ego     <ver>               the extension zip for extensions.gnome.org
#
# <date> is YYYY-MM-DD. Each step stops at the first problem.
# TOKENSONAR_RELEASE_YES=1 answers the questions, except the crates.io
# publish, which cannot be undone and always asks. The release commit and tag
# take user.email from this repository's own git config, never the global
# one.
#
# Environment: TOKENSONAR_PRIVACY_PATTERNS (a file of extended regexes, one a
# line, that must not appear in what is pushed or published; required),
# VERIFY_MESSAGE (a commit message checker for the release commit, run when
# set).
set -euo pipefail

repo=$(git -C "$(dirname -- "$0")/.." rev-parse --show-toplevel)
cd "$repo"
TOKENSONAR_PRIVACY_PATTERNS=${TOKENSONAR_PRIVACY_PATTERNS:-$HOME/.config/tokensonar/privacy-patterns}
VERIFY_MESSAGE=${VERIFY_MESSAGE:-}
GH_REPO=cantona/tokensonar
BRANCH=master
DEB_REVISION=1
RELEASE_FILES=(CHANGELOG.md Cargo.lock Cargo.toml debian/changelog gnome-extension/metadata.json)
# GitHub search; crates.io takes only the five keywords in Cargo.toml.
TOPICS=(claude claude-code anthropic codex openai-codex coding-agent ai-agents llm
	rate-limit token-usage usage-monitor quota gnome gnome-shell gnome-shell-extension
	linux cli rust x-api email-notifications)

die() { echo "release.sh: $*" >&2; exit 1; }
say() { echo "== $*"; }
confirm() {
	[ "${TOKENSONAR_RELEASE_YES:-}" = 1 ] && [ "${2:-}" != always ] && return 0
	printf '%s [y/N] ' "$1" > /dev/tty
	read -r answer < /dev/tty
	[ "$answer" = y ] || die "stopped"
}
version_ok() { [[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "bad version '$1'"; }
clean_branch() {
	[ "$(git branch --show-current)" = "$BRANCH" ] || die "not on $BRANCH"
	# Untracked files count: the .deb and the extension zip take files by
	# glob, not from git, so one would ship without the privacy scan.
	[ -z "$(git status --porcelain)" ] || die "the tree has changes or untracked files"
	shipped_untracked
}
# Ignored files under what the packages ship from: same reason. The compiled
# schema is ignored by design and goes in neither package.
shipped_untracked() {
	local stray
	stray=$(git ls-files --others --ignored --exclude-standard -- gnome-extension |
		grep -vx 'gnome-extension/schemas/gschemas.compiled' || true)
	[ -z "$stray" ] || die "ignored files under gnome-extension/ would ship: $(echo "$stray" | tr '\n' ' ')"
}
tag_is_head() {
	[ "$(git rev-parse -q --verify "v$1^{commit}")" = "$(git rev-parse HEAD)" ] || die "v$1 is not HEAD"
}
current_version() { sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1; }
extension_version() { python3 -c 'import json; print(json.load(open("gnome-extension/metadata.json"))["version-name"])'; }
debian_version() { sed -n '1s/^tokensonar (\([^)]*\)).*/\1/p' debian/changelog; }
deb_path() { echo "target/debian/tokensonar_$1-${DEB_REVISION}_$(dpkg --print-architecture).deb"; }
identity() {
	NAME=$(git config user.name) || die "no git user.name"
	EMAIL=$(git config --local user.email) || die "no user.email in this repository's own git config (git config --local)"
}
# What a push would add: everything when origin has no $BRANCH yet. --text
# puts binary files through the scan too (an image's text chunks).
unpushed() {
	if git rev-parse -q --verify "origin/$BRANCH" > /dev/null; then
		git log -p --text --format=fuller "origin/$BRANCH..HEAD"
	else
		git log -p --text --format=fuller HEAD
	fi
}

# Fails when stdin holds a private pattern, and when the scan cannot run:
# no patterns file, an empty one, or a pattern grep refuses.
privacy_scan() {
	local what=$1 rc=0
	[ -s "$TOKENSONAR_PRIVACY_PATTERNS" ] ||
		die "no privacy patterns in $TOKENSONAR_PRIVACY_PATTERNS (a file of regexes, one a line)"
	grep -niE -f "$TOKENSONAR_PRIVACY_PATTERNS" || rc=$?
	case $rc in
	0) die "a private pattern is in $what (above)" ;;
	1) ;;
	*) die "the privacy scan of $what failed (grep exit $rc)" ;;
	esac
}

cmd_prepare() {
	local ver=$1 date=$2 old stamp
	version_ok "$ver"
	[[ $date =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || die "bad date '$date'"
	clean_branch
	old=$(current_version)
	git rev-parse -q --verify "refs/tags/v$ver" > /dev/null && die "tag v$ver exists"
	# The first release keeps the version Cargo.toml started with.
	if [ "$old" = "$ver" ] && git tag -l 'v*' | grep -q .; then
		die "already at $ver"
	fi
	grep -q '^## \[Unreleased\]$' CHANGELOG.md || die "no Unreleased section"
	stamp=$(date -R -d "$date $(date +%T)") || die "bad date '$date'"
	python3 - "$old" "$ver" "$date" "$stamp" "$GH_REPO" "$BRANCH" "$DEB_REVISION" <<'EOF'
import re, sys
old, ver, date, stamp, repo, branch, rev = sys.argv[1:]
# Every file is checked and rewritten in memory first: a problem stops
# prepare with nothing written.
out = {}
def text(path):
    return out.get(path) or open(path).read()
def edit(path, pairs):
    s = text(path)
    for a, b in pairs:
        if s.count(a) != 1:
            sys.exit(f"{path}: expected one '{a}', found {s.count(a)}")
        s = s.replace(a, b)
    out[path] = s
if old != ver:
    edit("Cargo.toml", [(f'version = "{old}"\n', f'version = "{ver}"\n')])
have = re.search(r'"version-name": "([0-9.]+)"', text("gnome-extension/metadata.json"))
if not have:
    sys.exit("gnome-extension/metadata.json: no version-name")
if have.group(1) != ver:
    edit("gnome-extension/metadata.json", [(have.group(0), f'"version-name": "{ver}"')])
deb = text("debian/changelog")
maint = re.search(r"^ -- (.+?)  ", deb, re.M)
if not maint:
    sys.exit("debian/changelog: no maintainer line")
if deb.startswith(f"tokensonar ({ver}-{rev}) "):
    # Not released yet: only its date moves to the release.
    first = deb.index("\n -- ")
    end = deb.index("\n", first + 1)
    out["debian/changelog"] = deb[:first] + f"\n -- {maint.group(1)}  {stamp}" + deb[end:]
else:
    out["debian/changelog"] = (f"tokensonar ({ver}-{rev}) unstable; urgency=medium\n\n"
        f"  * New upstream release {ver}; see CHANGELOG.md.\n\n"
        f" -- {maint.group(1)}  {stamp}\n\n" + deb)
s = text("CHANGELOG.md")
a = s.index("## [Unreleased]\n") + len("## [Unreleased]\n")
b = s.find("\n## [", a)
body = s[a:b if b >= 0 else s.index("\n[Unreleased]: ", a)]
if not body.strip():
    sys.exit("CHANGELOG.md: nothing under Unreleased")
url = f"https://github.com/{repo}"
first = f"[Unreleased]: {url}/commits/{branch}\n"
links = (first, f"[Unreleased]: {url}/compare/v{ver}...HEAD\n[{ver}]: {url}/releases/tag/v{ver}\n") \
    if first in s else \
    (f"[Unreleased]: {url}/compare/v{old}...HEAD\n",
     f"[Unreleased]: {url}/compare/v{ver}...HEAD\n[{ver}]: {url}/compare/v{old}...v{ver}\n")
edit("CHANGELOG.md", [("## [Unreleased]\n", f"## [Unreleased]\n\n## [{ver}] - {date}\n"), links])
for path, s in out.items():
    open(path, "w").write(s)
EOF
	cargo check -q --locked 2>/dev/null || cargo check -q
	git diff --stat
	say "prepared $old -> $ver; read the diff, then: release.sh check"
}

cmd_check() {
	local log=${TMPDIR:-/tmp}/tokensonar-release-check.log rc=0 ver icons
	ver=$(current_version)
	say "versions agree: $ver"
	[ "$(extension_version)" = "$ver" ] || die "gnome-extension/metadata.json says $(extension_version), Cargo.toml $ver"
	[ "$(debian_version)" = "$ver-$DEB_REVISION" ] || die "debian/changelog says $(debian_version), expected $ver-$DEB_REVISION"
	grep -q "^## \[$ver\] - " CHANGELOG.md || die "CHANGELOG.md has no [$ver] section: release.sh prepare first"
	say "privacy: what origin does not have yet, and the working tree's changes"
	{ unpushed; git diff --text HEAD; } | privacy_scan "what would be pushed"
	say "fmt, clippy, tests"
	cargo fmt --check || die "cargo fmt --check failed"
	cargo clippy --locked --all-targets -q -- -D warnings || die "clippy failed"
	cargo test --locked -q > "$log" 2>&1 || { tail -30 "$log"; die "tests failed"; }
	say "icons fetch: the pinned logos download and every edit applies"
	icons=$(mktemp -d)
	XDG_DATA_HOME=$icons cargo run --locked -q -- icons fetch > "$log" 2>&1 || rc=$?
	rm -rf "$icons"
	[ "$rc" = 0 ] || { cat "$log"; die "tokensonar icons fetch failed"; }
	say "extension schema"
	glib-compile-schemas --strict --dry-run gnome-extension/schemas || die "the settings schema does not compile"
	say "third-party notices match Cargo.lock"
	python3 scripts/dependency_notices.py > /dev/null
	git diff --quiet -- THIRD_PARTY_NOTICES.md || die "THIRD_PARTY_NOTICES.md was out of date: commit the regenerated file"
	say "cargo publish --dry-run"
	cargo publish --dry-run --allow-dirty --locked -q > "$log" 2>&1 || rc=$?
	rm -rf target/package
	[ "$rc" = 0 ] || { tail -30 "$log"; die "cargo publish --dry-run failed"; }
	say "cargo deb and lintian"
	cargo deb --locked -q > "$log" 2>&1 || { tail -30 "$log"; die "cargo deb failed"; }
	lintian --fail-on error "$(deb_path "$ver")" || die "lintian found errors"
	say "checks passed"
}

cmd_commit() {
	local ver=$1 msg=$2 extra
	version_ok "$ver"
	[ -s "$msg" ] || die "no message in '$msg'"
	[ "$(current_version)" = "$ver" ] || die "Cargo.toml is not at $ver: release.sh prepare first"
	git rev-parse -q --verify "refs/tags/v$ver" > /dev/null && die "tag v$ver exists"
	{ head -1 "$msg" | grep -qx "chore(release): $ver"; } || die "the message must start 'chore(release): $ver'"
	privacy_scan "the message" < "$msg"
	identity
	git add -- "${RELEASE_FILES[@]}"
	extra=$({ git diff --name-only; git diff --cached --name-only; } | grep -vxF -f <(printf '%s\n' "${RELEASE_FILES[@]}") | sort -u || true)
	[ -z "$extra" ] || die "changes outside the release files: $(echo "$extra" | tr '\n' ' ')"
	GIT_AUTHOR_NAME=$NAME GIT_AUTHOR_EMAIL=$EMAIL GIT_COMMITTER_NAME=$NAME GIT_COMMITTER_EMAIL=$EMAIL \
		git commit -q -F "$msg"
	if [ -n "$VERIFY_MESSAGE" ] && ! sh "$VERIFY_MESSAGE" HEAD; then
		# Undone, not left for an amend: fix the message file and run again.
		git reset -q --soft HEAD~1
		die "the message failed $VERIFY_MESSAGE: fix $msg and run release.sh commit again"
	fi
	GIT_COMMITTER_NAME=$NAME GIT_COMMITTER_EMAIL=$EMAIL git tag -a "v$ver" -m "Token Sonar $ver"
	git log -1 --format='%h %an <%ae> %s'
	say "tagged v$ver; next: release.sh push $ver"
}

cmd_push() {
	local ver=$1
	version_ok "$ver"; clean_branch; tag_is_head "$ver"
	say "privacy: the commits and the tag to push"
	{ unpushed; git cat-file tag "v$ver"; } | privacy_scan "what would be pushed"
	if git rev-parse -q --verify "origin/$BRANCH" > /dev/null; then
		git log --format='%h %an <%ae> %s' "origin/$BRANCH..HEAD"
	else
		git log --format='%h %an <%ae> %s' HEAD
	fi
	confirm "push these and v$ver to origin?"
	git push origin "$BRANCH" "v$ver"
}

# Built from the tagged tree with no untracked file (clean_branch), so the
# package is what the tag says.
cmd_deb() {
	local ver=$1 deb
	version_ok "$ver"; clean_branch; tag_is_head "$ver"
	deb=$(deb_path "$ver")
	# Paths of this machine (home, cargo registry) stay out of the binary.
	RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~" cargo deb --locked -q || die "cargo deb failed"
	[ -f "$deb" ] || die "cargo deb wrote no $deb"
	lintian --fail-on error "$deb" || die "lintian found errors"
	[ "$(dpkg-deb -f "$deb" Version)" = "$ver-$DEB_REVISION" ] || die "$deb is not version $ver-$DEB_REVISION"
	(cd "$(dirname "$deb")" && sha256sum "$(basename "$deb")" > "$(basename "$deb").sha256")
	cat "$deb.sha256"
	say "built $deb; next: release.sh gh-release $ver <notes-file>"
}

cmd_gh_release() {
	local ver=$1 notes=$2 deb
	version_ok "$ver"
	[ -s "$notes" ] || die "no notes in '$notes'"
	deb=$(deb_path "$ver")
	[ -f "$deb" ] && [ -f "$deb.sha256" ] || die "no $deb: release.sh deb $ver first"
	(cd "$(dirname "$deb")" && sha256sum -c --quiet "$(basename "$deb").sha256") || die "$deb does not match its checksum"
	git ls-remote --exit-code --tags origin "refs/tags/v$ver" > /dev/null || die "v$ver is not pushed"
	privacy_scan "the release notes" < "$notes"
	confirm "create the GitHub release Token Sonar $ver with $(basename "$deb")?"
	gh release create "v$ver" -R "$GH_REPO" --title "Token Sonar $ver" --notes-file "$notes" --verify-tag \
		"$deb" "$deb.sha256"
}

cmd_publish() {
	local ver=$1
	version_ok "$ver"; clean_branch; tag_is_head "$ver"
	[ "$(git rev-parse HEAD)" = "$(git rev-parse "origin/$BRANCH")" ] || die "HEAD is not pushed"
	confirm "cargo publish tokensonar $ver to crates.io (cannot be undone)?" always
	cargo publish --locked
}

cmd_topics() {
	local args=() t
	for t in "${TOPICS[@]}"; do args+=(--add-topic "$t"); done
	echo "${TOPICS[*]}"
	confirm "set these ${#TOPICS[@]} topics on $GH_REPO?"
	gh repo edit "$GH_REPO" "${args[@]}"
}

# extensions.gnome.org has no upload API: this builds the zip from the tagged
# tree and the maintainer uploads it by hand. GNOME 45 and later compile the
# schema themselves, and the site refuses a zip that carries a compiled one.
cmd_ego() {
	local ver=$1 uuid zip
	version_ok "$ver"; clean_branch; tag_is_head "$ver"
	[ "$(extension_version)" = "$ver" ] || die "gnome-extension/metadata.json is not at $ver"
	uuid=$(python3 -c 'import json; print(json.load(open("gnome-extension/metadata.json"))["uuid"])')
	mkdir -p target/ego
	gnome-extensions pack gnome-extension --force --out-dir=target/ego \
		--extra-source=alertsPage.js --extra-source=shared.js --extra-source=icons \
		--schema=schemas/org.gnome.shell.extensions.tokensonar.gschema.xml || die "gnome-extensions pack failed"
	zip=target/ego/$uuid.shell-extension.zip
	[ -f "$zip" ] || die "gnome-extensions pack wrote no $zip"
	! unzip -Z1 "$zip" | grep -q 'gschemas.compiled' || die "$zip carries a compiled schema"
	unzip -Z1 "$zip"
	say "built $zip; upload it at https://extensions.gnome.org/upload/"
}

[ $# -ge 1 ] || { sed -n '4,15p' "$0"; exit 2; }
step=$1; shift
case $step in
prepare) [ $# = 2 ] || die "prepare <ver> <date>"; cmd_prepare "$@" ;;
check) cmd_check ;;
commit) [ $# = 2 ] || die "commit <ver> <msg-file>"; cmd_commit "$@" ;;
push) [ $# = 1 ] || die "push <ver>"; cmd_push "$@" ;;
deb) [ $# = 1 ] || die "deb <ver>"; cmd_deb "$@" ;;
gh-release) [ $# = 2 ] || die "gh-release <ver> <notes-file>"; cmd_gh_release "$@" ;;
publish) [ $# = 1 ] || die "publish <ver>"; cmd_publish "$@" ;;
topics) cmd_topics ;;
ego) [ $# = 1 ] || die "ego <ver>"; cmd_ego "$@" ;;
*) die "unknown step '$step'" ;;
esac
