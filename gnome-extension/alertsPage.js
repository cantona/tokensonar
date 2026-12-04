// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

// The Alerts page of the Settings window: which X accounts the watcher
// follows, where it mails a reset post, and the systemd timer that runs it.
// Everything except the timer lives in the tool's settings file, so the
// command line and this page always agree.

import Adw from 'gi://Adw';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk';

import {
    WATCH_PROVIDERS, configPath, findBinary, parseWatchItem, readEnv, toolError, watchItems, writeEnv,
} from './shared.js';

const UNIT = 'tokensonar-watch';
const DEFAULT_INTERVAL_SECONDS = 1800;
const STATUS_SECONDS = 5;

function run(argv) {
    return new Promise((resolve, reject) => {
        let proc;
        try {
            proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
        } catch (e) {
            reject(e);
            return;
        }
        proc.communicate_utf8_async(null, null, (p, result) => {
            try {
                const [, stdout, stderr] = p.communicate_utf8_finish(result);
                resolve({ok: p.get_successful(), stdout: stdout ?? '', stderr: stderr ?? ''});
            } catch (e) {
                reject(e);
            }
        });
    });
}

async function systemctl(...args) {
    const result = await run(['systemctl', '--user', ...args]);
    if (!result.ok)
        throw new Error(result.stderr.trim() || `systemctl ${args.join(' ')} failed`);
    return result.stdout;
}

// One ExecStart word: systemd expands % and $, and splits on spaces.
function systemdWord(word) {
    // A newline would end ExecStart= and start a directive of its own.
    if (/[\x00-\x1f\x7f]/.test(word))
        throw new Error(`a path in the service cannot hold control characters: ${JSON.stringify(word)}`);
    const escaped = word.replace(/%/g, '%%').replace(/\$/g, '$$$$');
    return /[\s"'\\;]/.test(escaped) ? `"${escaped.replace(/[\\"]/g, '\\$&')}"` : escaped;
}

// The service and timer the switch installs, by file name.
export function unitFiles(binary, envFile, seconds) {
    const exec = [binary, 'watch', '--once', '--env-file', envFile].map(systemdWord).join(' ');
    const note = '# Written by the Token Sonar settings; changes here are overwritten.\n';
    return {
        [`${UNIT}.service`]: `${note}[Unit]\nDescription=Check X for Codex and Claude reset posts and email them\n` +
            `After=network-online.target\n\n[Service]\nType=oneshot\nExecStart=${exec}\n`,
        [`${UNIT}.timer`]: `${note}[Unit]\nDescription=Run tokensonar watch every ${Math.round(seconds / 60)} min\n\n` +
            `[Timer]\nOnBootSec=2min\nOnUnitActiveSec=${seconds}s\n\n[Install]\nWantedBy=timers.target\n`,
    };
}

function clockTime(usec) {
    const time = GLib.DateTime.new_from_unix_local(Math.floor(usec / 1e6));
    const today = GLib.DateTime.new_now_local().format('%F') === time.format('%F');
    return time.format(today ? '%H:%M' : '%m-%d %H:%M');
}

// `systemctl show` of several units: blocks of KEY=VALUE, keyed by Id.
function parseShow(text) {
    const units = {};
    for (const block of text.trim().split(/\n\s*\n/)) {
        const props = Object.fromEntries(block.split('\n').map(line => {
            const i = line.indexOf('=');
            return [line.slice(0, i), line.slice(i + 1)];
        }));
        if (props.Id)
            units[props.Id] = props;
    }
    return units;
}

export function alertsPage(settings, window, {switchRow, entryRow, closing}) {
    const page = new Adw.PreferencesPage({title: 'Alerts', icon_name: 'preferences-system-notifications-symbolic'});
    let values = new Map();
    let syncing = false;
    const syncs = [];

    const toast = title => window.add_toast(new Adw.Toast({title, timeout: 4}));
    const fail = (heading, error) => {
        const dialog = new Adw.AlertDialog({heading, body: error.message ?? String(error)});
        dialog.add_response('close', 'Close');
        dialog.present(window);
        return dialog;
    };
    const load = () => {
        try {
            values = readEnv(configPath(settings));
        } catch (e) {
            values = new Map();
            fail('Cannot read the settings file', e);
        }
        syncing = true;
        try {
            syncs.forEach(sync => sync());
        } finally {
            syncing = false;
        }
    };
    // The error dialogs of saves that failed while the window closes.
    let closeFailures = null;
    const save = changes => {
        try {
            writeEnv(configPath(settings), changes);
        } catch (e) {
            const dialog = fail('Cannot save the settings file', e);
            closeFailures?.push(dialog);
        }
        load();
    };
    // The tool names settings by their file keys; say which field to fill
    // instead, and mark it.
    const explain = error => {
        const missing = /^missing configuration: (.+)$/.exec(error.message);
        if (missing) {
            const keys = missing[1].split(', ');
            keys.forEach(key => fields[key]?.row.add_css_class('error'));
            const steps = keys.map(key => key === 'WATCH'
                ? 'add an account under Accounts to follow'
                : `fill in ${fields[key]?.label ?? key}`);
            const text = `${steps.join(' and ')} first`;
            return new Error(text[0].toUpperCase() + text.slice(1));
        }
        const address = /^invalid email address "(.*)"/.exec(error.message);
        return address ? new Error(`Not an email address: ${address[1]}`) : error;
    };
    const tool = async (...args) => {
        const binary = findBinary(settings.get_string('binary-path'));
        if (!binary)
            throw new Error('tokensonar not found in PATH, ~/.cargo/bin or ~/.local/bin');
        const result = await run([binary, ...args, '--env-file', configPath(settings)]);
        if (!result.ok)
            throw new Error(toolError(result.stderr));
        return result.stderr;
    };

    // Each entry row keeps what was typed until it is saved: on Enter or
    // the apply button, on leaving the row, before a test or check runs, and
    // when the window closes. `pending()` gives {change} or {problem}.
    const fields = {};
    const pendings = [];
    const markProblem = (row, problem) => {
        row.add_css_class('error');
        toast(problem);
    };
    // Saving reloads every row, which can move focus and fire another
    // commit from inside this one.
    let committing = false;
    const commit = (...list) => {
        if (committing)
            return true;
        committing = true;
        try {
            return commitNow(list);
        } finally {
            committing = false;
        }
    };
    const commitNow = list => {
        const changes = {};
        const after = [];
        for (const pending of list) {
            const result = pending();
            if (result.problem) {
                markProblem(result.row, result.problem);
                return false;
            }
            Object.assign(changes, result.change ?? {});
            if (result.done)
                after.push(result.done);
        }
        if (Object.keys(changes).length)
            save(changes);
        after.forEach(done => done());
        return true;
    };
    const commitAll = () => commit(...pendings);
    // Once the window closes nothing can be corrected, so a field that is
    // not valid no longer holds back the others.
    const commitValid = () => commit(...pendings.filter(pending => !pending().problem));
    // A row saved without its apply button (on leaving it, or before a
    // test) would keep showing the button; turning it off and on hides it.
    const settle = row => {
        row.show_apply_button = false;
        row.show_apply_button = true;
    };
    // A leave fired while the closed window is torn down would call into
    // JS during garbage collection; the save on close covers it instead.
    const leaving = [];
    const onLeave = (row, callback) => {
        const focus = new Gtk.EventControllerFocus();
        focus.connect('leave', callback);
        row.add_controller(focus);
        leaving.push(() => row.remove_controller(focus));
    };

    // A row over one key of the file; an empty entry removes the key, so
    // the tool's default applies.
    const fileEntry = (key, title, {label = title, password = false, check = null} = {}) => {
        const Row = password ? Adw.PasswordEntryRow : Adw.EntryRow;
        const row = new Row({title, show_apply_button: true});
        fields[key] = {row, label};
        syncs.push(() => {
            const value = values.get(key) ?? '';
            if (row.text !== value)
                row.text = value;
            row.remove_css_class('error');
        });
        const pending = () => {
            const value = password ? row.text : row.text.trim();
            if (value === (values.get(key) ?? ''))
                return {};
            const problem = value && check ? check(value) : null;
            return problem ? {row, problem} : {change: {[key]: value || null}, done: () => settle(row)};
        };
        pendings.push(pending);
        row.connect('apply', () => commit(pending));
        onLeave(row, () => commit(pending));
        return row;
    };

    // ----- accounts to follow -----
    const follow = new Adw.PreferencesGroup({
        title: 'Accounts to follow',
        description: 'Posts from these X accounts are checked for limit resets',
    });
    const addRow = new Adw.EntryRow({title: 'Follow an X account (@name or x.com link)', show_apply_button: true});
    const product = new Gtk.DropDown({
        model: Gtk.StringList.new(Object.values(WATCH_PROVIDERS)),
        valign: Gtk.Align.CENTER,
        tooltip_text: 'Which product’s resets this account posts about',
    });
    addRow.add_suffix(product);
    const tokenRow = fileEntry('X_BEARER_TOKEN', 'X API token (from developer.x.com)', {label: 'X API token', password: true});
    fields.WATCH = {row: addRow, label: 'Accounts to follow'};
    // A list of our own, so the account rows can go in above the entry rows
    // without taking out a row that may have the focus.
    const followList = new Gtk.ListBox({selection_mode: Gtk.SelectionMode.NONE, css_classes: ['boxed-list']});
    followList.append(addRow);
    followList.append(tokenRow);
    follow.add(followList);
    let watchRows = [];
    let shownWatch = null;
    syncs.push(() => {
        const {isDefault, items} = watchItems(values);
        addRow.remove_css_class('error');
        const shown = `${isDefault}|${items.join(',')}`;
        if (shown === shownWatch)
            return;
        shownWatch = shown;
        watchRows.forEach(row => followList.remove(row));
        watchRows = items.map((item, index) => {
            const target = parseWatchItem(item);
            const row = target.error
                ? new Adw.ActionRow({title: item, subtitle: `Fix or remove; the watcher stops until then: ${target.error}`})
                : new Adw.ActionRow({
                    title: `@${target.username}`,
                    subtitle: `${WATCH_PROVIDERS[target.provider]} news${isDefault ? ' · default' : ''}`,
                });
            if (target.error)
                row.add_css_class('error');
            const remove = new Gtk.Button({
                icon_name: 'user-trash-symbolic',
                tooltip_text: 'Stop following',
                valign: Gtk.Align.CENTER,
                css_classes: ['flat'],
            });
            remove.connect('clicked', () => save({WATCH: items.filter((_, i) => i !== index).join(',')}));
            row.add_suffix(remove);
            return row;
        });
        if (!items.length)
            watchRows.push(new Adw.ActionRow({title: 'No account followed; the watcher has nothing to read'}));
        watchRows.forEach((row, index) => followList.insert(row, index));
    });
    const pendingFollow = () => {
        const text = addRow.text.trim();
        if (!text)
            return {};
        const link = /^(?:https?:\/\/)?(?:www\.|mobile\.)?(?:x|twitter)\.com\/@?([^/?#\s]+)/i.exec(text);
        const username = (link ? link[1] : text).replace(/^@+/, '');
        if (!/^[A-Za-z0-9_]+$/.test(username))
            return {row: addRow, problem: `"${text}": X usernames use only letters, numbers and _`};
        const provider = Object.keys(WATCH_PROVIDERS)[product.selected];
        const key = `${provider}:${username}`;
        const {items} = watchItems(values);
        if (items.some(item => item.toLowerCase().replace(':@', ':') === key.toLowerCase())) {
            return {done: () => {
                addRow.text = '';
                settle(addRow);
                toast(`Already following @${username} for ${WATCH_PROVIDERS[provider]}`);
            }};
        }
        return {change: {WATCH: [...items, key].join(',')}, done: () => {
            addRow.text = '';
            settle(addRow);
        }};
    };
    pendings.push(pendingFollow);
    addRow.connect('apply', () => commit(pendingFollow));
    page.add(follow);

    // ----- email -----
    const email = new Adw.PreferencesGroup({title: 'Email'});
    // Off, the watcher still reads and records posts, for the popup and the
    // desktop notification. On is the tool's default, so it is not written.
    // As the tool reads them: empty is the default, anything unknown fails
    // there and shows the default here.
    const truthy = (key, fallback) => {
        const raw = (values.get(key) ?? '').trim().toLowerCase();
        if (['1', 'true', 'yes', 'on'].includes(raw))
            return true;
        if (['0', 'false', 'no', 'off'].includes(raw))
            return false;
        return fallback;
    };
    const mailOn = new Adw.SwitchRow({title: 'Email new reset posts'});
    mailOn.connect('notify::active', () => {
        const wanted = mailOn.active;
        if (syncing || wanted === truthy('MAIL_ENABLED', true))
            return;
        // A click on the switch moves no focus, so a field typed in but not
        // left yet is saved first; the reload after this save would put the
        // file's value back over it.
        if (!commitAll()) {
            mailOn.active = truthy('MAIL_ENABLED', true);
            return;
        }
        save({MAIL_ENABLED: wanted ? null : 'false'});
    });
    email.add(mailOn);
    const checkAddresses = list => {
        const bad = list.split(',').map(a => a.trim()).filter(Boolean)
            .find(a => !/^(?:[^<>@]*<[^@\s<>]+@[^@\s<>]+>|[^@\s<>]+@[^@\s<>]+)$/.test(a));
        return bad === undefined ? null : `Not an email address: ${bad}`;
    };
    const mailTo = fileEntry('MAIL_TO', 'Send to (several: comma-separated)', {label: 'Send to', check: checkAddresses});
    email.add(mailTo);

    const isSmtp = () => (values.get('MAIL_TRANSPORT') ?? '').trim().toLowerCase() === 'smtp';
    const transport = new Adw.ComboRow({
        title: 'Send with',
        model: Gtk.StringList.new(['Local mail (sendmail)', 'SMTP server']),
    });
    transport.connect('notify::selected', () => {
        if (!syncing && (transport.selected === 1) !== isSmtp())
            save({MAIL_TRANSPORT: transport.selected === 1 ? 'smtp' : 'sendmail'});
    });
    email.add(transport);

    const sendmail = fileEntry('SENDMAIL_COMMAND', 'sendmail command (empty: /usr/sbin/sendmail)', {label: 'sendmail command'});
    const host = fileEntry('SMTP_HOST', 'SMTP server');
    const port = Adw.SpinRow.new_with_range(1, 65535, 1);
    port.title = 'Port';
    const portId = port.connect('notify::value', () => {
        if (!syncing && String(port.value) !== (values.get('SMTP_PORT') ?? '465'))
            save({SMTP_PORT: String(port.value)});
    });
    // The tool's SMTP_USE_SSL (default on) and SMTP_STARTTLS, as one choice.
    const security = new Adw.ComboRow({
        title: 'Security',
        model: Gtk.StringList.new(['SSL/TLS', 'STARTTLS', 'None']),
    });
    security.connect('notify::selected', () => {
        if (!syncing)
            save({SMTP_USE_SSL: String(security.selected === 0), SMTP_STARTTLS: String(security.selected === 1)});
    });
    const user = fileEntry('SMTP_USERNAME', 'Username');
    const password = fileEntry('SMTP_PASSWORD', 'Password', {password: true});
    const from = fileEntry('MAIL_FROM', 'From', {check: checkAddresses});
    for (const row of [sendmail, host, port, security, user, password, from])
        email.add(row);
    syncs.push(() => {
        const on = truthy('MAIL_ENABLED', true);
        const smtp = isSmtp();
        mailOn.active = on;
        for (const row of [mailTo, transport, from])
            row.visible = on;
        transport.selected = smtp ? 1 : 0;
        sendmail.visible = on && !smtp;
        for (const row of [host, port, security, user, password])
            row.visible = on && smtp;
        port.value = Number(values.get('SMTP_PORT') ?? 465) || 465;
        security.selected = truthy('SMTP_USE_SSL', true) ? 0 : truthy('SMTP_STARTTLS', false) ? 1 : 2;
        from.title = smtp ? 'From (empty: the username)' : 'From (empty: tokensonar@localhost)';
    });

    const testMail = new Adw.ButtonRow({title: 'Send Test Email'});
    testMail.connect('activated', async () => {
        if (!commitAll())
            return;
        testMail.sensitive = false;
        try {
            await tool('watch', '--test-email');
            toast(`Test email sent to ${values.get('MAIL_TO')}`);
        } catch (e) {
            fail('Test email not sent', explain(e));
        } finally {
            testMail.sensitive = true;
        }
    });
    email.add(testMail);
    syncs.push(() => {
        testMail.visible = truthy('MAIL_ENABLED', true);
    });
    page.add(email);

    // ----- background check -----
    const background = new Adw.PreferencesGroup({title: 'Background check'});
    const timerRow = new Adw.SwitchRow({title: 'Check in the background'});
    const failedRow = new Adw.ActionRow({title: 'Last check failed', visible: false, subtitle_selectable: true});
    failedRow.add_css_class('error');
    const interval = Adw.SpinRow.new_with_range(1, 120, 1);
    interval.title = 'Check every';
    interval.subtitle = 'Minutes; each check reads every followed account';
    const intervalSeconds = () => Number(values.get('POLL_INTERVAL_SECONDS') ?? DEFAULT_INTERVAL_SECONDS) || DEFAULT_INTERVAL_SECONDS;
    // Every save reloads the file; a change still waiting to be saved
    // (intervalId) keeps what the user set.
    let intervalId = 0;
    syncs.push(() => {
        if (!intervalId)
            interval.value = Math.max(1, Math.round(intervalSeconds() / 60));
    });

    let timerOn = false;
    // A check of our own, or one the timer started; "Check Now" waits for both.
    let checking = false;
    let timerRunning = false;
    let syncingTimer = false;
    const installUnits = async () => {
        const binary = findBinary(settings.get_string('binary-path'));
        if (!binary)
            throw new Error('tokensonar not found in PATH, ~/.cargo/bin or ~/.local/bin');
        const files = unitFiles(binary, configPath(settings), intervalSeconds());
        const dir = GLib.build_filenamev([GLib.get_user_config_dir(), 'systemd', 'user']);
        GLib.mkdir_with_parents(dir, 0o755);
        for (const [name, text] of Object.entries(files))
            GLib.file_set_contents(GLib.build_filenamev([dir, name]), text);
        await systemctl('daemon-reload');
    };

    const refreshStatus = async () => {
        let units, timers;
        try {
            units = parseShow(await systemctl('show', `${UNIT}.timer`, `${UNIT}.service`,
                '-p', 'Id,UnitFileState,ActiveState,Result,InvocationID'));
            timers = JSON.parse(await systemctl('list-timers', '--all', '-o', 'json', `${UNIT}.timer`));
        } catch (e) {
            timerRow.subtitle = `systemd user session unavailable: ${e.message}`;
            return;
        }
        const timer = units[`${UNIT}.timer`] ?? {};
        const service = units[`${UNIT}.service`] ?? {};
        timerRunning = service.ActiveState === 'activating';
        checkNow.sensitive = !checking && !timerRunning;
        timerOn = timer.UnitFileState === 'enabled' && timer.ActiveState === 'active';
        syncingTimer = true;
        timerRow.active = timerOn;
        syncingTimer = false;
        const {next, last} = timers[0] ?? {};
        if (!timerOn) {
            timerRow.subtitle = 'Runs `tokensonar watch` on a systemd user timer';
        } else if (service.ActiveState === 'activating') {
            timerRow.subtitle = 'Checking now…';
        } else {
            timerRow.subtitle = [last ? `Last check ${clockTime(last)}` : 'Not checked yet',
                next ? `next ${clockTime(next)}` : null].filter(Boolean).join(' · ');
        }
        const failed = timerOn && service.Result && service.Result !== 'success' && service.ActiveState !== 'activating';
        failedRow.visible = Boolean(failed);
        if (failed) {
            const log = await run(['journalctl', '--user', '--no-pager', '-o', 'cat',
                `_SYSTEMD_USER_UNIT=${UNIT}.service`, `_SYSTEMD_INVOCATION_ID=${service.InvocationID}`]).catch(() => null);
            failedRow.subtitle = log?.stdout.trim()
                ? toolError(log.stdout)
                : `See journalctl --user -u ${UNIT}.service`;
        }
    };
    timerRow.connect('notify::active', async () => {
        if (syncingTimer || timerRow.active === timerOn)
            return;
        try {
            if (timerRow.active) {
                await installUnits();
                await systemctl('enable', '--now', `${UNIT}.timer`);
            } else {
                await systemctl('disable', '--now', `${UNIT}.timer`);
            }
        } catch (e) {
            fail(timerRow.active ? 'Cannot start the background check' : 'Cannot stop the background check', e);
        }
        refreshStatus();
    });

    // The spin button changes in steps; wait for it to settle before
    // rewriting the timer.
    const saveInterval = () => {
        const seconds = interval.value * 60;
        intervalId = 0;
        save({POLL_INTERVAL_SECONDS: String(seconds)});
        if (timerOn) {
            installUnits()
                .then(() => systemctl('restart', `${UNIT}.timer`))
                .catch(e => fail('Cannot update the background check', e))
                .finally(refreshStatus);
        }
    };
    const intervalValueId = interval.connect('notify::value', () => {
        if (syncing || interval.value * 60 === intervalSeconds())
            return;
        if (intervalId)
            GLib.source_remove(intervalId);
        intervalId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 800, () => {
            saveInterval();
            return GLib.SOURCE_REMOVE;
        });
    });

    const checkNow = new Adw.ButtonRow({title: 'Check Now'});
    checkNow.connect('activated', async () => {
        if (!commitAll())
            return;
        checking = true;
        checkNow.sensitive = false;
        try {
            const log = await tool('watch', '--once');
            const done = /round done: read (\d+), matched (\d+)/.exec(log);
            toast(done ? `Read ${done[1]} posts, ${done[2]} matched` : 'Checked');
        } catch (e) {
            fail('Check failed', explain(e));
        } finally {
            checking = false;
            checkNow.sensitive = !timerRunning;
            refreshStatus();
        }
    });

    background.add(timerRow);
    background.add(failedRow);
    background.add(interval);
    background.add(switchRow(settings, 'notify-new-posts', 'Desktop notification',
        'When the popup finds a new reset post'));
    background.add(checkNow);
    page.add(background);

    const file = new Adw.PreferencesGroup({
        title: 'Settings file',
        description: 'This page and the command-line tool both use it',
    });
    file.add(entryRow(settings, 'config-file', 'Path (empty: ~/.config/tokensonar/config.env)', closing));
    page.add(file);

    // The service names the binary and the settings file, so a change to
    // either rewrites it.
    for (const key of ['config-file', 'binary-path']) {
        settings.connect(`changed::${key}`, () => {
            load();
            if (timerOn)
                installUnits().catch(e => fail('Cannot update the background check', e));
        });
    }

    load();
    refreshStatus();
    const statusId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, STATUS_SECONDS, () => {
        refreshStatus();
        return GLib.SOURCE_CONTINUE;
    });
    // GNOME's prefs service lets its process go in its own close-request
    // handler, which runs before this one, and the process ends 2 s later:
    // returning true would not keep the window. So when a save fails, wait
    // here until its error is dismissed, then close. GTK ignores another
    // close while this one runs.
    window.connect('close-request', () => {
        closeFailures = [];
        commitValid();
        // A number typed but not entered is taken now; left to the teardown,
        // its notify would call into JS during garbage collection.
        port.update();
        interval.update();
        if (intervalId) {
            GLib.source_remove(intervalId);
            saveInterval();
        }
        const failures = closeFailures;
        closeFailures = null;
        if (failures.length) {
            const waiting = new GLib.MainLoop(null, false);
            let open = failures.length;
            const ids = failures.map(dialog => dialog.connect('closed', () => {
                if (--open === 0)
                    waiting.quit();
            }));
            waiting.run();
            failures.forEach((dialog, i) => dialog.disconnect(ids[i]));
        }
        leaving.forEach(remove => remove());
        port.disconnect(portId);
        interval.disconnect(intervalValueId);
        GLib.source_remove(statusId);
        return false;
    });
    return page;
}
