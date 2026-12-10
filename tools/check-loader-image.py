#!/usr/bin/env python3
"""Check the Deluge loader's boot-slot image (tools/loader-image.sh's output), independently of
mkslot: its header and body CRC (deluge_image::slot), and the payload (the loader as a
DAPP v2 image: Raw SRAM segments): its header, segment CRCs and variant; and that the install image holds
stage-0 and the slot image as slot A, padded to 1 MB.

Usage: tools/check-loader-image.py <dir>
"""

import struct
import sys
import zlib

SLOTS = (0x10000, 0x80000)
SLOT_LEN = 0x70000
PAYLOAD = 0x2000
VARIANT_OLED = 0
BOOT_REGION = 0x100000


def check_slot(img):
    """Problems with a slot image, as a list."""
    bad = []
    if len(img) < PAYLOAD + 0x140:
        return [f"only {len(img)} bytes"]
    magic, _version, variant, _seq, body_len, body_crc, entry = struct.unpack_from("<IHHIIII", img)
    header_crc, confirm = struct.unpack_from("<II", img, 0xF8)
    if magic != 0x544C5344:
        bad.append("slot magic")
    if variant != VARIANT_OLED:
        bad.append(f"slot variant {variant:#x}")
    if zlib.crc32(img[:0xF8]) != header_crc:
        bad.append("slot header CRC")
    if entry != 0x100:
        bad.append(f"entry {entry:#x}")
    if confirm != 0xFFFFFFFF:
        bad.append("not pending")
    if not 0 < body_len <= SLOT_LEN - 0x100 or len(img) != 0x100 + body_len:
        bad.append(f"body length {body_len:#x}")
    elif zlib.crc32(img[0x100:0x100 + body_len]) != body_crc:
        bad.append("slot body CRC")
    p = img[PAYLOAD:]
    if len(p) < 0x140:
        return bad + ["payload shorter than its header"]
    a_magic, a_version, a_variant, a_entry, a_kind, a_count, a_len = struct.unpack_from("<IHHIHHI", p)
    (a_hcrc,) = struct.unpack_from("<I", p, 0x13C)
    if a_magic != 0x50504144:
        bad.append("payload magic")
    if zlib.crc32(p[:0x13C]) != a_hcrc:
        bad.append("payload header CRC")
    if a_version != 2 or a_variant != VARIANT_OLED or a_kind != 2:
        bad.append(f"payload version {a_version} variant {a_variant:#x} kind {a_kind}")
    if not 1 <= a_count <= 8 or len(p) < a_len:
        bad.append(f"payload segments {a_count} length {a_len:#x}")
        return bad
    code = False
    for i in range(a_count):
        run, run_len, off, stored_len, stored_crc, run_crc, enc, flags = struct.unpack_from(
            "<IIIIIIHH", p, 0x20 + 0x20 * i)
        # The loader's segments: above the stock bootloader's SRAM (firmwares/app-loader/stock_fsb.x),
        # inside the shim's LOAD_RANGE, stored raw (the shim has no inflater).
        if not (0x20040000 <= run and run + run_len <= 0x20300000):
            bad.append(f"payload segment {i} runs at {run:#x}+{run_len:#x}")
        if enc != 0 or stored_len != run_len:
            bad.append(f"payload segment {i} encoding {enc}")
        data = p[off:off + stored_len]
        if zlib.crc32(data) != stored_crc or stored_crc != run_crc:
            bad.append(f"payload segment {i} CRC")
        code |= bool(flags & 1) and run <= a_entry and a_entry + 4 <= run + run_len
    if a_entry % 4 or not code:
        bad.append(f"payload entry {a_entry:#x} misaligned or its word outside its code")
    return bad


def main():
    out = sys.argv[1]
    failed = False
    a = open(f"{out}/LOADER.SLT", "rb").read()
    bad = check_slot(a)
    failed |= bool(bad)
    print(f"    {'LOADER.SLT':20} {'ok' if not bad else 'BAD: ' + ', '.join(bad)}")
    full = open(f"{out}/stage0+loader.bin", "rb").read()
    stage0 = open(f"{out}/stage0.bin", "rb").read()
    bad = []
    if len(full) != BOOT_REGION:
        bad.append(f"length {len(full):#x}")
    if full[:len(stage0)] != stage0:
        bad.append("stage-0 region")
    if full[SLOTS[0]:SLOTS[0] + len(a)] != a:
        bad.append("slot A isn't LOADER.SLT")
    if full[SLOTS[1]:BOOT_REGION].strip(b"\xff"):
        bad.append("slot B isn't erased")
    failed |= bool(bad)
    print(f"    {'stage0+loader.bin':20} {'ok' if not bad else 'BAD: ' + ', '.join(bad)}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
