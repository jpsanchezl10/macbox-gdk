#!/usr/bin/env python3
"""Read machine-code bytes at PE RVAs without loading or executing a title.

Usage:
    python3 tools/pe-rva.py game.exe 0x6170 0x223716f 0x2237178
    python3 tools/pe-rva.py game.exe 0x6170 --before 16 --after 160

The printed bytes are taken from the original file. They can differ from
in-memory bytes when the loader relocates or patches an image.
"""

import argparse
import struct
from pathlib import Path


def read_exact(stream, size):
    data = stream.read(size)
    if len(data) != size:
        raise ValueError("truncated PE header")
    return data


def section_for_rva(stream, rva, file_size):
    stream.seek(0)
    if read_exact(stream, 2) != b"MZ":
        raise ValueError("missing DOS MZ signature")
    stream.seek(0x3C)
    pe_offset = struct.unpack("<I", read_exact(stream, 4))[0]
    if pe_offset > file_size - 24:
        raise ValueError("invalid PE header offset")
    stream.seek(pe_offset)
    if read_exact(stream, 4) != b"PE\\0\\0":
        raise ValueError("missing PE signature")
    coff = read_exact(stream, 20)
    sections = struct.unpack_from("<H", coff, 2)[0]
    optional_size = struct.unpack_from("<H", coff, 16)[0]
    table_at = pe_offset + 24 + optional_size
    if sections > 96 or table_at + sections * 40 > file_size:
        raise ValueError("invalid or truncated PE section table")
    stream.seek(table_at)
    for _ in range(sections):
        sec = read_exact(stream, 40)
        name = sec[:8].rstrip(b"\\0").decode("utf-8", errors="replace")
        virtual_size, virtual_rva, raw_size, raw_offset = struct.unpack_from("<IIII", sec, 8)
        delta = rva - virtual_rva
        if 0 <= delta < max(virtual_size, raw_size):
            if delta >= raw_size or raw_offset + delta >= file_size:
                raise ValueError(f"RVA {rva:#x} has no raw data in section {name}")
            return name, raw_offset, raw_size, delta
    raise ValueError(f"RVA {rva:#x} is not in a PE section")


def show(stream, rva, before, after, file_size):
    name, raw_offset, raw_size, delta = section_for_rva(stream, rva, file_size)
    offset = raw_offset + delta
    start = max(raw_offset, offset - before)
    end = min(raw_offset + raw_size, file_size, offset + after)
    stream.seek(start)
    blob = stream.read(end - start)
    pivot = offset - start
    print(f"\\nRVA {rva:#x}: section {name}, file offset {offset:#x}")
    print(f"  before: {blob[:pivot].hex(' ')}")
    print(f"  at:     {blob[pivot:pivot + 16].hex(' ')}")
    print(f"  after:  {blob[pivot + 16:].hex(' ')}")
    if offset + 5 <= end and blob[pivot] == 0xE8:
        displacement = struct.unpack_from("<i", blob, pivot + 1)[0]
        print(f"  direct call target RVA: {rva + 5 + displacement:#x}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path, help="PE executable to read; never executed")
    parser.add_argument("rva", nargs="+", type=lambda v: int(v, 0))
    parser.add_argument("--before", type=int, default=32)
    parser.add_argument("--after", type=int, default=128)
    args = parser.parse_args()
    if not (0 <= args.before <= 4096 and 16 <= args.after <= 4096):
        parser.error("--before must be 0..4096 and --after 16..4096")
    try:
        with args.exe.open("rb") as stream:
            stream.seek(0, 2)
            file_size = stream.tell()
            for rva in args.rva:
                show(stream, rva, args.before, args.after, file_size)
    except (OSError, ValueError, struct.error) as error:
        parser.exit(1, f"PE inspection failed: {error}\\n")


if __name__ == "__main__":
    main()
