// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

// Token Sonar: Codex and Claude usage limits in the GNOME top bar.
//
// All data comes from `tokensonar usage --json` (schema 4, the Rust tool);
// this file only draws it. Each entry of `profiles` is one sign-in:
// {provider, name, home, usage_file, connected, sign_in_ends_at,
// sign_in{argv, env}, report | error{kind, message}}.
// A report has windows[].{label, used_percent, window_seconds, resets_at,
// pace_percent, projected_percent, runs_out_in_seconds, level,
// projected_level}, headline,
// plan, source{kind}, observed_at, live_error, limit_reached, banked_resets,
// credits, spend and latest_reset_post.
//
// Each provider gets its own top-bar item and popup. Gauges are coloured by
// `level` (usage now); a pace dot beside them shows `projected_level` when
// the current pace is heading somewhere worse.

import GObject from 'gi://GObject';
import St from 'gi://St';
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Meta from 'gi://Meta';
import Pango from 'gi://Pango';
import Shell from 'gi://Shell';
import Cairo from 'cairo';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {PACKAGE_VERSION} from 'resource:///org/gnome/shell/misc/config.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as MessageTray from 'resource:///org/gnome/shell/ui/messageTray.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {alertsStatus, configPath, findBinary, readEnv, toolError} from './shared.js';

const SUPPORTED_SCHEMA = 4;
// Windows that reset this close together share one countdown in the panel.
const SAME_RESET_MS = 5 * 60 * 1000;
// A connected sign-in is announced this long before it stops working.
const SIGN_IN_REMINDER_SECONDS = 3 * 86400;
// Running out this close to the reset reads as "just before reset", the
// same as the terminal report.
const JUST_BEFORE_RESET_SECONDS = 1800;
// A popup opened on data older than this refreshes it first.
const STALE_SECONDS = 60;
// Captions count in seconds once a reset is this close.
const LIVE_COUNTDOWN_SECONDS = 60;
const SLOW_TICK_SECONDS = 30;

const PROVIDERS = {
    codex: {
        title: 'Codex',
        icon: 'codex.svg',
        monoIcon: 'codex-symbolic.svg',
        usagePage: 'https://chatgpt.com/settings/usage',
    },
    claude: {
        title: 'Claude',
        icon: 'claude.svg',
        monoIcon: 'claude-symbolic.svg',
        usagePage: 'https://claude.ai/settings/usage',
    },
};

const DEFAULT_RGBA = {
    ok: [0x33 / 255, 0xd1 / 255, 0x7a / 255, 1],
    warn: [0xff / 255, 0x78 / 255, 0x00 / 255, 1],
    crit: [0xe0 / 255, 0x1b / 255, 0x24 / 255, 1],
    track: [0.5, 0.5, 0.5, 0.3],
};

// GObject type names cannot be registered twice in one shell. A suffix per
// load lets a fresh copy of the extension be loaded without logging out.
const TYPE_SUFFIX = GLib.uuid_string_random().replaceAll('-', '');

function typeName(name) {
    return `TokenSonar${name}_${TYPE_SUFFIX}`;
}

// Shell 51 replaced St.BoxLayout's `vertical` with `orientation`.
const VERTICAL = parseInt(PACKAGE_VERSION) >= 51
    ? {orientation: Clutter.Orientation.VERTICAL}
    : {vertical: true};

const WINDOW_NAMES = {'5h': '5-hour', 'Weekly': 'Weekly'};
const SPEND_LABEL = 'Extra usage';
const WINDOW_TAGS = {'5h': '5h', 'Weekly': 'W', [SPEND_LABEL]: '$'};

// "Weekly · Opus" -> "Opus"; "Code review · Weekly" -> "Code".
function windowTag(label) {
    if (WINDOW_TAGS[label])
        return WINDOW_TAGS[label];
    const parts = label.split(' · ');
    const word = (parts[0] === 'Weekly' ? parts[parts.length - 1] : parts[0]).split(' ')[0];
    return word.slice(0, 4);
}

// '#rrggbb', '#rrggbbaa', 'rgb(r,g,b)' or 'rgba(r,g,b,a)', as Gdk.RGBA writes them.
function parseColor(text, fallback) {
    const s = (text ?? '').trim();
    let m = /^#([0-9a-f]{6})([0-9a-f]{2})?$/i.exec(s);
    if (m) {
        const n = parseInt(m[1], 16);
        const alpha = m[2] ? parseInt(m[2], 16) / 255 : 1;
        return [(n >> 16 & 255) / 255, (n >> 8 & 255) / 255, (n & 255) / 255, alpha];
    }
    m = /^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)\s*(?:,\s*([\d.]+)\s*)?\)$/i.exec(s);
    if (m)
        return [m[1] / 255, m[2] / 255, m[3] / 255, m[4] === undefined ? 1 : Number(m[4])];
    return fallback;
}

function cssColor([r, g, b, a]) {
    return `rgba(${Math.round(r * 255)},${Math.round(g * 255)},${Math.round(b * 255)},${a})`;
}

// Pango markup takes no alpha in `foreground`.
function hexColor([r, g, b]) {
    return `#${[r, g, b].map(c => Math.round(c * 255).toString(16).padStart(2, '0')).join('')}`;
}

const LEVEL_RANK = {ok: 0, warn: 1, crit: 2};

// Seconds between running out at this pace and the reset; Infinity when
// either is unknown.
function lockedOutFor(window, nowMs, elapsedSinceReport) {
    if (window.runs_out_in_seconds === null || !window.resets_at)
        return Infinity;
    const untilReset = (Date.parse(window.resets_at) - nowMs) / 1000 + elapsedSinceReport;
    return untilReset - window.runs_out_in_seconds;
}

// The pace level, when the pace is heading somewhere worse than usage now.
function paceWarning(window) {
    const projected = window.projected_level;
    return LEVEL_RANK[projected] > LEVEL_RANK[window.level] ? projected : null;
}

class Palette {
    constructor(settings) {
        this._settings = settings;
        this.reload();
    }

    reload() {
        this.rgba = {};
        for (const key of ['ok', 'warn', 'crit', 'track'])
            this.rgba[key] = parseColor(this._settings.get_string(`color-${key}`), DEFAULT_RGBA[key]);
    }

    level(level) {
        return this.rgba[level] ?? this.rgba.ok;
    }
}

function formatDuration(seconds, compact = false) {
    const s = Math.max(0, Math.floor(seconds));
    const d = Math.floor(s / 86400);
    const h = Math.floor((s % 86400) / 3600);
    const m = Math.floor((s % 3600) / 60);
    const sep = compact ? '' : ' ';
    if (d > 0)
        return `${d}d${sep}${h}h`;
    if (h > 0)
        return `${h}h${sep}${m}m`;
    if (m > 0)
        return `${m}m`;
    return `${s}s`;
}

function secondsUntil(iso, nowMs) {
    return iso ? (Date.parse(iso) - nowMs) / 1000 : null;
}

// "13:20" today, "12-03 13:20" on another day.
function clockTime(iso) {
    const date = GLib.DateTime.new_from_iso8601(iso, null)?.to_local();
    if (!date)
        return iso;
    const today = GLib.DateTime.new_now_local();
    const sameDay = date.get_year() === today.get_year() && date.get_day_of_year() === today.get_day_of_year();
    return date.format(sameDay ? '%H:%M' : '%m-%d %H:%M');
}

function localTime(iso, format = '%m-%d %H:%M') {
    const date = GLib.DateTime.new_from_iso8601(iso, null);
    return date ? date.to_local().format(format) : iso;
}

// "business_plus" -> "PLUS"; "Max 20x" -> "MAX 20X".
function planBadge(plan) {
    if (!plan)
        return '';
    const parts = plan.split('_').filter(Boolean);
    return (parts[parts.length - 1] ?? plan).toUpperCase();
}

function money(amount, currency) {
    const value = Number(amount).toFixed(2);
    return currency ? `${currency} ${value}` : value;
}

function wrap(label) {
    label.clutter_text.line_wrap = true;
    label.clutter_text.line_wrap_mode = Pango.WrapMode.WORD_CHAR;
    label.clutter_text.ellipsize = Pango.EllipsizeMode.NONE;
    return label;
}

function profileKey(profile) {
    return `${profile.provider}:${profile.home}`;
}

function profileTitle(profile) {
    const title = PROVIDERS[profile.provider]?.title ?? profile.provider;
    return profile.name === profile.provider ? title : `${title} · ${profile.name}`;
}

// The popup is per provider, so a pill names only the sign-in.
function pillName(profile) {
    return profile.name === profile.provider ? 'default' : profile.name;
}

function usageArgv(binary, settings) {
    const argv = [binary, 'usage', '--json', '--env-file', configPath(settings)];
    const profiles = settings.get_strv('profiles');
    if (profiles.length) {
        for (const spec of profiles)
            argv.push('--profile', spec);
    } else {
        for (const provider of settings.get_strv('providers'))
            argv.push('--provider', provider);
    }
    return argv;
}

function runUsage(argv, cancellable) {
    const proc = Gio.Subprocess.new(argv,
        Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
    return new Promise((resolve, reject) => {
        proc.communicate_utf8_async(null, cancellable, (p, result) => {
            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(result);
                if (!p.get_successful()) {
                    reject(new Error(toolError(stderr)));
                    return;
                }
                const overview = JSON.parse(stdout);
                if (overview.schema !== SUPPORTED_SCHEMA) {
                    reject(new Error(`tokensonar reports schema ${overview.schema}; this extension reads ${SUPPORTED_SCHEMA}`));
                    return;
                }
                resolve(overview);
            } catch (e) {
                reject(e);
            }
        });
    });
}

// Opens a terminal running the sign-in command. `env` goes on the command
// line, since a terminal server does not pass our environment to the shell.
function launchInTerminal(argv, env) {
    const command = Object.keys(env ?? {}).length
        ? ['env', ...Object.entries(env).map(([k, v]) => `${k}=${v}`), ...argv]
        : argv;
    const terminals = [
        ['xdg-terminal-exec'],
        ['ptyxis', '--'],
        ['kgx', '--'],
        ['gnome-terminal', '--'],
        ['x-terminal-emulator', '-e'],
    ];
    for (const [program, ...flags] of terminals) {
        const path = GLib.find_program_in_path(program);
        if (path) {
            Gio.Subprocess.new([path, ...flags, ...command], Gio.SubprocessFlags.NONE);
            return;
        }
    }
    throw new Error('no terminal found to run the sign-in');
}

// The extra usage as a window, for an account that has no usage windows
// (pooled and enterprise seats): the panel shows it instead of nothing.
function spendWindow(spend) {
    return {
        label: SPEND_LABEL,
        used_percent: spend.percent,
        window_seconds: 0,
        resets_at: null,
        level: spend.level,
        projected_level: spend.level,
        spend: true,
    };
}

// Picks the windows the panel shows for one report.
function panelWindows(report, mode) {
    const windows = report.windows;
    if (!windows.length)
        return report.spend?.percent != null ? [spendWindow(report.spend)] : [];
    const head = report.headline !== null ? windows[report.headline] : null;
    const find = predicate => windows.find(predicate) ?? head;
    let chosen;
    switch (mode) {
    case 'all':
        chosen = windows;
        break;
    case 'short':
        chosen = [find(w => w.window_seconds === 18000)];
        break;
    case 'long':
        chosen = [find(w => w.label === 'Weekly')];
        break;
    default:
        chosen = [head];
    }
    return chosen.filter(Boolean);
}

const Ring = GObject.registerClass({GTypeName: typeName('Ring')},
class Ring extends St.DrawingArea {
    // `thin`: a narrower stroke, leaving room for a number in the hole.
    _init(palette, thin = false) {
        super._init({style_class: 'cs-ring', y_align: Clutter.ActorAlign.CENTER});
        this._palette = palette;
        this._thin = thin;
        this._percent = null;
        this._level = null;
    }

    setValue(percent, level) {
        this._percent = percent;
        this._level = level;
        this.queue_repaint();
    }

    vfunc_repaint() {
        const cr = this.get_context();
        const [w, h] = this.get_surface_size();
        const stroke = Math.max(2, Math.round(Math.min(w, h) / (this._thin ? 10 : 6)));
        const radius = Math.min(w, h) / 2 - stroke / 2;
        const start = -Math.PI / 2;
        cr.setLineWidth(stroke);
        cr.setLineCap(Cairo.LineCap.ROUND);
        cr.setSourceRGBA(...this._palette.rgba.track);
        cr.arc(w / 2, h / 2, radius, 0, 2 * Math.PI);
        cr.stroke();
        if (this._percent !== null && this._percent > 0) {
            const share = Math.min(100, this._percent) / 100;
            cr.setSourceRGBA(...this._palette.level(this._level));
            cr.arc(w / 2, h / 2, radius, start, start + share * 2 * Math.PI);
            cr.stroke();
        }
        cr.$dispose();
    }
});

const PaceDot = GObject.registerClass({GTypeName: typeName('PaceDot')},
class PaceDot extends St.DrawingArea {
    _init(palette, params = {}) {
        super._init({style_class: 'cs-pace-dot', visible: false, ...params});
        this._palette = palette;
        this._level = null;
    }

    setLevel(level) {
        this.visible = level !== null;
        if (level === this._level)
            return;
        this._level = level;
        this.queue_repaint();
    }

    vfunc_repaint() {
        const cr = this.get_context();
        const [w, h] = this.get_surface_size();
        if (this._level) {
            cr.setSourceRGBA(...this._palette.level(this._level));
            cr.arc(w / 2, h / 2, Math.min(w, h) / 2, 0, 2 * Math.PI);
            cr.fill();
        }
        cr.$dispose();
    }
});

// A rounded track with the share filled, and optionally a thin pace marker.
const MeterBar = GObject.registerClass({GTypeName: typeName('MeterBar')},
class MeterBar extends St.DrawingArea {
    _init(palette, params = {}) {
        super._init({style_class: 'cs-meter-bar', x_expand: true, ...params});
        this._palette = palette;
        this._percent = 0;
        this._pace = null;
        this._level = 'ok';
    }

    setValue(percent, pace, level) {
        this._percent = percent ?? 0;
        this._pace = pace;
        this._level = level;
        this.queue_repaint();
    }

    _roundedBar(cr, width, height) {
        const r = Math.min(height / 2, width / 2);
        cr.newSubPath();
        cr.arc(width - r, r, r, -Math.PI / 2, Math.PI / 2);
        cr.arc(r, height - r, r, Math.PI / 2, 3 * Math.PI / 2);
        cr.closePath();
    }

    vfunc_repaint() {
        const cr = this.get_context();
        const [w, h] = this.get_surface_size();
        const overhang = this._pace !== null ? 2 : 0;
        const barHeight = h - 2 * overhang;

        cr.save();
        cr.translate(0, overhang);
        cr.setSourceRGBA(...this._palette.rgba.track);
        this._roundedBar(cr, w, barHeight);
        cr.fill();
        const fillWidth = Math.round(Math.min(100, Math.max(0, this._percent)) / 100 * w);
        if (fillWidth > 0) {
            cr.setSourceRGBA(...this._palette.level(this._level));
            this._roundedBar(cr, Math.max(fillWidth, barHeight), barHeight);
            cr.fill();
        }
        cr.restore();

        if (this._pace !== null) {
            const fg = this.get_theme_node().get_foreground_color();
            const x = Math.round(Math.max(0, Math.min(w - 2, this._pace / 100 * w - 1)));
            cr.setSourceRGBA(fg.red / 255, fg.green / 255, fg.blue / 255, 0.85);
            cr.rectangle(x, 0, 2, h);
            cr.fill();
        }
        cr.$dispose();
    }
});

// The number and its word for "used" or "left" display. Bars and rings
// always fill with what is used.
function shown(window, left) {
    const used = window.used_percent;
    return {
        percent: left ? Math.max(0, 100 - used) : used,
        suffix: left ? 'left' : 'used',
    };
}

function resetCaption(window, nowMs) {
    const left = secondsUntil(window.resets_at, nowMs);
    if (left === null)
        return '';
    return left <= 0 ? 'resetting now' : `resets in ${formatDuration(left)}`;
}

// Whether two windows reset together, so they can share one countdown.
function resetTogether(a, b) {
    if (!a?.resets_at || !b?.resets_at)
        return false;
    return Math.abs(Date.parse(a.resets_at) - Date.parse(b.resets_at)) <= SAME_RESET_MS;
}

// One gauge in the panel: ring or bar, percentage, countdown.
class PanelGauge {
    // The optional tag says which window the gauge shows; a lone headline
    // gauge needs it too, since it follows whichever window is fuller.
    constructor(palette, settings) {
        this._palette = palette;
        this._settings = settings;
        this.root = new St.BoxLayout({style_class: 'cs-panel-gauge'});
        const style = settings.get_string('gauge-style');
        const inside = settings.get_boolean('percent-in-gauge') && style !== 'none';
        // A number inside needs a gauge big enough to read it in: at least
        // a 24 px ring or a 14 px tall bar, whatever the size setting.
        const size = inside ? Math.max(24, settings.get_int('panel-gauge-size'))
            : settings.get_int('panel-gauge-size');
        if (settings.get_boolean('show-window-tags')) {
            this._tag = new St.Label({style_class: 'cs-panel-wtag', y_align: Clutter.ActorAlign.CENTER});
            this.root.add_child(this._tag);
        }
        if (style === 'ring') {
            this._gauge = new Ring(palette, inside);
            this._gauge.set_style(`width: ${size}px; height: ${size}px;`);
        } else if (style === 'bar') {
            this._gauge = new MeterBar(palette, {style_class: 'cs-panel-bar', x_expand: false, y_align: Clutter.ActorAlign.CENTER});
            const height = inside ? Math.round(size * 0.6) : Math.max(4, Math.round(size / 3));
            this._gauge.set_style(`width: ${size * 2}px; height: ${height}px;`);
        }
        this._pct = new St.Label({style_class: 'cs-panel-pct', y_align: Clutter.ActorAlign.CENTER});
        if (inside) {
            // The number drawn over the gauge, centred, sized to fit it.
            const stack = new St.Widget({layout_manager: new Clutter.BinLayout(), y_align: Clutter.ActorAlign.CENTER});
            stack.add_child(this._gauge);
            this._pct.x_align = Clutter.ActorAlign.CENTER;
            this._font = `font-size: ${Math.round(size * 0.42)}px;`;
            stack.add_child(this._pct);
            this.root.add_child(stack);
            this._inside = true;
        } else {
            if (this._gauge)
                this.root.add_child(this._gauge);
            this.root.add_child(this._pct);
        }
        const dotSize = Math.max(5, Math.round(settings.get_int('panel-gauge-size') / 3));
        this._dot = new PaceDot(palette, {y_align: Clutter.ActorAlign.CENTER});
        this._dot.set_style(`width: ${dotSize}px; height: ${dotSize}px;`);
        this._reset = new St.Label({style_class: 'cs-panel-reset', y_align: Clutter.ActorAlign.CENTER});
        this.root.add_child(this._dot);
        this.root.add_child(this._reset);
    }

    // `showReset`: the last gauge of the windows that reset together.
    update(window, limitReached, nowMs, showReset) {
        const left = this._settings.get_boolean('show-usage-left');
        const view = shown(window, left);
        if (this._tag)
            this._tag.text = windowTag(window.label);
        if (this._gauge instanceof Ring)
            this._gauge.setValue(window.used_percent, window.level);
        else if (this._gauge)
            this._gauge.setValue(window.used_percent, null, window.level);
        this._pct.visible = this._settings.get_boolean('show-percentage');
        // Inside the gauge there is no room for the sign.
        const sign = this._settings.get_boolean('show-percent-sign') && !this._inside ? '%' : '';
        const full = limitReached && window.used_percent >= 100;
        this._pct.text = full ? (this._inside ? '!' : 'limit') : `${Math.round(view.percent)}${sign}`;
        // Over the gauge the number keeps the text colour: in the level's
        // colour it would vanish into the fill under it.
        const color = window.level === 'ok' || this._inside
            ? '' : `color: ${cssColor(this._palette.level(window.level))};`;
        this._pct.set_style(`${this._font ?? ''}${color}` || null);
        this._dot.setLevel(this._settings.get_boolean('show-pace-dot') ? paceWarning(window) : null);
        const seconds = secondsUntil(window.resets_at, nowMs);
        this._reset.visible = showReset && this._settings.get_boolean('show-reset') && seconds !== null;
        this._reset.text = seconds !== null ? formatDuration(seconds, true) : '';
    }
}

// One meter in the popup.
class Meter {
    constructor(palette, settings) {
        this._palette = palette;
        this._settings = settings;
        this.root = new St.BoxLayout({...VERTICAL, style_class: 'cs-meter'});
        const row = new St.BoxLayout({style_class: 'cs-meter-row'});
        this._name = new St.Label({style_class: 'cs-meter-name', x_expand: true});
        this._dot = new PaceDot(palette, {style_class: 'cs-pace-dot cs-meter-dot', y_align: Clutter.ActorAlign.CENTER});
        this._pct = new St.Label({style_class: 'cs-meter-pct'});
        row.add_child(this._name);
        row.add_child(this._dot);
        row.add_child(this._pct);
        this._bar = new MeterBar(palette);
        this._caption = wrap(new St.Label({style_class: 'cs-caption'}));
        this.root.add_child(row);
        this.root.add_child(this._bar);
        this.root.add_child(this._caption);
    }

    update(window, nowMs, elapsedSinceReport) {
        const view = shown(window, this._settings.get_boolean('show-usage-left'));
        this._name.text = WINDOW_NAMES[window.label] ?? window.label;
        this._pct.text = `${Math.round(view.percent)}% ${view.suffix}`;
        const marker = this._settings.get_boolean('show-pace-marker') ? window.pace_percent : null;
        this._bar.setValue(window.used_percent, marker, window.level);
        const warning = paceWarning(window);
        this._dot.setLevel(this._settings.get_boolean('show-pace-dot') ? warning : null);

        const parts = [];
        const reset = resetCaption(window, nowMs);
        if (reset)
            parts.push(GLib.markup_escape_text(reset, -1));
        let pace = null;
        // A countdown only when running out leaves a wait before the reset;
        // the colour (amber or red) comes from the pace level.
        // At the limit there is no pace left to tell.
        if (window.used_percent >= 100)
            pace = null;
        else if (window.runs_out_in_seconds !== null && lockedOutFor(window, nowMs, elapsedSinceReport) < JUST_BEFORE_RESET_SECONDS)
            pace = 'on pace to run out just before reset';
        else if (window.runs_out_in_seconds !== null)
            pace = `runs out in ~${formatDuration(window.runs_out_in_seconds - elapsedSinceReport)}`;
        else if (window.projected_percent !== null)
            pace = `on track for ~${Math.round(window.projected_percent)}% by reset`;
        if (pace) {
            pace = GLib.markup_escape_text(pace, -1);
            parts.push(warning
                ? `<span foreground="${hexColor(this._palette.level(warning))}">${pace}</span>`
                : pace);
        }
        this._caption.clutter_text.set_markup(parts.join(' · '));
    }
}

function keyValueRow(key) {
    const row = new St.BoxLayout({style_class: 'cs-kv', visible: false});
    row.add_child(new St.Label({text: key, style_class: 'cs-kv-key', x_expand: true}));
    const value = new St.Label({style_class: 'cs-kv-value'});
    row.add_child(value);
    return [row, value];
}

// Where `tokensonar icons fetch` saves the official logos.
function fetchedIconsDir() {
    return GLib.build_filenamev([GLib.get_user_data_dir(), 'tokensonar', 'icons']);
}

// Fetching, timers and notifications, shared by the provider indicators.
// Listeners get 'data' after a refresh (or its start), 'tick' every second
// and 'icons' when fetched logos are added or removed.
class Store {
    constructor(extension, settings) {
        this._extension = extension;
        this.settings = settings;
        this.palette = new Palette(settings);
        this.overview = null;
        this.error = null;
        this.loading = false;
        this.fetchedAtMs = 0;
        this.alerts = {};
        this._cancellable = new Gio.Cancellable();
        this._listeners = new Map();
        this._nextListener = 1;

        // `sign-ins-changed`: Settings connected or signed out of an account.
        for (const key of ['providers', 'profiles', 'binary-path', 'config-file', 'sign-ins-changed'])
            settings.connectObject(`changed::${key}`, () => this.refresh({again: true}), this);
        settings.connectObject('changed::refresh-interval', () => this._startRefreshTimer(), this);
        this._startRefreshTimer();
        this._tickId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
            this._emit('tick');
            return GLib.SOURCE_CONTINUE;
        });
        // Logos fetched or deleted show at once; one fetch writes several
        // files, so the panel is rebuilt once they have settled.
        this._iconsMonitor = Gio.File.new_for_path(fetchedIconsDir())
            .monitor_directory(Gio.FileMonitorFlags.NONE, null);
        this._iconsMonitor.connect('changed', () => {
            if (this._iconsId)
                GLib.source_remove(this._iconsId);
            this._iconsId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
                this._iconsId = 0;
                this._emit('icons');
                return GLib.SOURCE_REMOVE;
            });
        });
    }

    connect(callback) {
        const id = this._nextListener++;
        this._listeners.set(id, callback);
        return id;
    }

    disconnect(id) {
        this._listeners.delete(id);
    }

    // A listener may add or remove listeners; one removed on the way is skipped.
    _emit(kind) {
        for (const id of [...this._listeners.keys()])
            this._listeners.get(id)?.(kind);
    }

    profiles() {
        return this.overview?.profiles ?? [];
    }

    icon(file) {
        return Gio.icon_new_for_string(GLib.build_filenamev([this._extension.path, 'icons', file]));
    }

    // A `-symbolic` file is recoloured by the shell to match the panel text.
    // A logo `tokensonar icons fetch` saved takes the place of the built-in
    // icon of the same style, so a colour icon never turns black and white.
    providerIcon(provider) {
        const entry = PROVIDERS[provider];
        if (!entry)
            return this.icon('tokensonar-symbolic.svg');
        const file = this.settings.get_string('icon-style') === 'mono' ? entry.monoIcon : entry.icon;
        const fetched = GLib.build_filenamev([fetchedIconsDir(), file]);
        return GLib.file_test(fetched, GLib.FileTest.IS_REGULAR)
            ? Gio.icon_new_for_string(fetched)
            : this.icon(file);
    }

    // `page` is read and cleared by the Settings window, also when it is
    // already open.
    openPreferences(page = '') {
        // The Settings service shows one window at a time, ours or another
        // extension's, and refuses a second request without raising the
        // first, so raise it here.
        const open = global.display.list_all_windows()
            .filter(w => w.get_wm_class() === 'org.gnome.Shell.Extensions');
        const ours = open.find(w => w.get_title() === this._extension.metadata.name);
        if (open.length && !ours) {
            Main.notify(this._extension.metadata.name,
                `Close the settings of “${open[0].get_title()}” first`);
            Main.activateWindow(open[0]);
            return;
        }
        this.settings.set_string('prefs-page', page);
        if (ours)
            Main.activateWindow(ours);
        else
            this._extension.openPreferences();
    }

    // Whether the watcher is set up for each provider, for the popup's empty
    // reset-post section.
    _readAlerts() {
        let values = null;
        let failure = null;
        try {
            values = readEnv(configPath(this.settings));
        } catch (e) {
            failure = `Cannot read the settings file: ${e.message}`;
        }
        this.alerts = Object.fromEntries(Object.keys(PROVIDERS).map(provider =>
            [provider, values ? alertsStatus(values, provider) : {ready: false, reason: failure}]));
    }

    _startRefreshTimer() {
        if (this._refreshId)
            GLib.source_remove(this._refreshId);
        this._refreshId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT,
            this.settings.get_int('refresh-interval'), () => {
                this.refresh();
                return GLib.SOURCE_CONTINUE;
            });
    }

    // `again`: a settings change, which needs a run with the new argv even
    // when one is under way; any other caller is served by that run.
    async refresh({again = false} = {}) {
        if (this.loading) {
            this._refreshAgain ||= again;
            return;
        }
        this.loading = true;
        this._refreshAgain = false;
        this._readAlerts();
        this._emit('data');
        try {
            const binary = findBinary(this.settings.get_string('binary-path'));
            if (!binary)
                throw new Error('tokensonar not found in PATH, ~/.cargo/bin or ~/.local/bin');
            const overview = await runUsage(usageArgv(binary, this.settings), this._cancellable);
            this.overview = overview;
            this.error = null;
            this.fetchedAtMs = Date.now();
            this._notifyNewPosts(overview);
        } catch (e) {
            if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED))
                return;
            this.error = e.message;
        } finally {
            this.loading = false;
        }
        this._emit('data');
        if (this._refreshAgain)
            this.refresh();
    }

    // The last post announced per provider is kept in the settings, so a
    // post that arrives while the screen is locked or the session is out is
    // still announced once. A post already there the first time a provider
    // reports is only recorded; a provider that reports with no post yet is
    // recorded with an empty id, so its first post is announced.
    _notifyNewPosts(overview) {
        const known = new Map(this.settings.get_strv('announced-posts').map(entry => {
            const colon = entry.indexOf(':');
            return [entry.slice(0, colon), entry.slice(colon + 1)];
        }));
        let changed = false;
        for (const profile of overview.profiles) {
            if (!profile.report)
                continue;
            const post = profile.report.latest_reset_post;
            if (!post) {
                if (!known.has(profile.provider)) {
                    known.set(profile.provider, '');
                    changed = true;
                }
                continue;
            }
            if (known.get(profile.provider) === post.id)
                continue;
            if (known.has(profile.provider) && this.settings.get_boolean('notify-new-posts'))
                this._announce(profile.provider, post);
            known.set(profile.provider, post.id);
            changed = true;
        }
        if (changed)
            this.settings.set_strv('announced-posts', [...known].map(([provider, id]) => `${provider}:${id}`));
    }

    _announce(provider, post) {
        if (!this._source) {
            this._source = new MessageTray.Source({
                title: 'Token Sonar',
                icon: this.icon('tokensonar-symbolic.svg'),
            });
            this._source.connect('destroy', () => {
                this._source = null;
            });
            Main.messageTray.add(this._source);
        }
        const notification = new MessageTray.Notification({
            source: this._source,
            title: `${PROVIDERS[provider]?.title ?? provider}: ${post.label}`,
            body: post.text,
            gicon: this.providerIcon(provider),
        });
        notification.connect('activated', () => {
            try {
                Gio.AppInfo.launch_default_for_uri(post.url, null);
            } catch (e) {
                logError(e, `tokensonar: cannot open ${post.url}`);
            }
        });
        this._source.addNotification(notification);
    }

    destroy() {
        this._cancellable.cancel();
        this._iconsMonitor.cancel();
        this.settings.disconnectObject(this);
        this._listeners.clear();
        this._source?.destroy();
        for (const id of [this._refreshId, this._tickId, this._iconsId]) {
            if (id)
                GLib.source_remove(id);
        }
        this._refreshId = 0;
        this._tickId = 0;
    }
}

// The panel item and popup of one provider. `provider` is null for the
// placeholder shown before the first answer or when tokensonar fails.
const Indicator = GObject.registerClass({GTypeName: typeName('Indicator')},
class Indicator extends PanelMenu.Button {
    _init(store, provider, showIcon) {
        super._init(0.5, provider ? `Token Sonar ${PROVIDERS[provider]?.title ?? provider}` : 'Token Sonar', false);
        this._store = store;
        this._settings = store.settings;
        this._palette = store.palette;
        this._provider = provider;
        this._showIcon = showIcon;
        this._meters = [];
        this._pills = [];
        this._pillKeys = null;
        this._panelKeys = null;
        this._panelGauges = [];
        this._ticks = 0;

        this._panel = new St.BoxLayout({style_class: 'cs-panel'});
        this.add_child(this._panel);
        this._buildPopup();

        this.menu.connect('open-state-changed', (_menu, open) => {
            if (!open)
                return;
            this._render();
            if (Date.now() - this._store.fetchedAtMs > STALE_SECONDS * 1000)
                this._store.refresh();
        });

        const rerender = () => {
            this._palette.reload();
            this._panelKeys = null;
            this._render();
        };
        for (const key of ['gauge-style', 'show-icon', 'show-percentage', 'show-reset', 'show-plan',
            'show-usage-left', 'panel-windows', 'show-pace-marker', 'show-pace-dot', 'show-percent-sign',
            'percent-in-gauge', 'show-window-tags', 'color-ok',
            'color-warn', 'color-crit', 'color-track', 'panel-gauge-size', 'popup-width',
            'icon-style', 'show-account', 'show-usage-page-button', 'reset-post-providers'])
            this._settings.connectObject(`changed::${key}`, rerender, this);
        this._settings.connectObject('changed::selected-profiles', () => this._render(), this);

        // New data updates the gauges in place; the panel is rebuilt only when
        // its profiles or windows change, so a refresh does not move anything.
        // Every second, but a full render only when a countdown needs it.
        this._listener = store.connect(kind => {
            if (kind === 'data') {
                this._render();
                return;
            }
            if (kind === 'icons') {
                this._panelKeys = null;
                this._render();
                return;
            }
            this._ticks++;
            if (this._ticks >= SLOW_TICK_SECONDS || this._needsLiveCountdown()) {
                this._ticks = 0;
                this._render();
            }
        });
        this._render();
    }

    _needsLiveCountdown() {
        const nowMs = Date.now();
        return this._profiles().some(p => (p.report?.windows ?? []).some(w => {
            const left = secondsUntil(w.resets_at, nowMs);
            return left !== null && left > -2 && left < LIVE_COUNTDOWN_SECONDS;
        }));
    }

    _buildPopup() {
        const item = new PopupMenu.PopupBaseMenuItem({reactive: false, can_focus: false, style_class: 'cs-popup-item'});
        this._card = new St.BoxLayout({...VERTICAL, style_class: 'cs-popup', x_expand: true});
        item.add_child(this._card);
        this.menu.addMenuItem(item);
        const card = this._card;

        // One pill per profile of this provider; shown only when there is more than one.
        this._switcher = new St.BoxLayout({style_class: 'cs-switcher', visible: false});
        card.add_child(this._switcher);

        const header = new St.BoxLayout({style_class: 'cs-header'});
        this._logo = new St.Icon({style_class: 'cs-logo', y_align: Clutter.ActorAlign.CENTER});
        // The built-in icons keep a margin inside their canvas; shift them so
        // the drawn edge lines up with the meters below. A fetched logo fills
        // its canvas and stays put. A negative CSS margin breaks the popup's
        // layout, so this is a translation, scaled like the stylesheet.
        const theme = St.ThemeContext.get_for_stage(global.stage);
        this._shiftLogo = () => {
            const fetched = this._logo.gicon instanceof Gio.FileIcon &&
                this._logo.gicon.get_file().has_prefix(Gio.File.new_for_path(fetchedIconsDir()));
            this._logo.translation_x = fetched ? 0 : -2 * theme.scale_factor;
        };
        this._shiftLogo();
        theme.connectObject('notify::scale-factor', this._shiftLogo, this);
        const titles = new St.BoxLayout({...VERTICAL, style_class: 'cs-titles', x_expand: true, y_align: Clutter.ActorAlign.CENTER});
        this._title = new St.Label({text: 'Token Sonar', style_class: 'cs-title'});
        // Opacity rather than a colour, so it follows both the light and the dark shell theme.
        this._account = new St.Label({style_class: 'cs-account', opacity: 204, visible: false});
        this._subtitle = wrap(new St.Label({text: 'Loading…', style_class: 'cs-subtitle'}));
        titles.add_child(this._title);
        titles.add_child(this._account);
        titles.add_child(this._subtitle);
        this._badge = new St.Label({style_class: 'cs-badge', y_align: Clutter.ActorAlign.CENTER, visible: false});
        header.add_child(this._logo);
        header.add_child(titles);
        header.add_child(this._badge);
        card.add_child(header);

        this._errorLabel = wrap(new St.Label({style_class: 'cs-error', visible: false}));
        card.add_child(this._errorLabel);
        this._signInButton = new St.Button({label: 'Sign in', style_class: 'cs-secondary', visible: false, can_focus: true});
        this._signInButton.connect('clicked', () => this._signIn());
        card.add_child(this._signInButton);

        this._limitsHeading = new St.Label({text: 'USAGE LIMITS', style_class: 'cs-section'});
        card.add_child(this._limitsHeading);
        this._metersBox = new St.BoxLayout({...VERTICAL, style_class: 'cs-meters'});
        card.add_child(this._metersBox);

        [this._bankedRow, this._bankedValue] = keyValueRow('Banked resets');
        [this._creditsRow, this._creditsValue] = keyValueRow('Credits');
        [this._spendRow, this._spendValue] = keyValueRow('Extra usage');
        card.add_child(this._bankedRow);
        card.add_child(this._creditsRow);
        card.add_child(this._spendRow);
        this._spendBar = new MeterBar(this._palette, {visible: false});
        card.add_child(this._spendBar);

        this._postHeading = new St.Label({text: 'LATEST RESET POST', style_class: 'cs-section cs-section-divider'});
        card.add_child(this._postHeading);
        this._postButton = new St.Button({style_class: 'cs-post', x_expand: true, can_focus: true});
        const postBox = new St.BoxLayout({...VERTICAL, x_expand: true});
        this._postTitle = new St.Label({style_class: 'cs-post-title'});
        this._postText = wrap(new St.Label({style_class: 'cs-caption'}));
        postBox.add_child(this._postTitle);
        postBox.add_child(this._postText);
        this._postButton.set_child(postBox);
        this._postButton.connect('clicked', () => {
            const url = this._selected()?.report?.latest_reset_post?.url;
            if (url)
                this._open(url);
        });
        card.add_child(this._postButton);
        this._alertsButton = new St.Button({label: 'Set up alerts', style_class: 'cs-secondary', visible: false, can_focus: true});
        this._alertsButton.connect('clicked', () => {
            this.menu.close();
            this._store.openPreferences('alerts');
        });
        card.add_child(this._alertsButton);

        this._actions = new St.BoxLayout({style_class: 'cs-actions'});
        this._usageButton = new St.Button({label: 'Usage page', style_class: 'cs-primary', x_expand: true, can_focus: true});
        this._usageButton.connect('clicked', () => {
            const page = PROVIDERS[this._selected()?.provider]?.usagePage;
            if (page)
                this._open(page);
        });
        this._actions.add_child(this._usageButton);
        card.add_child(this._actions);

        const footer = new St.BoxLayout({style_class: 'cs-footer'});
        this._updated = new St.Label({style_class: 'cs-updated', x_expand: true, y_align: Clutter.ActorAlign.CENTER});
        const settingsButton = new St.Button({label: '⚙ Settings', style_class: 'cs-link', can_focus: true});
        settingsButton.connect('clicked', () => {
            this.menu.close();
            this._store.openPreferences();
        });
        this._refreshButton = new St.Button({label: '↻ Refresh', style_class: 'cs-link', can_focus: true});
        this._refreshButton.connect('clicked', () => this._store.refresh());
        footer.add_child(this._updated);
        footer.add_child(settingsButton);
        footer.add_child(this._refreshButton);
        card.add_child(footer);
    }

    _open(uri) {
        try {
            Gio.AppInfo.launch_default_for_uri(uri, null);
        } catch (e) {
            logError(e, `tokensonar: cannot open ${uri}`);
        }
        this.menu.close();
    }

    _signIn() {
        const profile = this._selected();
        if (!profile)
            return;
        // A sign-in of tokensonar's own is made again in Settings.
        if (profile.connected) {
            this.menu.close();
            this._store.openPreferences('profiles');
            return;
        }
        try {
            launchInTerminal(profile.sign_in.argv, profile.sign_in.env);
        } catch (e) {
            this._signInError = e.message;
            this._render();
            return;
        }
        this._signInError = null;
        this.menu.close();
    }

    _profiles() {
        return this._provider
            ? this._store.profiles().filter(p => p.provider === this._provider)
            : [];
    }

    _selected() {
        const profiles = this._profiles();
        const prefix = `${this._provider}:`;
        const key = this._settings.get_strv('selected-profiles').find(k => k.startsWith(prefix));
        return profiles.find(p => profileKey(p) === key) ?? profiles[0] ?? null;
    }

    _select(profile) {
        const prefix = `${profile.provider}:`;
        const others = this._settings.get_strv('selected-profiles').filter(k => !k.startsWith(prefix));
        this._settings.set_strv('selected-profiles', [...others, profileKey(profile)]);
    }

    // The popup is only drawn while it is open; opening it renders it.
    _render() {
        const nowMs = Date.now();
        this._renderPanel(nowMs);
        // The button keeps its label, so the footer does not shift; the
        // status goes in the label that already takes the spare width.
        this._refreshButton.reactive = !this._store.loading;
        this._refreshButton.opacity = this._store.loading ? 128 : 255;
        if (!this.menu.isOpen)
            return;
        this._card.set_style(`width: ${this._settings.get_int('popup-width')}px;`);
        this._renderSwitcher();
        this._renderDetail(nowMs);
        const fetched = this._store.fetchedAtMs;
        if (this._store.loading)
            this._updated.text = 'Updating…';
        else
            this._updated.text = fetched
                ? `Checked ${clockTime(new Date(fetched).toISOString())}`
                : '';
    }

    // Rebuilt only when the set of profiles or a panel setting changes; the
    // gauges themselves are updated in place.
    _renderPanel(nowMs) {
        const profiles = this._profiles();
        const mode = this._settings.get_string('panel-windows');
        const keys = profiles.map(p =>
            `${profileKey(p)}/${p.report ? panelWindows(p.report, mode).map(w => w.label).join(',') : 'error'}`).join('|');
        if (keys !== this._panelKeys) {
            this._panel.destroy_all_children();
            this._panelGauges = [];
            this._emptyLabel = null;
            this._panelKeys = keys;
            if (!profiles.length) {
                this._panel.add_child(new St.Icon({gicon: this._store.icon('tokensonar-symbolic.svg'), style_class: 'cs-panel-icon'}));
                this._emptyLabel = new St.Label({style_class: 'cs-panel-pct', y_align: Clutter.ActorAlign.CENTER});
                this._panel.add_child(this._emptyLabel);
            }
            profiles.forEach((profile, index) => {
                if (index > 0)
                    this._panel.add_child(new St.Widget({style_class: 'cs-panel-divider', y_align: Clutter.ActorAlign.CENTER}));
                const group = new St.BoxLayout({style_class: 'cs-panel-group'});
                // Next to another provider's item, or with several sign-ins,
                // the icon tells them apart, so it is always shown then.
                if (this._showIcon || profiles.length > 1 || this._settings.get_boolean('show-icon'))
                    group.add_child(new St.Icon({gicon: this._store.providerIcon(profile.provider), style_class: 'cs-panel-icon'}));
                const entry = {key: profileKey(profile), gauges: [], plan: null, status: null};
                if (profile.report) {
                    const windows = panelWindows(profile.report, mode);
                    for (let i = 0; i < windows.length; i++) {
                        const gauge = new PanelGauge(this._palette, this._settings);
                        entry.gauges.push(gauge);
                        group.add_child(gauge.root);
                    }
                    if (this._settings.get_boolean('show-plan') && profile.report.plan) {
                        entry.plan = new St.Label({style_class: 'cs-panel-plan', y_align: Clutter.ActorAlign.CENTER});
                        group.add_child(entry.plan);
                    }
                }
                if (!entry.gauges.length) {
                    entry.status = new St.Label({style_class: 'cs-panel-pct cs-dim', y_align: Clutter.ActorAlign.CENTER});
                    group.add_child(entry.status);
                }
                this._panelGauges.push(entry);
                this._panel.add_child(group);
            });
        }

        if (this._emptyLabel)
            this._emptyLabel.text = this._store.error ? '!' : '…';
        profiles.forEach((profile, i) => {
            const entry = this._panelGauges[i];
            const report = profile.report;
            if (report) {
                const windows = panelWindows(report, mode);
                windows.forEach((window, j) =>
                    entry.gauges[j]?.update(window, report.limit_reached, nowMs,
                        !resetTogether(window, windows[j + 1])));
                if (entry.plan)
                    entry.plan.text = planBadge(report.plan);
            }
            if (entry.status)
                entry.status.text = profile.error?.kind === 'sign_in' ? 'sign in' : report ? '–' : '!';
        });
    }

    // Pills are rebuilt only when the profile list changes.
    _renderSwitcher() {
        const profiles = this._profiles();
        this._switcher.visible = profiles.length > 1;
        const keys = profiles.map(profileKey).join('|');
        if (keys !== this._pillKeys) {
            this._switcher.destroy_all_children();
            this._pills = [];
            this._pillKeys = keys;
            if (profiles.length > 1) {
                for (const profile of profiles) {
                    const button = new St.Button({style_class: 'cs-pill', x_expand: true, can_focus: true, toggle_mode: true});
                    // Name over value, so three or four pills still fit the popup.
                    const box = new St.BoxLayout({...VERTICAL, x_align: Clutter.ActorAlign.CENTER});
                    box.add_child(new St.Label({text: pillName(profile), style_class: 'cs-pill-box', x_align: Clutter.ActorAlign.CENTER}));
                    const value = new St.Label({style_class: 'cs-pill-value', x_align: Clutter.ActorAlign.CENTER});
                    box.add_child(value);
                    button.set_child(box);
                    button.connect('clicked', () => this._select(profile));
                    this._pills.push({button, value});
                    this._switcher.add_child(button);
                }
            }
        }
        if (profiles.length < 2)
            return;
        const selectedKey = profileKey(this._selected());
        const left = this._settings.get_boolean('show-usage-left');
        profiles.forEach((profile, i) => {
            const {button, value} = this._pills[i];
            const report = profile.report;
            const head = report?.headline != null
                ? report.windows[report.headline]
                : report ? panelWindows(report, 'headline')[0] ?? null : null;
            button.checked = profileKey(profile) === selectedKey;
            value.text = head ? `${Math.round(shown(head, left).percent)}%` : '!';
            value.set_style(head && head.level !== 'ok'
                ? `color: ${cssColor(this._palette.level(head.level))};`
                : null);
        });
    }

    _renderDetail(nowMs) {
        const profile = this._selected();
        const report = profile?.report ?? null;
        const provider = profile ? PROVIDERS[profile.provider] : null;
        const storeError = this._store.error;

        this._logo.gicon = profile ? this._store.providerIcon(profile.provider) : this._store.icon('tokensonar-symbolic.svg');
        this._shiftLogo();
        this._title.text = profile ? profileTitle(profile) : 'Token Sonar';
        const account = profile?.account;
        const who = account
            ? [account.name ?? account.email, account.organization].filter(Boolean).join(' · ')
            : '';
        this._account.text = who;
        this._account.visible = Boolean(who) && this._settings.get_boolean('show-account');
        // The row holds only this button, so it goes with it.
        this._actions.visible = Boolean(provider) && this._settings.get_boolean('show-usage-page-button');
        this._usageButton.label = provider ? `${provider.title} usage page` : 'Usage page';

        const problems = [];
        if (storeError)
            problems.push(`Could not update: ${storeError}`);
        if (this._signInError)
            problems.push(this._signInError);
        if (profile?.error)
            problems.push(profile.error.message);
        else if (report?.live_error)
            problems.push(`Live: ${report.live_error}`);
        const endsIn = profile?.connected ? secondsUntil(profile.sign_in_ends_at, nowMs) : null;
        const endingSoon = !profile?.error && endsIn !== null && endsIn < SIGN_IN_REMINDER_SECONDS;
        if (endingSoon) {
            problems.push(endsIn > 0
                ? `Sign-in ends on ${localTime(profile.sign_in_ends_at, '%a %-d %b')}. Connect again in Settings.`
                : `Sign-in ended on ${localTime(profile.sign_in_ends_at, '%-d %b')}. Connect again in Settings.`);
        }
        this._errorLabel.visible = problems.length > 0;
        this._errorLabel.text = problems.join('\n');
        this._signInButton.visible = profile?.error?.kind === 'sign_in' || endingSoon;
        this._signInButton.label = profile?.connected ? 'Connect again' : `Sign in to ${provider?.title ?? ''}`;

        const hasReport = Boolean(report);
        const showPosts = hasReport && this._settings.get_strv('reset-post-providers').includes(profile.provider);
        for (const widget of [this._limitsHeading, this._metersBox])
            widget.visible = hasReport;
        for (const widget of [this._postHeading, this._postButton])
            widget.visible = showPosts;
        this._badge.visible = Boolean(report?.plan);
        this._badge.text = planBadge(report?.plan);
        this._alertsButton.visible = false;
        if (!report) {
            this._subtitle.text = profile || storeError ? 'No data' : 'Loading…';
            for (const row of [this._bankedRow, this._creditsRow, this._spendRow, this._spendBar])
                row.visible = false;
            return;
        }

        // When the numbers were measured; the footer says when we last asked.
        const sources = {live: 'live', session_log: 'session log', cache: 'cached', file: 'usage file'};
        this._subtitle.text = `${sources[report.source.kind] ?? report.source.kind} · ${clockTime(report.observed_at)}`;

        const elapsed = (nowMs - Date.parse(this._store.overview.generated_at)) / 1000;
        while (this._meters.length < report.windows.length) {
            const meter = new Meter(this._palette, this._settings);
            this._meters.push(meter);
            this._metersBox.add_child(meter.root);
        }
        this._meters.forEach((meter, i) => {
            const window = report.windows[i];
            meter.root.visible = Boolean(window);
            if (window)
                meter.update(window, nowMs, elapsed);
        });
        this._limitsHeading.text = report.limit_reached ? 'USAGE LIMITS · LIMIT REACHED' : 'USAGE LIMITS';

        const banked = report.banked_resets;
        this._bankedRow.visible = Boolean(banked);
        if (banked)
            this._bankedValue.text = `${banked.available} available · ${banked.usable_now} usable now`;

        const credits = report.credits;
        this._creditsRow.visible = Boolean(credits);
        if (credits)
            this._creditsValue.text = credits.unlimited ? 'unlimited' : credits.balance !== null ? money(credits.balance) : 'available';

        const spend = report.spend;
        this._spendRow.visible = Boolean(spend);
        this._spendBar.visible = Boolean(spend) && spend.percent !== null;
        if (spend) {
            const parts = [money(spend.used, spend.currency)];
            if (spend.limit !== null)
                parts.push(`of ${money(spend.limit)}`);
            if (spend.percent !== null)
                parts.push(`(${Math.round(spend.percent)}%)`);
            this._spendValue.text = parts.join(' ');
            if (spend.percent !== null)
                this._spendBar.setValue(spend.percent, null, spend.level);
        }

        if (!showPosts)
            return;
        const post = report.latest_reset_post;
        if (post) {
            this._postTitle.text = `${post.label} · @${post.username} · ${localTime(post.created_at)}`;
            this._postText.text = post.text.split(/\s+/).join(' ');
            this._postButton.reactive = true;
        } else {
            const alerts = this._store.alerts[profile.provider];
            this._postTitle.text = 'None seen yet';
            this._postText.text = alerts?.ready ? `Following ${alerts.followed.join(', ')}` : alerts?.reason ?? '';
            this._postButton.reactive = false;
            this._alertsButton.visible = !alerts?.ready;
        }
    }

    destroy() {
        this._store.disconnect(this._listener);
        this._settings.disconnectObject(this);
        St.ThemeContext.get_for_stage(global.stage).disconnectObject(this);
        super.destroy();
    }
});

export default class TokenSonarExtension extends Extension {
    enable() {
        this._settings = this.getSettings();
        this._store = new Store(this, this._settings);
        this._indicators = [];
        this._indicatorProviders = null;
        // Connected before any indicator, so a change in the providers is
        // handled before the old indicators would render it.
        this._storeListener = this._store.connect(kind => {
            if (kind === 'data')
                this._syncIndicators(false);
        });
        this._syncIndicators(true);
        this._settings.connectObject(
            'changed::panel-box', () => this._syncIndicators(true),
            'changed::panel-index', () => this._syncIndicators(true),
            this);
        Main.wm.addKeybinding('popup-shortcut', this._settings, Meta.KeyBindingFlags.NONE,
            // POPUP too: with a popup open the shell is in popup mode, and
            // the second press must still reach this to close it.
            Shell.ActionMode.NORMAL | Shell.ActionMode.OVERVIEW | Shell.ActionMode.POPUP,
            () => this._toggleMenus());
        this._store.refresh();
    }

    // One item per provider that has a profile, in the order tokensonar
    // reports them; a single placeholder until there is one.
    _providers() {
        const providers = [...new Set(this._store.profiles().map(p => p.provider))];
        return providers.length ? providers : [null];
    }

    _syncIndicators(force) {
        const providers = this._providers();
        const key = providers.join(',');
        if (!force && key === this._indicatorProviders)
            return;
        this._destroyIndicators();
        this._indicatorProviders = key;
        const box = this._settings.get_string('panel-box');
        const index = this._settings.get_int('panel-index');
        providers.forEach((provider, i) => {
            const indicator = new Indicator(this._store, provider, providers.length > 1);
            Main.panel.addToStatusArea(`${this.uuid}-${provider ?? 'status'}`, indicator, index + i, box);
            this._indicators.push(indicator);
        });
    }

    // The shortcut opens the first popup and, pressed again, closes the open
    // one. While a popup is open, Left and Right move to the other provider's.
    _toggleMenus() {
        const open = this._indicators.find(i => i.menu.isOpen);
        if (open)
            open.menu.close();
        else
            this._indicators[0]?.menu.open();
    }

    _destroyIndicators() {
        for (const indicator of this._indicators ?? [])
            indicator.destroy();
        this._indicators = [];
    }

    disable() {
        Main.wm.removeKeybinding('popup-shortcut');
        this._settings?.disconnectObject(this);
        this._destroyIndicators();
        this._store?.destroy();
        this._store = null;
        this._indicatorProviders = null;
        this._settings = null;
    }
}
