import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { text, translate, useLanguage, useSystemLanguages } from '../src/i18n.js';
import { CATALOGS } from '../src/catalog.js';
import { mergeConfig } from '../src/config.js';
const { buildCatalogs } = await import(new URL('../../scripts/catalog.mjs', import.meta.url).href);
const EN = `[catalog]
name = "English"
draft = false

[messages]
"popup.empty" = "Nothing here yet"
"paste.manual" = "Copied — paste it yourself"
"gext.shortcut_in_use" = "Shortcut {chord} is already in use"
"gext.prefs_profile_dir" = "Profile directory"
`;
function folder(files) {
    const dir = mkdtempSync(join(tmpdir(), 'cm-catalog-'));
    for (const [name, content] of Object.entries(files))
        writeFileSync(join(dir, name), content);
    return dir;
}
function build(files, options) {
    const dir = folder({ 'en.toml': EN, ...files });
    try {
        return buildCatalogs(dir, options);
    }
    finally {
        rmSync(dir, { recursive: true, force: true });
    }
}
test('the generator takes the lines the extension needs, translated ones in', () => {
    const catalogs = build({
        'sk.toml': `\uFEFF[catalog]\r
name = "Slovenčina"\r
[messages]\r
# "gext.prefs_profile_dir" = "commented out"\r
"popup.empty" = """not needed,\r
"paste.manual" = "inside a multi-line string"\r
"""\r
"paste.manual" = "Prilepte \\"sami\\" \\u00e1"  # a comment\r
'gext.shortcut_in_use' = 'Skratka {chord} sa používa'\r
`,
    });
    assert.deepEqual(catalogs.en, {
        'paste.manual': 'Copied — paste it yourself',
        'gext.shortcut_in_use': 'Shortcut {chord} is already in use',
        'gext.prefs_profile_dir': 'Profile directory',
    });
    assert.deepEqual(catalogs.sk, {
        'paste.manual': 'Prilepte "sami" á',
        'gext.shortcut_in_use': 'Skratka {chord} sa používa',
    });
});
test('a draft catalog is left out unless drafts are asked for', () => {
    const draft = { 'sk.toml': '[catalog]\ndraft = true\n[messages]\n"paste.manual" = "Prilepte"\n' };
    assert.deepEqual(Object.keys(build(draft)), ['en']);
    assert.deepEqual(Object.keys(build(draft, { drafts: true })), ['en', 'sk']);
});
test('a translation with other placeholders, or empty, is left to the fallback', () => {
    const catalogs = build({
        'sk.toml': '[catalog]\n[messages]\n"gext.shortcut_in_use" = "{skratka}"\n"paste.manual" = ""\n',
    });
    assert.deepEqual(catalogs.sk, {});
});
test('a needed line the generator cannot read stops the build', () => {
    for (const line of [
        '"paste.manual" = """two\nlines"""',
        '"paste.manual" = { one = "a", other = "b" }',
        '"paste.manual" = "unterminated',
        '"paste.manual" = "bad \\q escape"',
        '"paste.manual" = "a" "b"',
        'gext.shortcut_in_use = "a dotted key"',
    ]) {
        assert.throws(() => build({ 'sk.toml': `[catalog]\n[messages]\n${line}\n` }), /sk\.toml:3/, line);
    }
    assert.throws(() => build({ 'sk.toml': '[catalog]\ndraft = "yes"\n[messages]\n' }), /sk\.toml:2/);
});
test('a header or key line the generator would not see stops the build', () => {
    for (const source of [
        '[ catalog ]\ndraft = true\n[messages]\n',
        'catalog = { draft = true }\n[messages]\n',
        'catalog.draft = true\n[messages]\n',
        'catalog . draft = true\n[messages]\n',
        '["catalog"]\ndraft = true\n[messages]\n',
        '[[messages]]\n',
        '[other]\n',
    ]) {
        assert.throws(() => build({ 'sk.toml': source }), /sk\.toml:1/, source);
    }
    assert.deepEqual(Object.keys(build({ 'sk.toml': '# x\n\n[catalog] # a\n[messages] # b\n' })), ['en', 'sk']);
});
const catalogs = {
    en: { 'paste.manual': 'manual', 'gext.shortcut_in_use': '{chord} in use', 'gext.prefs_profile_dir': 'folder' },
    sk: { 'paste.manual': 'ručne', 'gext.shortcut_in_use': '{chord} obsadená' },
    de: { 'gext.prefs_profile_dir': 'Ordner' },
};
test('lookup follows the setting, then the fallback, then English', () => {
    const at = (id, locale, fallback = 'en', system = []) => translate(catalogs, id, { locale, fallback, system });
    assert.equal(at('paste.manual', 'sk'), 'ručne');
    assert.equal(at('paste.manual', 'sk-SK'), 'ručne');
    assert.equal(at('gext.prefs_profile_dir', 'sk', 'de'), 'Ordner');
    assert.equal(at('gext.prefs_profile_dir', 'sk'), 'folder');
    assert.equal(at('paste.manual', 'en', 'sk'), 'manual');
    assert.equal(at('paste.manual', 'fr', 'sk'), 'ručne');
    assert.equal(at('paste.manual', 'system', 'en', ['fr_FR.UTF-8', 'sk_SK.UTF-8', 'sk', 'C']), 'ručne');
    assert.equal(at('paste.manual', 'system', 'en', ['en_GB.UTF-8', 'sk', 'C']), 'manual');
    assert.equal(at('paste.manual', 'system', 'sk', ['C']), 'ručne');
    assert.equal(at('gext.unknown', 'sk'), 'gext.unknown');
    assert.equal(translate(catalogs, 'gext.shortcut_in_use', { locale: 'sk', fallback: 'en', system: [] }, { chord: '{chord}$&' }), '{chord}$& obsadená');
});
test('a text is looked up when it is shown, in the language set by then', () => {
    CATALOGS['xx'] = { 'paste.manual': 'xx manual' };
    try {
        useSystemLanguages(() => ['xx_XX.UTF-8', 'C']);
        useLanguage('system', 'en');
        assert.equal(text('paste.manual'), 'xx manual');
        useLanguage('en', 'en');
        assert.equal(text('paste.manual'), 'Copied — paste it yourself');
    }
    finally {
        delete CATALOGS['xx'];
        useSystemLanguages(() => []);
        useLanguage('system', 'en');
    }
});
test('the config carries the language settings', () => {
    assert.deepEqual(mergeConfig(null).ui, { locale: 'system', fallback: 'en', notices: true });
    assert.deepEqual(mergeConfig({ config: { ui: { locale: 'sk', fallback_locale: 'de' } } }).ui, { locale: 'sk', fallback: 'de', notices: true });
});
test('every text the extension asks for has its English', () => {
    const src = new URL('../../src/', import.meta.url);
    const used = readdirSync(src).filter((name) => name.endsWith('.ts'))
        .flatMap((name) => [...readFileSync(new URL(name, src), 'utf8')
            .matchAll(/\btext\('((?:gext|paste)\.[a-z0-9_]+)'/g)].map((match) => match[1]));
    assert.ok(used.length >= 7, used.join());
    for (const id of used)
        assert.ok(CATALOGS.en[id], id);
});
