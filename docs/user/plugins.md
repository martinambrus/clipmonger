# Plugins

A plugin is a small program that adds something to Clipmonger, for example an
entry in a clip's menu.

**A plugin is an ordinary program with your rights.** Clipmonger cannot stop it
from reading your files, also the ones that hold your history, or from using the
network. It only limits what Clipmonger itself gives to it. Install only plugins
from people you trust.

## Installing a plugin

1. Unpack the plugin, so that you have a folder with a `plugin.toml` in it.
2. Open Settings and go to the **Plugins** tab.
3. Type the full path of that folder and click **Install**. Clipmonger copies it
   into the `plugins` folder of your [profile](backup-and-data.md#the-profile-folder).
   You can also copy it there yourself.
4. The plugin is listed as **Not enabled**, and nothing of it has run. Click
   **Enable…**, read what it asks for, and click **Enable**.

If any file in the plugin's folder changes, the plugin is turned off and you are
asked again. This also happens when you install a newer version, or when your
system adds a file there. Only the `.DS_Store` files that macOS adds do not count.

## Using it

A plugin's entries are at the end of a clip's menu (right-click a clip in the
popup) and in the tray menu under **Plugins**.

## What a plugin gets from Clipmonger

Only what you allowed. It never gets a copy that was not stored (refused by a
rule, marked as a password, ignored, or made while monitoring was paused), a clip
you deleted, or the titles of your windows.

A plugin that may paste can do so once, right after you choose its entry for a
clip, and only into the window the popup was opened from. On some Linux desktops
the clip is copied instead and you press Ctrl+V yourself. On Windows a plugin
cannot paste into a program that runs as administrator.

## Turning it off and removing it

- **Disable** stops one plugin. You are asked again before it can run.
- **Use plugins** switches all of them off and on.
- **Remove…** stops the plugin and deletes its folder and its log.

A plugin that keeps crashing or misbehaving is stopped, and the Plugins tab says
why. **Start** tries again. What it prints as errors is in
`logs/plugin-<name>.log` in your profile folder.

Backups and exports do not include plugins. After you restore a backup, enable
your plugins again.

## Writing a plugin

See [Writing a plugin](../plugin-development.md).
