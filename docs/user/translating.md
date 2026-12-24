# Translating Clipmonger

Clipmonger's texts live in one file per language. You can try a translation in
the installed program, without building anything.

## Make a translation

1. Copy [`locales/en.toml`](../../locales/en.toml) to a file named after your
   language, such as `sk.toml`, `pt-BR.toml` or `sr-Latn-RS.toml`.
2. Translate the texts under `[messages]`. Keep the ids on the left and the
   placeholders such as `{count}` or `{name}` as they are. You can move a
   placeholder within its text.
3. A text written as `{ one = "...", other = "..." }` needs the plural forms of
   your language: `zero`, `one`, `two`, `few`, `many` and `other`, as far as it
   uses them. Slovak needs `one`, `few` and `other`.
4. Fill in `[catalog]`: the name of the language in that language, your name,
   and how much is translated, in percent.

You can leave texts out. Clipmonger shows them in the fallback language or in
English.

## Try it

1. Open the profile folder with Settings › Databases › **Open profile folder**.
2. Put your file in a folder named `locales` there.
3. Restart Clipmonger and choose the language in Settings › General ›
   **Language**.

A file in this folder replaces the texts supplied with Clipmonger for the same
language. A text with a wrong placeholder is skipped, and the others are used.

## Send it in

Open a pull request that adds the file to `locales/`. An automatic check
reports wrong ids and placeholders. An incomplete translation is welcome.

A translation marked `draft = true` is not offered in released versions. To
finish one, remove the mark, run `npm run build` in `gnome-ext` and commit the
changed files too: the GNOME extension carries its own copy of the texts.

## What stays in English

Some error messages of the background service, the help of `clipmonger-cli`,
the logs and the Windows installer are in English. The settings window of the
GNOME extension follows the language of the desktop, not the one chosen in
Clipmonger. Languages written from right to left are not displayed correctly
yet.
