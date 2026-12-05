// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

import Adw from 'gi://Adw';
import Gdk from 'gi://Gdk';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk';

import {ExtensionPreferences} from 'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';

import {alertsPage} from './alertsPage.js';
import {configPath, findBinary} from './shared.js';

const COLOR_KEYS = [
    ['color-ok', 'Normal', 'Under 70% used; a pace that stays under 80% by reset'],
    ['color-warn', 'Warning', '70% used; the pace dot: on track for 80%, or to run out just before reset'],
    ['color-crit', 'Critical', '90% used or limit reached; the pace dot: runs out with a long wait for the reset'],
    ['color-track', 'Track', 'The unfilled part of gauges and meters'],
];

const PROVIDERS = [['codex', 'Codex'], ['claude', 'Claude']];

// The sign-ins `tokensonar profiles --json` finds, as [{provider, name, home}].
function detectProfiles(settings) {
    const binary = findBinary(settings.get_string('binary-path'));
    if (!binary)
        return Promise.reject(new Error('tokensonar not found'));
    const argv = [binary, 'profiles', '--json', '--env-file', configPath(settings)];
    for (const provider of settings.get_strv('providers'))
        argv.push('--provider', provider);
    return new Promise((resolve, reject) => {
        const proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
        proc.communicate_utf8_async(null, null, (p, result) => {
            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(result);
                if (!p.get_successful())
                    throw new Error(stderr.trim().split('\n').pop() || 'tokensonar failed');
                resolve(JSON.parse(stdout));
            } catch (e) {
                reject(e);
            }
        });
    });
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

function specOf(profile) {
    const base = profile.home.split('/').pop().replace(/^\./, '');
    return base === profile.name
        ? `${profile.provider}:${profile.home}`
        : `${profile.provider}:${profile.name}=${profile.home}`;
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
            description: '~/.codex, ~/.claude, or any CODEX_HOME / CLAUDE_CONFIG_DIR',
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
        // A list of our own, so sign-in rows go in above "Add" and "Detect
        // Again" without taking out a row that may have the focus.
        const list = new Gtk.ListBox({selection_mode: Gtk.SelectionMode.NONE, css_classes: ['boxed-list']});
        list.append(addRow);
        list.append(detect);
        group.add(list);
        let rows = [];
        // `listed` is what the rows show: the explicit list, or the detected
        // sign-ins while the list is empty. Removing or adding turns it explicit.
        let listed = [];
        let generation = 0;
        const rebuild = async () => {
            // A later rebuild may start while this one waits for detection.
            const mine = ++generation;
            const explicit = settings.get_strv('profiles');
            let status = null;
            let found;
            if (explicit.length) {
                found = explicit;
                detect.sensitive = true;
            } else {
                detect.sensitive = false;
                try {
                    found = (await detectProfiles(settings)).map(specOf);
                } catch (e) {
                    found = [];
                    status = `Detection failed: ${e.message}`;
                }
                if (!found.length && !status)
                    status = 'No sign-in found. Run `codex login` or `claude` first.';
            }
            if (mine !== generation)
                return;
            listed = found;
            rows.forEach(row => list.remove(row));
            rows = [];
            for (const spec of listed) {
                const row = new Adw.ActionRow({
                    title: spec.replace(/:.*/, ''),
                    subtitle: spec.replace(/^[^:]*:/, ''),
                    subtitle_selectable: true,
                });
                if (!explicit.length)
                    row.title += ' (detected)';
                const remove = new Gtk.Button({
                    icon_name: 'user-trash-symbolic',
                    tooltip_text: 'Remove',
                    valign: Gtk.Align.CENTER,
                    css_classes: ['flat'],
                });
                remove.connect('clicked', () => {
                    const next = listed.filter(s => s !== spec);
                    // An empty list means "detect", so the last one cannot go.
                    if (next.length)
                        settings.set_strv('profiles', next);
                });
                remove.sensitive = listed.length > 1;
                row.add_suffix(remove);
                rows.push(row);
            }
            if (status)
                rows.push(new Adw.ActionRow({title: status}));
            rows.forEach((row, index) => list.insert(row, index));
        };
        addRow.connect('apply', () => {
            const spec = addRow.text.trim();
            if (!validSpec(spec)) {
                addRow.add_css_class('error');
                return;
            }
            addRow.remove_css_class('error');
            addRow.text = '';
            if (!listed.includes(spec))
                settings.set_strv('profiles', [...listed, spec]);
        });
        window.connect('close-request', () => {
            // Like an account to follow, a valid entry still in "Add" is added.
            const spec = addRow.text.trim();
            if (validSpec(spec) && !listed.includes(spec))
                settings.set_strv('profiles', [...listed, spec]);
            return false;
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
        ], 'Falls back to the most used; with all, countdowns stay in the popup'));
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
        const keys = COLOR_KEYS.map(([key]) => key).concat(['icon-style', 'show-account', 'show-pace-marker', 'popup-width', 'reset-post-providers']);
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
                body: 'Colors, icons, the account name, the pace marker, the popup width and the reset posts go back to their defaults.',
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
