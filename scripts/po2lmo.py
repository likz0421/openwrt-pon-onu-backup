#!/usr/bin/env python3
"""Byte-compatible Python reimplementation of LuCI po2lmo.

Formats a gettext .po file into the compact .lmo catalog that LuCI loads
from /usr/lib/lua/luci/i18n/.  Format (all u32 big-endian):

    [ value strings, each NUL-padded to a 4-byte boundary ]
    [ index entries sorted by key hash: key_id, val_id, offset, length ]
    [ u32: byte offset where the index starts ]

key_id = sfh_hash(msgid) — Paul Hsieh SuperFastHash, init = strlen.
val_id = plural index + 1 (usually 1).  Entries where hash(msgid) ==
hash(msgstr) are skipped (untranslated).
"""

import struct
import sys


def sfh_hash(data: bytes) -> int:
    """SuperFastHash as in LuCI lib/lmo.c (init = length)."""
    if not data:
        return 0
    size = len(data)
    h = size & 0xFFFFFFFF
    rem = size & 3
    n = size >> 2
    off = 0

    def u16(i):
        return data[i] | (data[i + 1] << 8)

    def s8(i):
        v = data[i]
        return v - 256 if v > 127 else v

    for _ in range(n):
        h = (h + u16(off)) & 0xFFFFFFFF
        tmp = ((u16(off + 2) << 11) ^ h) & 0xFFFFFFFF
        h = ((h << 16) ^ tmp) & 0xFFFFFFFF
        off += 4
        h = (h + (h >> 11)) & 0xFFFFFFFF

    if rem == 3:
        h = (h + u16(off)) & 0xFFFFFFFF
        h = (h ^ ((h << 16) & 0xFFFFFFFF)) & 0xFFFFFFFF
        h = (h ^ ((s8(off + 2) << 18) & 0xFFFFFFFF)) & 0xFFFFFFFF
        h = (h + (h >> 11)) & 0xFFFFFFFF
    elif rem == 2:
        h = (h + u16(off)) & 0xFFFFFFFF
        h = (h ^ ((h << 11) & 0xFFFFFFFF)) & 0xFFFFFFFF
        h = (h + (h >> 17)) & 0xFFFFFFFF
    elif rem == 1:
        h = (h + s8(off)) & 0xFFFFFFFF
        h = (h ^ ((h << 10) & 0xFFFFFFFF)) & 0xFFFFFFFF
        h = (h + (h >> 1)) & 0xFFFFFFFF

    h = (h ^ ((h << 3) & 0xFFFFFFFF)) & 0xFFFFFFFF
    h = (h + (h >> 5)) & 0xFFFFFFFF
    h = (h ^ ((h << 4) & 0xFFFFFFFF)) & 0xFFFFFFFF
    h = (h + (h >> 17)) & 0xFFFFFFFF
    h = (h ^ ((h << 25) & 0xFFFFFFFF)) & 0xFFFFFFFF
    h = (h + (h >> 6)) & 0xFFFFFFFF
    return h


def extract_string(line: str):
    """C po2lmo extract_string: only \\\" and \\\\ are unescaped; \\n stays literal."""
    if line.startswith('#'):
        return None
    off = -1
    out = []
    for pos, ch in enumerate(line):
        if off == -1:
            if ch == '"':
                off = pos + 1
            continue
        # inside quotes
        if off >= 0:
            pass
        out.append((pos, ch, off))
    # simpler faithful port
    result = []
    esc = 0
    off = -1
    for pos, ch in enumerate(line):
        if off == -1 and ch == '"':
            off = pos + 1
            continue
        if off >= 0:
            if esc == 1:
                if ch in ('"', '\\'):
                    off += 1
                result.append(ch)
                esc = 0
            elif ch == '\\':
                result.append(ch)
                esc = 1
            elif ch != '"':
                result.append(ch)
            else:
                break
    if off <= 0:
        return None
    return ''.join(result).encode('utf-8')


def parse_po(path: str):
    """Return list of (key, value) plus optional Plural-Forms header value."""
    entries = []
    ctxt = None
    mid = None
    mid_plural = None
    vals = [None] * 10
    plural_num = -1
    cur = None  # 'ctxt'|'id'|'id_plural'|'val'

    def flush():
        nonlocal ctxt, mid, mid_plural, vals, plural_num
        if mid and vals[0]:
            count = plural_num + 1 if plural_num >= 0 else 1
            for i in range(max(count, 1)):
                val = vals[i]
                if val is None:
                    continue
                if ctxt and mid_plural:
                    key = '%s\x01%s\x02%d' % (ctxt, mid, i)
                elif ctxt:
                    key = '%s\x01%s' % (ctxt, mid)
                elif mid_plural:
                    key = '%s\x02%d' % (mid, i)
                else:
                    key = mid
                k = key.encode('utf-8')
                v = val if isinstance(val, bytes) else val.encode('utf-8')
                key_id = sfh_hash(k)
                val_id = sfh_hash(v)
                if key_id != val_id:
                    entries.append((key_id, count, v))
        elif vals[0] and not mid:
            # header entry: look for Plural-Forms
            raw = vals[0]
            if isinstance(raw, bytes):
                raw = raw.decode('utf-8', 'replace')
            marker = 'Plural-Forms: '
            for part in raw.split('\\n'):
                part = part.strip()
                if part.lower().startswith('Plural-Forms: '.lower()) or part.startswith(marker):
                    field = part[len(marker):] if part.startswith(marker) else part.split(':', 1)[1].strip()
                    entries.append((0, 0, field.encode('utf-8')))
                    break
        ctxt = mid = mid_plural = None
        vals = [None] * 10
        plural_num = -1

    with open(path, 'r', encoding='utf-8') as fh:
        for line in fh:
            line = line.rstrip('\n').rstrip('\r')
            if line.startswith('msgctxt "'):
                flush()
                cur = 'ctxt'
                ctxt = ''
            elif line.startswith('msgid "'):
                flush()
                cur = 'id'
                mid = ''
            elif line.startswith('msgid_plural "'):
                mid_plural = ''
                cur = 'id_plural'
            elif line.startswith('msgstr[') or line.startswith('msgstr "'):
                if line.startswith('msgstr['):
                    plural_num = int(line[7:line.index(']')])
                else:
                    plural_num = 0
                if plural_num >= 10:
                    raise SystemExit('too many plural forms')
                vals[plural_num] = b''
                cur = 'val'
            else:
                # continuation or empty
                if cur is None:
                    continue

            if cur is not None:
                frag = extract_string(line)
                if frag:
                    if cur == 'ctxt':
                        ctxt = (ctxt or '') + frag.decode('utf-8')
                    elif cur == 'id':
                        mid = (mid or '') + frag.decode('utf-8')
                    elif cur == 'id_plural':
                        mid_plural = (mid_plural or '') + frag.decode('utf-8')
                    elif cur == 'val':
                        vals[plural_num] = (vals[plural_num] or b'') + frag
        flush()
    return entries


def write_lmo(entries, out_path: str):
    data = bytearray()
    index = []
    for key_id, plural, val in entries:
        offset = len(data)
        length = len(val)
        data += val
        pad = (4 - (length % 4)) % 4
        data += b'\x00' * pad
        index.append((key_id, plural, offset, length))
    index.sort(key=lambda e: e[0])
    table_offset = len(data)
    for key_id, plural, offset, length in index:
        data += struct.pack('>IIII', key_id, plural, offset, length)
    if table_offset > 0:
        data += struct.pack('>I', table_offset)
    with open(out_path, 'wb') as fh:
        fh.write(data)


def main():
    if len(sys.argv) != 3:
        print('Usage: po2lmo.py input.po output.lmo', file=sys.stderr)
        raise SystemExit(2)
    entries = parse_po(sys.argv[1])
    write_lmo(entries, sys.argv[2])
    print('po2lmo: %d entries -> %s' % (len(entries), sys.argv[2]))


if __name__ == '__main__':
    main()
