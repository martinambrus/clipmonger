# Writing a plugin

A plugin is a program in any language that Clipmonger starts and talks to over
its standard input and output. `plugins/wordcount` in the source is a complete
example. What users see is described in [Plugins](user/plugins.md).

## The folder

A plugin is a folder `plugins/<id>/` in the profile, with a `plugin.toml` and a
program:

```toml
id = "wordcount"
version = "0.1.0"
ipc_range = { min = 1, max = 1 }
entrypoint = "wordcount"
capabilities = ["clips.read", "clips.write", "ui.contribute"]
locales = ["en", "sk"]
```

| Key | Meaning |
|---|---|
| `id` | The folder's name: 1 to 64 of `a-z 0-9 . _ -`, starting with a letter or digit, without `..` or a dot at the end. Not `enabled` or a Windows device name. |
| `version` | 1 to 32 ASCII characters. |
| `ipc_range` | The protocol versions the plugin speaks. This is version 1. |
| `entrypoint` | The program, relative to the folder, with `/` between parts. It must be executable on Linux and macOS. On Windows `name.exe` is found for `name`. |
| `capabilities` | What the plugin asks for; see below. |
| `locales` | Optional. For each tag, `locales/<tag>.toml` holds a `[messages]` table with `"<id>.name"` and `"<id>.<label_key>"`, at most 80 characters each. |

An unknown key or capability makes the plugin unusable.

The folder may hold at most 500 files, 500 folders, 64 MiB and 8 levels, and no
links. **Never write into it:** any change turns the plugin off until the user
allows it again. Files named `.DS_Store` are passed over: they do not count as a
change and are not copied by an install.

| Capability | Allows |
|---|---|
| `clips.read` | Reading the history |
| `clips.write` | Adding clips |
| `paste.execute` | One paste after the user chose the plugin's entry for a clip |
| `events.capture` | Being told of new copies |
| `ui.contribute` | Entries in the clip menu and the tray |
| `config.read` | Reading the plugin's own settings |

## The protocol

The program is started in its folder. Variables that start with `CLIPMONGER_` or
`CM_` are removed from its environment. Each message is one JSON object on one
line of at most 1 MiB. Start with `hello` within 10 seconds:

```json
{"v":"ipc/v1","id":"1","kind":"req","method":"hello","params":{"min":1,"max":1}}
```

An answer has `"kind":"res"`, the same `id`, and either `result` or `error` with
a `code`.

### Requests a plugin can send

| Method | Parameters | Needs |
|---|---|---|
| `status`, `caps.get` | | |
| `history.list` | `limit` (1 to 50), `offset` | `clips.read` |
| `history.get` | `id`; a long text is cut and `text_cut` is set | `clips.read` |
| `history.add` | `text`, up to 256 KiB; the new id is returned only with `clips.read` | `clips.write` |
| `paste.execute` | `id`; once, within 5 seconds of the user choosing the plugin's entry for a clip. Another clip than the chosen one also needs `clips.read`. | `paste.execute` |
| `events.subscribe` | `topics`: `["clip.captured"]` | `events.capture` |
| `ui.contribute` | `items`: a list of `{id, place, label, label_key?}` with `place` `"clip"` or `"tray"`. It replaces the earlier list. At most 8 items, labels of 60 characters, ids of 32 of `a-z 0-9 . _ -`. | `ui.contribute` |
| `config.get` | returns `{config}`: the `[plugins."<id>"]` table of `config.toml` | `config.read` |

### What Clipmonger sends

- The request `ui.invoke` with `item` and, for a clip's entry, `clip`. Answer
  within 30 seconds.
- The event `ping`, and `clip.captured` with `id`, `created_ms` and, only with
  `clips.read`, `mimes`. Ignore events you do not know.

Exit when standard input ends. Standard error goes to `logs/plugin-<id>.log` in
the profile, so never print clip contents there.

## Limits

- 500 messages in 10 seconds, 30 added clips in a minute, 4 `ui.invoke` requests
  without an answer.
- A crash, a broken or overlong line, a missing answer or more than 20 denied
  requests restarts the plugin. The third time within 10 minutes it stays stopped
  until the user clicks **Start**.
