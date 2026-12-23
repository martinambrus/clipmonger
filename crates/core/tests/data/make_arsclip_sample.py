#!/usr/bin/env python3
"""Write a made-up ArsClip 5.41 database: make_arsclip_sample.py OUT.dat"""
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.executescript('''
CREATE TABLE HOTKEY (_id INTEGER PRIMARY KEY,HOTKEY_LOCATION STRING DEFAULT '',HOTKEY_KEY STRING DEFAULT '',HOTKEY_INDEX INTEGER);
CREATE TABLE HOTKEY2 (_id INTEGER PRIMARY KEY,HOTKEY_KEY STRING DEFAULT '',HOTKEY_CLIP_ID INTEGER DEFAULT 0);
CREATE TABLE PERMGROUPS (_id INTEGER PRIMARY KEY,PERMGROUPS_INDEX INTEGER DEFAULT 0,PERMGROUPS_LOCATION STRING);
CREATE TABLE INFO (_id INTEGER PRIMARY KEY,INFO_VERSION INTEGER DEFAULT 0);
CREATE TABLE CLIPS (_id INTEGER PRIMARY KEY,CLIP_PINNED INTEGER DEFAULT 0,CLIP_LOCATION TEXT NOT NULL,CLIP_FORMAT INTEGER NOT NULL,CLIP_HASH INTEGER NOT NULL,CLIP_TIMESTAMP STRING NOT NULL,CLIP_ICONCRC INTEGER NOT NULL,CLIP_PLAINTEXTSIZE INTEGER NOT NULL,CLIP_THUMBSIZE INTEGER NOT NULL,CLIP_RICHSHADOWSIZE INTEGER NOT NULL,CLIP_MENUCAPTIONSIZE INTEGER NOT NULL,CLIP_ICONSIZE INTEGER NOT NULL,CLIP_CLIPSIZE INTEGER NOT NULL,CLIP_PLAINTEXT TEXT,CLIP_THUMB BLOB,CLIP_RICHSHADOW BLOB,CLIP_MENUCAPTION TEXT,CLIP_ICON BLOB,CLIP_CLIP BLOB,CLIP_INDEX INTEGER DEFAULT 0);
INSERT INTO INFO(INFO_VERSION) VALUES(6);
''')
def cf_html(fragment):
    head = 'Version:0.9\r\nStartHTML:%010d\r\nEndHTML:%010d\r\nStartFragment:%010d\r\nEndFragment:%010d\r\n'
    pre, post = '<html><body><!--StartFragment-->', '<!--EndFragment--></body></html>'
    n, f = len(head % (0, 0, 0, 0)), len(fragment.encode())
    end = n + len(pre) + f + len(post)
    return (head % (n, end, n + len(pre), n + len(pre) + f) + pre + fragment + post).encode()
def add(state, place, fmt, blob, index, when, plain=None, caption='', shadow=None):
    size = len(plain.encode('utf-16-le')) if plain else 0
    db.execute('INSERT INTO CLIPS(CLIP_PINNED,CLIP_LOCATION,CLIP_FORMAT,CLIP_HASH,CLIP_TIMESTAMP,CLIP_ICONCRC,CLIP_PLAINTEXTSIZE,CLIP_THUMBSIZE,CLIP_RICHSHADOWSIZE,CLIP_MENUCAPTIONSIZE,CLIP_ICONSIZE,CLIP_CLIPSIZE,CLIP_PLAINTEXT,CLIP_RICHSHADOW,CLIP_MENUCAPTION,CLIP_CLIP,CLIP_INDEX) VALUES(?,?,?,1,?,0,?,0,?,?,0,?,?,?,?,?,?)',
               (state, place, fmt, when, size, len(shadow or b''), len(caption), len(blob or b''), plain, shadow, caption, blob, index))
u16 = lambda text: (text + '\0').encode('utf-16-le')
PC = 'SAMPLEPC'
rtf = rb'{\rtf1\ansi sample \b bold\b0}'
add(1, PC, 13, u16('first sample'), 0, '2026-01-02 10:00:00', caption='first sample')
add(1, PC, 513, cf_html('<b>bold</b> žltý kôň'), 1, '2026-01-03 09:00:00', plain='bold žltý kôň')
add(1, PC, 512, rtf, 2, '2026-01-01 08:00:00', plain='sample bold', shadow=rtf)
add(1, PC, 1, None, 3, '2026-01-01 07:00:00', plain='old plain text')
add(1, PC, 8, b'\x28\0\0\0' + b'\0' * 60, 4, '2026-01-01 06:00:00')
add(2, PC, 13, u16('pinned sample\r\nsecond line'), 0, '2025-12-31 10:00:00')
add(3, PC, 13, u16('REMOVED sample, must not be imported'), 0, '2025-12-30 10:00:00')
for i, name in enumerate(['Sample group', 'Empty group']):
    db.execute('INSERT INTO PERMGROUPS(PERMGROUPS_INDEX,PERMGROUPS_LOCATION) VALUES(?,?)', (i, name))
add(4, 'Sample group', 13, u16('Kind regards,\r\nA. Sample'), 0, '2025-01-01 00:00:00', caption='Signature')
add(4, 'Unlisted group', 13, u16('[SAMPLETAG]text'), 0, '2025-01-01 00:00:00', caption='A macro')
db.commit()
