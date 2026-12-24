import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { EXTENSION_BUILD } from '../src/codec.js';
// What a person reads before turning the extension on.
test('metadata says what happens to the clipboard and links the project', () => {
    const metadata = JSON.parse(readFileSync(new URL('../../metadata.json', import.meta.url), 'utf8'));
    assert.match(metadata.description, /reads and writes your clipboard/);
    assert.match(metadata.description, /only to the Clipmonger program on the same computer/);
    assert.match(metadata.description, /needs that program/);
    assert.equal(metadata.url, 'https://github.com/martinambrus/clipmonger');
});
// The daemon tells an old extension, still running after an update, by the
// number its hello sends.
test('the hello build is the one the installed metadata carries', () => {
    const metadata = JSON.parse(readFileSync(new URL('../../metadata.json', import.meta.url), 'utf8'));
    assert.equal(metadata['clipmonger-build'], EXTENSION_BUILD);
});
