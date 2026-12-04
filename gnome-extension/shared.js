// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

// Shared by the shell side (extension.js) and the Settings window (prefs.js):
// finding the tool, and reading and writing its settings file. Nothing here
// may import Gtk or St, since it loads in both processes.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export const DEFAULT_WATCH = 'codex:thsottiaux,claude:ClaudeDevs';
export const WATCH_PROVIDERS = {codex: 'Codex', claude: 'Claude'};

// A directory passes the executable test too.
function isProgram(path) {
    return GLib.file_test(path, GLib.FileTest.IS_REGULAR) &&
        GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE);
}

export function findBinary(configured) {
    if (configured)
        return isProgram(configured) ? configured : null;
    const inPath = GLib.find_program_in_path('tokensonar');
    if (inPath)
        return inPath;
    const home = GLib.get_home_dir();
    for (const dir of ['.cargo/bin', '.local/bin']) {
        const path = GLib.build_filenamev([home, dir, 'tokensonar']);
        if (isProgram(path))
            return path;
    }
    return null;
}

// The last line the tool printed to stderr, without its timestamp and level.
export function toolError(stderr) {
    const lines = (stderr ?? '').trim().split('\n').filter(Boolean);
    const last = lines[lines.length - 1] ?? 'tokensonar failed';
    return last.replace(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2} [A-Z]+ /, '');
}

export function configPath(settings) {
    const configured = settings.get_string('config-file');
    if (!configured)
        return GLib.build_filenamev([GLib.get_user_config_dir(), 'tokensonar', 'config.env']);
    return configured.startsWith('~/')
        ? GLib.build_filenamev([GLib.get_home_dir(), configured.slice(2)])
        : configured;
}

const KEY_LINE = /^\s*(?:export\s+)?([^=#\s][^=]*?)\s*=(.*)$/;

function decode(raw) {
    const value = raw.trim();
    if (value.length >= 2 && value[0] === value[value.length - 1] && (value[0] === '"' || value[0] === "'"))
        return value.slice(1, -1);
    return value;
}

// The tool strips one pair of matching quotes and the outer whitespace, so a
// value needs quotes only when either would change it.
function encode(value) {
    if (/[\r\n]/.test(value))
        throw new Error('a setting cannot span several lines');
    const quoted = value.length >= 2 && value[0] === value[value.length - 1] &&
        (value[0] === '"' || value[0] === "'");
    return quoted || value !== value.trim() ? `"${value}"` : value;
}

function readText(path) {
    if (!GLib.file_test(path, GLib.FileTest.EXISTS))
        return '';
    const [, bytes] = GLib.file_get_contents(path);
    return new TextDecoder().decode(bytes).replace(/^﻿/, '');
}

// The values the tool would read, by the same rules: the first line for a
// key wins, `export ` and one pair of quotes are dropped.
export function readEnv(path) {
    const values = new Map();
    for (const line of readText(path).split(/\r?\n/)) {
        if (/^\s*(#|$)/.test(line))
            continue;
        const match = KEY_LINE.exec(line);
        if (match && !values.has(match[1]))
            values.set(match[1], decode(match[2]));
    }
    return values;
}

// Sets or, for null, removes keys, keeping every other line and comment as it
// is. The file holds tokens and passwords, so it is written private.
export function writeEnv(path, changes) {
    const target = GLib.file_test(path, GLib.FileTest.IS_SYMLINK)
        ? GLib.canonicalize_filename(GLib.file_read_link(path), GLib.path_get_dirname(path))
        : path;
    const text = readText(target);
    // The tool reads either line ending; keep the one the file has.
    const eol = text.includes('\r\n') ? '\r\n' : '\n';
    const lines = text.split(/\r?\n/);
    if (lines[lines.length - 1] === '')
        lines.pop();
    for (const [key, value] of Object.entries(changes)) {
        const indexes = [];
        lines.forEach((line, i) => {
            if (!/^\s*#/.test(line) && KEY_LINE.exec(line)?.[1] === key)
                indexes.push(i);
        });
        if (value === null) {
            for (const i of indexes.reverse())
                lines.splice(i, 1);
        } else if (indexes.length) {
            lines[indexes[0]] = `${key}=${encode(value)}`;
        } else {
            lines.push(`${key}=${encode(value)}`);
        }
    }
    GLib.mkdir_with_parents(GLib.path_get_dirname(target), 0o700);
    GLib.file_set_contents_full(target, `${lines.join(eol)}${eol}`,
        GLib.FileSetContentsFlags.CONSISTENT, 0o600);
    // The mode above only counts for a new file; tighten an existing one too.
    Gio.File.new_for_path(target).set_attribute_uint32('unix::mode', 0o600,
        Gio.FileQueryInfoFlags.NONE, null);
}

// One WATCH item, checked as the tool checks it.
export function parseWatchItem(item) {
    const colon = item.indexOf(':');
    if (colon < 0)
        return {item, error: 'must look like codex:username or claude:username'};
    const provider = item.slice(0, colon).trim().toLowerCase();
    const username = item.slice(colon + 1).trim().replace(/^@+/, '');
    if (!WATCH_PROVIDERS[provider])
        return {item, error: `unknown provider "${provider}" (codex or claude)`};
    if (!/^[A-Za-z0-9_]+$/.test(username))
        return {item, error: 'not a valid X username'};
    return {item, provider, username};
}

// The WATCH items as written; `isDefault` when the file does not set WATCH.
export function watchItems(values) {
    const raw = values.has('WATCH') ? values.get('WATCH') : DEFAULT_WATCH;
    return {
        isDefault: !values.has('WATCH'),
        items: raw.split(',').map(s => s.trim()).filter(Boolean),
    };
}

// Whether the watcher can follow posts about `provider`, and if not, why.
export function alertsStatus(values, provider) {
    const followed = watchItems(values).items.map(parseWatchItem)
        .filter(t => t.provider === provider).map(t => `@${t.username}`);
    if (!followed.length)
        return {ready: false, reason: `No X account followed for ${WATCH_PROVIDERS[provider] ?? provider}`};
    if (!values.get('X_BEARER_TOKEN'))
        return {ready: false, reason: 'Needs an X API token'};
    return {ready: true, followed};
}
