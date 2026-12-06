// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

import Adw from 'gi://Adw';
import Gdk from 'gi://Gdk';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk';
import Pango from 'gi://Pango';

import {ExtensionPreferences} from 'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';

import {alertsPage} from './alertsPage.js';
import {configPath, findBinary, toolError} from './shared.js';

const COLOR_KEYS = [
    ['color-ok', 'Normal', 'Under 70% used; a pace that stays under 80% by reset'],
    ['color-warn', 'Warning', '70% used; the pace dot: on track for 80%, or to run out just before reset'],
    ['color-crit', 'Critical', '90% used or limit reached; the pace dot: runs out with a long wait for the reset'],
    ['color-track', 'Track', 'The unfilled part of gauges and meters'],
];

const PROVIDERS = [['codex', 'Codex'], ['claude', 'Claude']];
const PROVIDER_TITLES = Object.fromEntries(PROVIDERS);
// What `tokensonar login --name` accepts: not a provider's id either.
const NAME_PATTERN = /^(?!(?:codex|claude)$)[A-Za-z0-9][A-Za-z0-9_-]{0,31}$/;

// Runs the tool; resolves with what it printed, rejects with its last error.
function runTool(settings, args) {
    const binary = findBinary(settings.get_string('binary-path'));
    if (!binary)
        return Promise.reject(new Error('tokensonar not found'));
    return new Promise((resolve, reject) => {
        const proc = Gio.Subprocess.new([binary, ...args], Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
        proc.communicate_utf8_async(null, null, (p, result) => {
            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(result);
                if (!p.get_successful())
                    throw new Error(toolError(stderr));
                resolve(stdout);
            } catch (e) {
                reject(e);
            }
        });
    });
}

// What `tokensonar profiles --json` says about `specs`, in their order, or
// about the detected sign-ins when there are none: [{provider, name, home,
// usage_file, connected, spec, sign_in_ends_at}].
async function listProfiles(settings, specs) {
    const args = ['profiles', '--json', '--env-file', configPath(settings)];
    if (specs.length) {
        for (const spec of specs)
            args.push('--profile', spec);
    } else {
        for (const provider of settings.get_strv('providers'))
            args.push('--provider', provider);
    }
    return JSON.parse(await runTool(settings, args));
}

// Calls `onLine` for each line of `stream`; resolves at its end.
function readLines(stream, onLine) {
    const data = new Gio.DataInputStream({base_stream: stream, close_base_stream: true});
    return new Promise(resolve => {
        const next = () => data.read_line_async(GLib.PRIORITY_DEFAULT, null, (d, result) => {
            let line;
            try {
                [line] = d.read_line_finish_utf8(result);
            } catch {
                resolve();
                return;
            }
            if (line === null) {
                resolve();
                return;
            }
            try {
                onLine(line);
            } catch (e) {
                console.error(`tokensonar: cannot handle "${line}": ${e.message}`);
            }
            next();
        });
        next();
    });
}

// Whether a browser was started for `uri`.
function openUri(uri) {
    try {
        Gio.AppInfo.launch_default_for_uri(uri, null);
        return true;
    } catch (e) {
        console.error(`tokensonar: cannot open ${uri}: ${e.message}`);
        return false;
    }
}

function dayOf(iso, format = '%-d %b') {
    const date = iso ? GLib.DateTime.new_from_iso8601(iso, null) : null;
    return date ? date.to_local().format(format) : '';
}

function toast(window, title) {
    window.add_toast(new Adw.Toast({title, timeout: 5, use_markup: false}));
}

// Where `tokensonar login` keeps a sign-in; the tool reads XDG_DATA_HOME
// the same way.
function connectedHome(provider, name) {
    return GLib.build_filenamev([GLib.get_user_data_dir(), 'tokensonar', `${provider}-${name}`]);
}

// Resolves with {name, useCode}, or null when cancelled. `again`: `name` is
// the sign-in to make again, so keeping it replaces nothing unexpected.
function askConnect(window, provider, name, again) {
    const title = PROVIDER_TITLES[provider];
    const dialog = new Adw.AlertDialog({
        heading: `Connect a ${title} account`,
        body: provider === 'claude'
            ? 'Your browser opens to sign in and comes back here by itself. If the browser cannot reach this computer, use a code instead.'
            : 'Your browser opens to sign in and comes back here by itself. To sign in on another device, use a code instead.',
    });
    const entry = new Gtk.Entry({text: name, placeholder_text: 'e.g. work or personal', activates_default: true});
    const box = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 6});
    box.append(new Gtk.Label({label: 'A name for this sign-in, shown in the popup', xalign: 0, css_classes: ['dim-label']}));
    box.append(entry);
    const replaces = new Gtk.Label({
        label: 'A sign-in with this name exists; connecting replaces it.',
        xalign: 0,
        wrap: true,
        css_classes: ['warning'],
    });
    box.append(replaces);
    dialog.set_extra_child(box);
    dialog.focus_widget = entry;
    dialog.add_response('cancel', 'Cancel');
    dialog.add_response('code', 'Use a Code');
    dialog.add_response('connect', 'Connect');
    dialog.set_response_appearance('connect', Adw.ResponseAppearance.SUGGESTED);
    dialog.set_default_response('connect');
    dialog.set_close_response('cancel');
    const check = () => {
        const ok = NAME_PATTERN.test(entry.text);
        replaces.visible = ok && !(again && entry.text === name) &&
            GLib.file_test(connectedHome(provider, entry.text), GLib.FileTest.EXISTS);
        dialog.set_response_enabled('connect', ok);
        dialog.set_response_enabled('code', ok);
        // An empty box waits for a name; only a wrong one is an error.
        if (ok || !entry.text)
            entry.remove_css_class('error');
        else
            entry.add_css_class('error');
    };
    entry.connect('changed', check);
    check();
    return new Promise(resolve => {
        dialog.connect('response', (_d, response) => resolve(
            response === 'cancel' ? null : {name: entry.text, useCode: response === 'code'}));
        dialog.present(window);
    });
}

// Which provider a usage file holds; null when cancelled.
function askProvider(window, path) {
    const dialog = new Adw.AlertDialog({
        heading: 'Whose usage is this?',
        body: GLib.path_get_basename(path),
    });
    dialog.add_response('cancel', 'Cancel');
    for (const [id, title] of PROVIDERS)
        dialog.add_response(id, title);
    dialog.set_close_response('cancel');
    return new Promise(resolve => {
        dialog.connect('response', (_d, response) => resolve(response === 'cancel' ? null : response));
        dialog.present(window);
    });
}

// The code a Claude sign-in page shows; null when cancelled.
// `url`: the page to show when no browser could be opened for it.
// `shown` gets the dialog, so the sign-in can close it when it ends.
function askCode(window, url, shown) {
    const dialog = new Adw.AlertDialog({
        heading: 'Paste the code',
        body: 'After you authorize in the browser, the page shows a code. Paste it here.',
    });
    const entry = new Gtk.Entry({activates_default: true});
    if (url) {
        const box = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 6});
        box.append(new Gtk.Label({label: 'Open this address in a browser:', xalign: 0, css_classes: ['dim-label']}));
        box.append(new Gtk.Label({label: url, xalign: 0, selectable: true, wrap: true, wrap_mode: Pango.WrapMode.CHAR}));
        box.append(entry);
        dialog.set_extra_child(box);
    } else {
        dialog.set_extra_child(entry);
    }
    dialog.focus_widget = entry;
    shown(dialog);
    dialog.add_response('cancel', 'Cancel');
    dialog.add_response('apply', 'Sign In');
    dialog.set_response_appearance('apply', Adw.ResponseAppearance.SUGGESTED);
    dialog.set_default_response('apply');
    dialog.set_close_response('cancel');
    const check = () => dialog.set_response_enabled('apply', entry.text.trim().length > 0);
    entry.connect('changed', check);
    check();
    return new Promise(resolve => {
        dialog.connect('response', (_d, response) =>
            resolve(response === 'apply' ? entry.text.trim() : null));
        dialog.present(window);
    });
}

// A row that signs in to one provider with `tokensonar login`.
class ConnectRow {
    constructor(settings, window, provider, onConnected) {
        this._settings = settings;
        this._window = window;
        this._provider = provider;
        this._onConnected = onConnected;
        this._proc = null;
        this._dialog = null;
        this._connected = null;
        const tool = provider === 'claude' ? 'Claude Code' : 'the Codex CLI';
        this._idle = `Signs in through the browser; ${tool} is not needed`;
        this.row = new Adw.ActionRow({
            title: `Connect a ${PROVIDER_TITLES[provider]} account`,
            subtitle: this._idle,
            subtitle_selectable: true,
            use_markup: false,
        });
        this._cancel = new Gtk.Button({label: 'Cancel', valign: Gtk.Align.CENTER, visible: false});
        this._cancel.connect('clicked', () => this.stop());
        this._connect = new Gtk.Button({label: 'Connect…', valign: Gtk.Align.CENTER});
        this._connect.connect('clicked', () => this.start(''));
        this.row.add_suffix(this._cancel);
        this.row.add_suffix(this._connect);
    }

    // `name`: the sign-in to make again; '' for a new one.
    async start(name) {
        if (this._proc)
            return;
        // A new sign-in gets no made-up name: only the person knows which
        // account they are about to connect.
        const choice = await askConnect(this._window, this._provider, name, Boolean(name));
        if (choice)
            this._run(choice.name, choice.useCode);
    }

    get busy() {
        return this._proc !== null;
    }

    stop() {
        this._proc?.force_exit();
        this._dialog?.close();
    }

    // For a closing window: ends the sign-in without touching the row.
    dispose() {
        const proc = this._proc;
        this._proc = null;
        proc?.force_exit();
    }

    // After a sign-out: the row no longer says that sign-in is connected.
    forget(name) {
        if (!this._proc && this._connected === name)
            this._finish();
    }

    // `connected`: the name the row now reports as connected.
    _finish(text = null, connected = null) {
        this._connected = connected;
        this._proc = null;
        this._dialog?.close();
        this._dialog = null;
        this._connect.sensitive = true;
        this._cancel.visible = false;
        this.row.subtitle = text ?? this._idle;
    }

    _run(name, useCode) {
        const binary = findBinary(this._settings.get_string('binary-path'));
        if (!binary) {
            this._finish('Failed: tokensonar not found');
            return;
        }
        const argv = [binary, 'login', this._provider, '--name', name, '--json', '--no-browser'];
        if (useCode)
            argv.push('--code');
        let proc;
        try {
            proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDIN_PIPE |
                Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
        } catch (e) {
            this._finish(`Failed: ${e.message}`);
            return;
        }
        this._proc = proc;
        this._connect.sensitive = false;
        this._cancel.visible = true;
        this.row.subtitle = 'Starting…';
        let done = null;
        let lastError = '';
        let tooOld = false;
        let opened = true;
        let url = null;
        const onEvent = line => {
            let event;
            try {
                event = JSON.parse(line);
            } catch {
                return;
            }
            if (this._proc !== proc)
                return;
            switch (event.event) {
            case 'open':
                opened = openUri(event.url);
                url = event.url;
                this.row.subtitle = opened ? 'Waiting for the browser…' : `Open this address in a browser: ${url}`;
                break;
            case 'paste':
                this.row.subtitle = 'Waiting for the code…';
                let pasteDialog = null;
                askCode(this._window, opened ? null : url, dialog => {
                    pasteDialog = dialog;
                    this._dialog = dialog;
                }).then(code => {
                    if (this._dialog === pasteDialog)
                        this._dialog = null;
                    if (this._proc !== proc)
                        return;
                    if (code === null) {
                        proc.force_exit();
                        return;
                    }
                    try {
                        const stdin = proc.get_stdin_pipe();
                        stdin.write_bytes(new GLib.Bytes(new TextEncoder().encode(`${code}\n`)), null);
                        stdin.close(null);
                    } catch (e) {
                        // The sign-in ended meanwhile; its exit says why.
                        console.error(`tokensonar: cannot pass the code on: ${e.message}`);
                        return;
                    }
                    this.row.subtitle = 'Checking the code…';
                });
                break;
            case 'device':
                this.row.subtitle = `Enter ${event.code} at ${event.url.replace(/^https:\/\//, '')}`;
                this._showDeviceCode(proc, event);
                break;
            case 'done':
                done = event;
                break;
            }
        };
        Promise.all([
            readLines(proc.get_stdout_pipe(), onEvent),
            readLines(proc.get_stderr_pipe(), line => {
                if (line.includes('unknown command "login"'))
                    tooOld = true;
                if (line.trim())
                    lastError = line;
            }),
        ]).then(() => proc.wait_async(null, (p, result) => {
            try {
                p.wait_finish(result);
            } catch {}
            if (this._proc !== proc)
                return;
            if (done) {
                this._finish(`Connected: ${done.name}`, done.name);
                this._onConnected(done);
            } else if (p.get_if_signaled()) {
                this._finish();
            } else if (tooOld) {
                this._finish('Failed: this tokensonar cannot connect accounts; update it');
            } else {
                this._finish(`Failed: ${toolError(lastError)}`);
            }
        }));
    }

    _showDeviceCode(proc, event) {
        const dialog = new Adw.AlertDialog({
            heading: 'Enter this code',
            body: `Open ${event.url} on any device, sign in, and enter the code. This window carries on by itself.`,
        });
        // A response closes the dialog, so opening the page is a button of
        // its own: the code has to stay in sight while it is typed there.
        const box = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 12});
        box.append(new Gtk.Label({label: event.code, selectable: true, css_classes: ['title-1']}));
        const open = new Gtk.Button({label: 'Open Page', halign: Gtk.Align.CENTER, css_classes: ['pill', 'suggested-action']});
        open.connect('clicked', () => openUri(event.url));
        box.append(open);
        dialog.set_extra_child(box);
        dialog.add_response('cancel', 'Cancel');
        dialog.add_response('hide', 'Hide');
        dialog.set_close_response('hide');
        dialog.connect('response', (_d, response) => {
            if (this._dialog === dialog)
                this._dialog = null;
            if (response === 'cancel' && this._proc === proc)
                proc.force_exit();
        });
        this._dialog = dialog;
        dialog.present(this._window);
    }
}

// `tokensonar --version` prints "tokensonar 0.1.0"; a tool built before the
// flag existed rejects it.
function toolVersionOf(settings) {
    const binary = findBinary(settings.get_string('binary-path'));
    if (!binary)
        return Promise.reject(new Error('Not found'));
    return new Promise((resolve, reject) => {
        const proc = Gio.Subprocess.new([binary, '--version'], Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
        proc.communicate_utf8_async(null, null, (p, result) => {
            try {
                const [, stdout] = p.communicate_utf8_finish(result);
                if (!p.get_successful())
                    throw new Error('Unknown: update tokensonar');
                resolve(stdout.trim().replace(/^tokensonar\s+/, ''));
            } catch (e) {
                reject(e);
            }
        });
    });
}

// The shape `Profile::parse_spec` accepts, so an obvious typo fails here;
// the tool still reports anything subtler.
function validSpec(spec) {
    return /^(codex|claude):([^=:]+=)?\S.*$/.test(spec);
}

function switchRow(settings, key, title, subtitle = '') {
    const row = new Adw.SwitchRow({title, subtitle});
    settings.bind(key, row, 'active', Gio.SettingsBindFlags.DEFAULT);
    return row;
}

// A combo over a string key with fixed choices: [[value, label], ...].
function choiceRow(settings, key, title, choices, subtitle = '') {
    const row = new Adw.ComboRow({
        title,
        subtitle,
        model: Gtk.StringList.new(choices.map(([, label]) => label)),
    });
    const sync = () => {
        const index = choices.findIndex(([value]) => value === settings.get_string(key));
        row.selected = Math.max(0, index);
    };
    sync();
    settings.connect(`changed::${key}`, sync);
    row.connect('notify::selected', () => {
        const value = choices[row.selected]?.[0];
        if (value && value !== settings.get_string(key))
            settings.set_string(key, value);
    });
    return row;
}

function spinRow(settings, key, title, min, max, step, subtitle = '') {
    const row = Adw.SpinRow.new_with_range(min, max, step);
    row.title = title;
    row.subtitle = subtitle;
    settings.bind(key, row, 'value', Gio.SettingsBindFlags.DEFAULT);
    return row;
}

// Saved on Enter, on leaving the row, and when the window closes, through
// `closing`.
function entryRow(settings, key, title, closing) {
    const row = new Adw.EntryRow({title, show_apply_button: true});
    row.text = settings.get_string(key);
    const save = () => {
        const value = row.text.trim();
        if (value !== settings.get_string(key))
            settings.set_string(key, value);
    };
    row.connect('apply', save);
    const focus = new Gtk.EventControllerFocus();
    focus.connect('leave', save);
    row.add_controller(focus);
    // A leave fired while the closed window is torn down would call into
    // JS during garbage collection; the save on close covers it instead.
    closing.push(() => {
        save();
        row.remove_controller(focus);
    });
    settings.connect(`changed::${key}`, () => {
        if (row.text !== settings.get_string(key))
            row.text = settings.get_string(key);
    });
    return row;
}

function resetButton(settings, key) {
    const button = new Gtk.Button({
        icon_name: 'edit-undo-symbolic',
        tooltip_text: 'Reset to default',
        valign: Gtk.Align.CENTER,
        css_classes: ['flat'],
    });
    const sync = () => {
        button.sensitive = settings.get_user_value(key) !== null;
    };
    sync();
    settings.connect(`changed::${key}`, sync);
    button.connect('clicked', () => settings.reset(key));
    return button;
}

function colorRow(settings, key, title, subtitle) {
    const row = new Adw.ActionRow({title, subtitle});
    const button = new Gtk.ColorDialogButton({
        dialog: new Gtk.ColorDialog({with_alpha: true}),
        valign: Gtk.Align.CENTER,
    });
    const sync = () => {
        const rgba = new Gdk.RGBA();
        if (rgba.parse(settings.get_string(key)))
            button.rgba = rgba;
    };
    sync();
    settings.connect(`changed::${key}`, sync);
    button.connect('notify::rgba', () => {
        const value = button.rgba.to_string();
        const current = new Gdk.RGBA();
        if (!current.parse(settings.get_string(key)) || !current.equal(button.rgba))
            settings.set_string(key, value);
    });
    row.add_suffix(resetButton(settings, key));
    row.add_suffix(button);
    row.activatable_widget = button;
    return row;
}

// A key a shortcut may use without a modifier.
function isDedicatedKey(keyval) {
    return (keyval >= Gdk.KEY_F1 && keyval <= Gdk.KEY_F35) ||
        keyval === Gdk.KEY_Print || keyval === Gdk.KEY_Pause;
}

function shortcutRow(settings, window) {
    const key = 'popup-shortcut';
    const row = new Adw.ActionRow({title: 'Open or close the popup', subtitle: 'Press again to close; Left and Right switch popups'});
    const label = new Gtk.ShortcutLabel({disabled_text: 'Disabled', valign: Gtk.Align.CENTER});
    const sync = () => label.set_accelerator(settings.get_strv(key)[0] ?? '');
    sync();
    settings.connect(`changed::${key}`, sync);
    const clear = new Gtk.Button({
        icon_name: 'edit-clear-symbolic',
        tooltip_text: 'Clear the shortcut',
        valign: Gtk.Align.CENTER,
        css_classes: ['flat'],
    });
    clear.connect('clicked', () => settings.set_strv(key, []));
    row.add_suffix(label);
    row.add_suffix(clear);
    row.activatable = true;
    row.connect('activated', () => {
        const dialog = new Adw.AlertDialog({
            heading: 'Set shortcut',
            body: 'Press the new shortcut, Escape to cancel or Backspace to clear it.',
        });
        dialog.add_response('cancel', 'Cancel');
        const controller = new Gtk.EventControllerKey();
        controller.connect('key-pressed', (_c, keyval, keycode, state) => {
            const mask = state & Gtk.accelerator_get_default_mod_mask();
            if (!mask && keyval === Gdk.KEY_Escape) {
                dialog.close();
                return Gdk.EVENT_STOP;
            }
            if (!mask && keyval === Gdk.KEY_BackSpace) {
                settings.set_strv(key, []);
                dialog.close();
                return Gdk.EVENT_STOP;
            }
            if ((!mask && !isDedicatedKey(keyval)) || !Gtk.accelerator_valid(keyval, mask))
                return Gdk.EVENT_STOP;
            settings.set_strv(key, [Gtk.accelerator_name_with_keycode(null, keyval, keycode, mask)]);
            dialog.close();
            return Gdk.EVENT_STOP;
        });
        dialog.add_controller(controller);
        dialog.present(window);
    });
    return row;
}

export default class TokenSonarPreferences extends ExtensionPreferences {
    fillPreferencesWindow(window) {
        const settings = this.getSettings();
        // Handlers on these settings would outlive the window's widgets and
        // run on them after it closes; collect them to remove on close.
        const handlers = [];
        const connect = settings.connect.bind(settings);
        settings.connect = (...args) => {
            const id = connect(...args);
            handlers.push(id);
            return id;
        };
        window.set_default_size(640, 800);
        // The About tab's icon is the extension's own.
        const icons = Gtk.IconTheme.get_for_display(window.get_display());
        const iconDir = GLib.build_filenamev([this.path, 'icons']);
        if (!icons.get_search_path().includes(iconDir))
            icons.add_search_path(iconDir);
        // Larger tab labels and icons in the bar a narrow window shows at
        // the bottom; scoped to this window, since the Extensions app shows
        // every extension's settings from one process.
        window.add_css_class('tokensonar-prefs');
        const css = new Gtk.CssProvider();
        css.load_from_string(`
            .tokensonar-prefs viewswitcherbar viewswitcher button image { -gtk-icon-size: 22px; }
            .tokensonar-prefs viewswitcherbar viewswitcher button label { font-size: 11pt; }
        `);
        Gtk.StyleContext.add_provider_for_display(window.get_display(), css,
            Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        // The path rows' saves, run on close after the pages' own handlers:
        // a new path reloads the Alerts page, which saves its fields first.
        const closing = [];
        const pages = {
            general: this._generalPage(settings, closing),
            appearance: this._appearancePage(settings, window),
            alerts: alertsPage(settings, window, {switchRow, entryRow, closing}),
            profiles: this._profilesPage(settings, window),
            about: this._aboutPage(settings),
        };
        Object.values(pages).forEach(page => window.add(page));
        // The popup asks for a page this way, also when the window is open.
        const showRequested = () => {
            const page = pages[settings.get_string('prefs-page')];
            if (page)
                window.set_visible_page(page);
            if (settings.get_string('prefs-page'))
                settings.set_string('prefs-page', '');
        };
        showRequested();
        settings.connect('changed::prefs-page', showRequested);
        // Connected last, so the pages' own close handlers run first.
        window.connect('close-request', () => {
            closing.forEach(save => save());
            handlers.forEach(id => settings.disconnect(id));
            handlers.length = 0;
            Gtk.StyleContext.remove_provider_for_display(window.get_display(), css);
            return false;
        });
    }

    _aboutPage(settings) {
        const page = new Adw.PreferencesPage({title: 'About', icon_name: 'tokensonar-symbolic'});

        const hero = new Gtk.Box({orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 12, margin_bottom: 12});
        hero.append(new Gtk.Image({
            gicon: Gio.FileIcon.new(Gio.File.new_for_path(GLib.build_filenamev([this.path, 'icons', 'tokensonar.svg']))),
            pixel_size: 128,
            margin_bottom: 12,
        }));
        hero.append(new Gtk.Label({label: this.metadata.name, css_classes: ['title-1']}));
        hero.append(new Gtk.Label({label: 'Codex and Claude usage limits in your top bar', css_classes: ['dim-label'], wrap: true, justify: Gtk.Justification.CENTER}));
        const heroGroup = new Adw.PreferencesGroup();
        heroGroup.add(hero);
        page.add(heroGroup);

        const value = text => new Gtk.Label({label: text, css_classes: ['dim-label'], selectable: true});
        const details = new Adw.PreferencesGroup();
        const extension = new Adw.ActionRow({title: 'Extension'});
        extension.add_suffix(value(this.metadata['version-name'] ?? String(this.metadata.version ?? '')));
        details.add(extension);
        const tool = new Adw.ActionRow({title: 'Command-line tool'});
        const toolVersion = value('…');
        tool.add_suffix(toolVersion);
        details.add(tool);
        toolVersionOf(settings).then(
            version => toolVersion.set_label(version),
            e => toolVersion.set_label(e.message));
        const license = new Adw.ActionRow({title: 'License'});
        // A link label, not a LinkButton: the button's padding would push
        // the text off the right edge the other values line up on.
        license.add_suffix(new Gtk.Label({
            label: '<a href="https://www.gnu.org/licenses/old-licenses/gpl-2.0.html">GNU GPL 2.0 or later</a>',
            use_markup: true,
        }));
        details.add(license);
        const author = new Adw.ActionRow({title: 'Author'});
        author.add_suffix(value('Su Kang Yin'));
        details.add(author);
        page.add(details);

        page.add(new Adw.PreferencesGroup({
            description: 'Claude, Anthropic, Codex and OpenAI are trademarks of their owners. Token Sonar is not affiliated with or endorsed by Anthropic or OpenAI.',
        }));
        return page;
    }

    _profilesPage(settings, window) {
        const page = new Adw.PreferencesPage({title: 'Profiles', icon_name: 'system-users-symbolic'});

        const providers = new Adw.PreferencesGroup({
            title: 'Providers',
            description: 'Each gets its own top-bar item and popup; several sign-ins add a switch',
        });
        for (const [id, title] of PROVIDERS) {
            const row = new Adw.SwitchRow({title});
            // The last provider stays on: tokensonar reads an empty list as
            // every provider.
            const sync = () => {
                const current = settings.get_strv('providers');
                row.active = current.includes(id);
                row.sensitive = !(row.active && current.length === 1);
            };
            sync();
            settings.connect('changed::providers', sync);
            row.connect('notify::active', () => {
                const current = settings.get_strv('providers');
                if (row.active === current.includes(id))
                    return;
                const next = row.active
                    ? PROVIDERS.map(([p]) => p).filter(p => p === id || current.includes(p))
                    : current.filter(p => p !== id);
                settings.set_strv('providers', next);
            });
            providers.add(row);
        }
        page.add(providers);

        const group = new Adw.PreferencesGroup({
            title: 'Sign-ins',
            description: '~/.codex, ~/.claude, any CODEX_HOME / CLAUDE_CONFIG_DIR, an account connected below, or a usage file another tool keeps up to date',
        });
        // Its own row at the end, like "Reset Appearance…", so the
        // description keeps the full width.
        const detect = new Adw.ButtonRow({title: 'Detect Again'});
        detect.connect('activated', () => settings.set_strv('profiles', []));
        const syncDetect = () => {
            detect.sensitive = settings.get_strv('profiles').length > 0;
        };
        settings.connect('changed::profiles', syncDetect);
        syncDetect();
        page.add(group);

        const addRow = new Adw.EntryRow({title: 'Add: codex:~/.codex-work or claude:work=~/.claude-work', show_apply_button: true});
        const addFile = new Adw.ButtonRow({title: 'Add a Usage File…'});
        // A list of our own, so sign-in rows go in above "Add" and "Detect
        // Again" without taking out a row that may have the focus.
        const list = new Gtk.ListBox({selection_mode: Gtk.SelectionMode.NONE, css_classes: ['boxed-list']});
        list.append(addRow);
        list.append(addFile);
        list.append(detect);
        group.add(list);

        const connectGroup = new Adw.PreferencesGroup({title: 'Connect'});
        const connectRows = {};
        page.add(connectGroup);

        let rows = [];
        // `listed` is what the rows show: the explicit list, or the detected
        // sign-ins while the list is empty. Removing or adding turns it explicit.
        let listed = [];
        // What the tool said about each of `listed`, or null when it failed.
        let details = [];
        let generation = 0;
        let closed = false;
        // Whether `listed` holds every detected sign-in: false while a
        // rebuild waits for the tool, or after it failed.
        let detectedRead = false;
        // The list a change starts from: the explicit one as it is now, or
        // the detected sign-ins. Null, with a toast, while those are unknown:
        // a list of only the new entry would hide all the others.
        const current = () => {
            const explicit = settings.get_strv('profiles');
            if (explicit.length)
                return explicit;
            if (detectedRead)
                return listed;
            toast(window, 'The detected sign-ins are not read yet, so the list cannot change');
            return null;
        };
        // False when the list cannot change yet.
        const add = spec => {
            const list = current();
            if (!list)
                return false;
            if (!list.includes(spec))
                settings.set_strv('profiles', [...list, spec]);
            return true;
        };
        // The panel reloads on its own only when a setting changes.
        const signInsChanged = () => settings.set_int64('sign-ins-changed', GLib.get_real_time());
        const signOut = (spec, profile) => {
            const explicit = settings.get_strv('profiles');
            const last = explicit.length === 1 && explicit[0] === spec;
            const dialog = new Adw.AlertDialog({
                heading: `Sign out of ${PROVIDER_TITLES[profile.provider]} “${profile.name}”?`,
                body: 'Token Sonar forgets this sign-in. The account itself is not changed, and you can connect it again.' +
                    (last ? ' It is the last sign-in on the list, so the list goes back to the detected sign-ins.' : ''),
            });
            dialog.add_response('cancel', 'Cancel');
            dialog.add_response('sign-out', 'Sign Out');
            dialog.set_response_appearance('sign-out', Adw.ResponseAppearance.DESTRUCTIVE);
            dialog.set_close_response('cancel');
            dialog.connect('response', async (_d, response) => {
                if (response !== 'sign-out')
                    return;
                try {
                    await runTool(settings, ['logout', profile.provider, '--name', profile.name]);
                } catch (e) {
                    // Already gone (signed out elsewhere): only the row is left to drop.
                    if (GLib.file_test(profile.home, GLib.FileTest.EXISTS)) {
                        if (!closed)
                            toast(window, `Sign out failed: ${e.message}`);
                        return;
                    }
                }
                signInsChanged();
                if (!closed)
                    connectRows[profile.provider].forget(profile.name);
                // The settings outlive the window: drop the spec even after
                // it closed. That is best effort, since the prefs process
                // quits about two seconds after its window closes; a slower
                // logout leaves the spec listed, and the panel reports it.
                const now = settings.get_strv('profiles');
                const next = now.filter(s => s !== spec);
                if (next.length) {
                    if (next.length < now.length)
                        settings.set_strv('profiles', next);
                    else if (!closed)
                        rebuild();
                    if (closed)
                        Gio.Settings.sync();
                    return;
                }
                // Back to detection, where PROFILES in the settings file may
                // still name it.
                if (now.length)
                    settings.set_strv('profiles', []);
                if (closed) {
                    Gio.Settings.sync();
                    return;
                }
                rebuild().then(listedAll => {
                    if (listedAll && !closed && !settings.get_strv('profiles').length &&
                        details.some(p => p?.home === profile.home))
                        toast(window, 'Signed out, but PROFILES in the settings file still lists it');
                });
            });
            dialog.present(window);
        };
        const rowFor = (spec, profile, explicit) => {
            const home = GLib.get_home_dir();
            const tidy = path => path.startsWith(`${home}/`) ? `~${path.slice(home.length)}` : path;
            const row = new Adw.ActionRow({subtitle_selectable: true, use_markup: false});
            if (profile) {
                row.title = `${PROVIDER_TITLES[profile.provider]} · ${profile.name}`;
                if (profile.usage_file) {
                    row.subtitle = `Usage file: ${tidy(profile.usage_file)}`;
                } else if (profile.connected) {
                    const ends = dayOf(profile.sign_in_ends_at);
                    const ended = ends && Date.parse(profile.sign_in_ends_at) <= Date.now();
                    if (!ends)
                        row.subtitle = 'Connected';
                    else
                        row.subtitle = ended ? `Sign-in ended on ${ends}` : `Connected · ends ${ends}`;
                } else {
                    row.subtitle = tidy(profile.home);
                }
            } else {
                row.title = PROVIDER_TITLES[spec.replace(/:.*/, '')] ?? spec.replace(/:.*/, '');
                row.subtitle = spec.replace(/^[^:]*:/, '');
            }
            if (!explicit)
                row.title += ' (detected)';
            if (profile?.connected) {
                const again = new Gtk.Button({label: 'Connect Again', valign: Gtk.Align.CENTER});
                again.connect('clicked', () => {
                    if (connectRows[profile.provider].busy)
                        toast(window, `A ${PROVIDER_TITLES[profile.provider]} sign-in is already running`);
                    else
                        connectRows[profile.provider].start(profile.name);
                });
                row.add_suffix(again);
                const out = new Gtk.Button({
                    icon_name: 'system-log-out-symbolic',
                    tooltip_text: 'Sign Out',
                    valign: Gtk.Align.CENTER,
                    css_classes: ['flat'],
                });
                out.connect('clicked', () => signOut(spec, profile));
                row.add_suffix(out);
                return row;
            }
            const remove = new Gtk.Button({
                icon_name: 'user-trash-symbolic',
                tooltip_text: 'Remove',
                valign: Gtk.Align.CENTER,
                css_classes: ['flat'],
            });
            remove.connect('clicked', () => {
                const next = current()?.filter(s => s !== spec) ?? [];
                // An empty list means "detect", so the last one cannot go.
                if (next.length)
                    settings.set_strv('profiles', next);
            });
            remove.sensitive = listed.length > 1;
            row.add_suffix(remove);
            return row;
        };
        // Resolves true when it showed what the tool listed.
        const rebuild = async () => {
            // A later rebuild may start while this one waits for the tool.
            const mine = ++generation;
            detectedRead = false;
            const explicit = settings.get_strv('profiles');
            let status = null;
            let found = explicit;
            let known = explicit.map(() => null);
            let listedAll = false;
            if (explicit.length)
                listed = explicit;
            detect.sensitive = explicit.length > 0;
            try {
                const profiles = await listProfiles(settings, explicit);
                if (explicit.length && profiles.length !== explicit.length)
                    throw new Error(`tokensonar listed ${profiles.length} sign-ins for ${explicit.length}`);
                if (profiles.some(p => typeof p.spec !== 'string'))
                    throw new Error('this tokensonar is too old for these settings; update it');
                known = profiles;
                if (!explicit.length)
                    found = profiles.map(p => p.spec);
                listedAll = true;
            } catch (e) {
                // A tool from before `profiles` took --profile.
                const message = /only applies to the usage command|unknown command/.test(e.message)
                    ? 'this tokensonar is too old for these settings; update it'
                    : e.message;
                status = explicit.length
                    ? `Cannot read these sign-ins: ${message}`
                    : `Detection failed: ${message}`;
            }
            if (!found.length && !status)
                status = 'No sign-in found. Connect an account below, or run `codex login` or `claude`.';
            if (closed || mine !== generation)
                return false;
            listed = found;
            details = known;
            detectedRead = listedAll;
            rows.forEach(row => list.remove(row));
            rows = listed.map((spec, i) => rowFor(spec, details[i], explicit.length > 0));
            if (status)
                rows.push(new Adw.ActionRow({title: status, title_selectable: true, use_markup: false}));
            rows.forEach((row, index) => list.insert(row, index));
            return listedAll;
        };

        for (const [provider] of PROVIDERS) {
            connectRows[provider] = new ConnectRow(settings, window, provider, done => {
                signInsChanged();
                if (closed)
                    return;
                // The account was connected to be shown.
                const providers = settings.get_strv('providers');
                if (!providers.includes(provider)) {
                    settings.set_strv('providers', PROVIDERS.map(([p]) => p)
                        .filter(p => p === provider || providers.includes(p)));
                }
                const shown = details.some(p => p?.home === done.home) || settings.get_strv('profiles').includes(done.spec);
                if (settings.get_strv('profiles').length && !shown) {
                    add(done.spec);
                    return;
                }
                rebuild().then(listedAll => {
                    if (listedAll && !closed && !settings.get_strv('profiles').length &&
                        !details.some(p => p?.home === done.home))
                        toast(window, 'Connected, but PROFILES in the settings file leaves it out');
                });
            });
            connectGroup.add(connectRows[provider].row);
        }
        window.connect('close-request', () => {
            // Like an account to follow, a valid entry still in "Add" is added.
            const spec = addRow.text.trim();
            if (validSpec(spec))
                add(spec);
            closed = true;
            Object.values(connectRows).forEach(row => row.dispose());
            return false;
        });

        addRow.connect('apply', () => {
            const spec = addRow.text.trim();
            if (!validSpec(spec)) {
                addRow.add_css_class('error');
                return;
            }
            addRow.remove_css_class('error');
            if (add(spec))
                addRow.text = '';
        });
        addFile.connect('activated', async () => {
            // Refused now rather than after the file and provider are picked.
            if (!current())
                return;
            const filter = new Gtk.FileFilter({name: 'JSON'});
            filter.add_pattern('*.json');
            const filters = new Gio.ListStore({item_type: Gtk.FileFilter});
            filters.append(filter);
            const chooser = new Gtk.FileDialog({title: 'Add a Usage File', filters, modal: true});
            const file = await new Promise(resolve => chooser.open(window, null, (d, result) => {
                try {
                    resolve(d.open_finish(result));
                } catch {
                    resolve(null);
                }
            }));
            const path = file?.get_path();
            if (closed || !path)
                return;
            const provider = await askProvider(window, path);
            if (closed || !provider)
                return;
            const stem = GLib.path_get_basename(path).replace(/\.json$/i, '');
            const name = stem.replace(/[=\s]+/g, '-').replace(/^-+|-+$/g, '') || 'usage';
            add(`${provider}:${name}=file:${path}`);
        });
        settings.connect('changed::profiles', rebuild);
        settings.connect('changed::providers', () => {
            if (!settings.get_strv('profiles').length)
                rebuild();
        });
        rebuild();

        const keys = new Adw.PreferencesGroup({title: 'Shortcut'});
        keys.add(shortcutRow(settings, window));
        page.add(keys);
        return page;
    }

    _generalPage(settings, closing) {
        const page = new Adw.PreferencesPage({title: 'General', icon_name: 'preferences-system-symbolic'});

        const elements = new Adw.PreferencesGroup({title: 'Panel elements'});
        elements.add(switchRow(settings, 'show-icon', 'Codex / Claude icon',
            'Shown before the gauge; always on when both are in the top bar'));
        elements.add(choiceRow(settings, 'gauge-style', 'Usage gauge',
            [['ring', 'Circle'], ['bar', 'Bar'], ['none', 'None']]));
        elements.add(switchRow(settings, 'show-percentage', 'Usage percentage'));
        const signRow = switchRow(settings, 'show-percent-sign', 'Show the % sign');
        elements.add(signRow);
        elements.add(switchRow(settings, 'percent-in-gauge', 'Percentage inside the gauge',
            'Drawn over the circle or bar instead of beside it; bigger, without the % sign'));
        // Inside the gauge the sign is never drawn; with no gauge the
        // number stays beside it.
        const syncSign = () => {
            signRow.sensitive = !(settings.get_boolean('percent-in-gauge') &&
                settings.get_string('gauge-style') !== 'none');
        };
        settings.connect('changed::percent-in-gauge', syncSign);
        settings.connect('changed::gauge-style', syncSign);
        syncSign();
        elements.add(switchRow(settings, 'show-window-tags', 'Window tags',
            '5h, W or $ before each gauge, for the window it shows'));
        elements.add(switchRow(settings, 'show-pace-dot', 'Pace dot',
            'Appears when the current pace heads for a worse color than the gauge: amber or red'));
        elements.add(switchRow(settings, 'show-reset', 'Time until reset'));
        elements.add(switchRow(settings, 'show-plan', 'Plan', 'The plan name, as in the popup badge'));
        elements.add(switchRow(settings, 'show-usage-left', 'Show usage left',
            'Numbers show what is left; bars still fill with what is used'));
        page.add(elements);

        const windows = new Adw.PreferencesGroup({title: 'Panel reflects'});
        windows.add(choiceRow(settings, 'panel-windows', 'Usage windows', [
            ['headline', 'Most used'],
            ['all', 'All, side by side'],
            ['short', '5-hour'],
            ['long', 'Weekly'],
        ], 'Falls back to the most used; with all, windows that reset together share one countdown'));
        page.add(windows);

        const position = new Adw.PreferencesGroup({title: 'Panel position'});
        position.add(choiceRow(settings, 'panel-box', 'Top bar section',
            [['left', 'Left'], ['center', 'Center'], ['right', 'Right']]));
        position.add(spinRow(settings, 'panel-index', 'Position in section', 0, 20, 1, '0 is the first item'));
        position.add(spinRow(settings, 'panel-gauge-size', 'Gauge size', 10, 32, 1, 'Pixels'));
        page.add(position);

        const data = new Adw.PreferencesGroup({
            title: 'Data',
            description: 'The extension runs `tokensonar usage --json` and draws what it returns.',
        });
        data.add(spinRow(settings, 'refresh-interval', 'Refresh interval', 60, 3600, 30, 'Seconds between updates'));
        data.add(entryRow(settings, 'binary-path', 'tokensonar path (empty: search PATH, ~/.cargo/bin, ~/.local/bin)', closing));
        page.add(data);

        return page;
    }

    _appearancePage(settings, window) {
        const page = new Adw.PreferencesPage({title: 'Appearance', icon_name: 'preferences-desktop-appearance-symbolic'});

        const colors = new Adw.PreferencesGroup({
            title: 'Usage colors',
            description: 'Bars: usage now. Pace dot and caption: usage expected at reset',
        });
        for (const [key, title, subtitle] of COLOR_KEYS)
            colors.add(colorRow(settings, key, title, subtitle));
        page.add(colors);

        const icons = new Adw.PreferencesGroup({title: 'Icons'});
        icons.add(choiceRow(settings, 'icon-style', 'Codex / Claude icons',
            [['color', 'Color'], ['mono', 'Black and white']],
            'Black and white follows the top bar text color'));
        page.add(icons);

        const popup = new Adw.PreferencesGroup({title: 'Popup'});
        popup.add(switchRow(settings, 'show-account', 'Account name',
            'Who is signed in, under the title; turn off when sharing the screen'));
        popup.add(switchRow(settings, 'show-pace-marker', 'Pace marker',
            'A line on each meter at the usage an even rate would give by now'));
        popup.add(switchRow(settings, 'show-usage-page-button', 'Usage page button',
            'Opens the Codex or Claude usage page in the browser'));
        popup.add(spinRow(settings, 'popup-width', 'Popup width', 280, 560, 10, 'Pixels'));
        page.add(popup);

        const posts = new Adw.PreferencesGroup({
            title: 'Latest reset post',
            description: 'Newest reset news from the accounts you follow, at the end of the popup',
        });
        for (const [id, title] of PROVIDERS) {
            const row = new Adw.SwitchRow({title: `In the ${title} popup`});
            const sync = () => {
                row.active = settings.get_strv('reset-post-providers').includes(id);
            };
            sync();
            settings.connect('changed::reset-post-providers', sync);
            row.connect('notify::active', () => {
                const current = settings.get_strv('reset-post-providers');
                if (row.active !== current.includes(id))
                    settings.set_strv('reset-post-providers', row.active ? [...current, id] : current.filter(p => p !== id));
            });
            posts.add(row);
        }
        page.add(posts);

        // Everything on this page, as its own row at the end rather than a
        // button squeezed into the first group's header.
        const keys = COLOR_KEYS.map(([key]) => key).concat(['icon-style', 'show-account', 'show-pace-marker', 'show-usage-page-button', 'popup-width', 'reset-post-providers']);
        const reset = new Adw.ButtonRow({title: 'Reset Appearance…'});
        reset.add_css_class('destructive-action');
        const syncReset = () => {
            reset.sensitive = keys.some(key => settings.get_user_value(key) !== null);
        };
        keys.forEach(key => settings.connect(`changed::${key}`, syncReset));
        syncReset();
        reset.connect('activated', () => {
            const dialog = new Adw.AlertDialog({
                heading: 'Reset appearance?',
                body: 'Colors, icons, the account name, the pace marker, the usage page button, the popup width and the reset posts go back to their defaults.',
            });
            dialog.add_response('cancel', 'Cancel');
            dialog.add_response('reset', 'Reset');
            dialog.set_response_appearance('reset', Adw.ResponseAppearance.DESTRUCTIVE);
            dialog.connect('response', (_d, response) => {
                if (response === 'reset')
                    keys.forEach(key => settings.reset(key));
            });
            dialog.present(window);
        });
        const resetGroup = new Adw.PreferencesGroup();
        resetGroup.add(reset);
        page.add(resetGroup);

        return page;
    }
}
