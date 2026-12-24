// Minimal Gtk4/Adw prefs: profile-dir + denylist fields.
// VERIFY (T-702): Adw PreferencesPage/EntryRow API on GNOME 46-51.
import Gtk from 'gi://Gtk?version=4.0';
import Adw from 'gi://Adw?version=1';
import GLib from 'gi://GLib?version=2.0';
import { ExtensionPreferences } from 'resource:///org/gnome/Shell/Extensions/js/extensions/prefs.js';
import { text, useSystemLanguages } from './i18n.js';
/** Write the row's text on Enter and when it loses the focus; returns the
 * same write for the window to run as it closes. An untouched row writes
 * nothing, so it cannot undo a change made elsewhere. */
function commitOnLeave(row, write) {
    let edited = false;
    row.connect('changed', () => { edited = true; });
    const commit = () => {
        if (!edited)
            return;
        edited = false;
        write(row.get_text());
    };
    row.connect('entry-activated', commit);
    const focus = new Gtk.EventControllerFocus();
    focus.connect('leave', commit);
    row.add_controller(focus);
    return commit;
}
export default class ClipmongerPreferences extends ExtensionPreferences {
    fillPreferencesWindow(window) {
        const settings = this.getSettings();
        // This process has no daemon connection: the session's languages.
        useSystemLanguages(() => GLib.get_language_names());
        const page = new Adw.PreferencesPage();
        const group = new Adw.PreferencesGroup({ title: 'Clipmonger', description: text('gext.prefs_description') });
        const profileRow = new Adw.EntryRow({ title: text('gext.prefs_profile_dir') });
        profileRow.set_text(settings.get_string('profile-dir') ?? '');
        const denylistRow = new Adw.EntryRow({ title: text('gext.prefs_denylist') });
        denylistRow.set_text((settings.get_strv('denylist') ?? []).join(', '));
        // Writing while the user types would drop an app from the denylist until
        // its name is complete again: write once the edit is finished.
        const commitProfile = commitOnLeave(profileRow, (text) => {
            if (text !== settings.get_string('profile-dir'))
                settings.set_string('profile-dir', text);
        });
        const commitDenylist = commitOnLeave(denylistRow, (text) => {
            const entries = text.split(',').map((s) => s.trim()).filter(Boolean);
            if (JSON.stringify(entries) !== JSON.stringify(settings.get_strv('denylist')))
                settings.set_strv('denylist', entries);
        });
        window.connect('close-request', () => {
            commitProfile();
            commitDenylist();
            return false;
        });
        group.add(profileRow);
        group.add(denylistRow);
        page.add(group);
        window.add(page);
    }
}
