"""Makes firmware/realtek/rtw*.tab: the numbers Realtek publishes for the radios of its Wi-Fi chips.

    python tools/make_rtw_tables.py FOLDER

FOLDER holds rtw8723d.c, rtw8723d_table.c, rtw8821c.c... as Realtek publishes them (Linux,
drivers/net/wireless/realtek/rtw88, BSD-3-Clause: see firmware/realtek/LICENCE.rtw88-tables). Only
tables of numbers are taken from them; the driver is crates/orbyt-kernel/src/net/wifi/rtw.rs.

The file: "ORBYTRTW", and then parts: number (u32), length in bytes (u32), data.
  1 MAC, 2 BB, 3 AGC, 4 AGC of the antenna shared with Bluetooth, 5 radio A, 6 radio B, 7 first
  adjustment (pairs of u32); 8 switch on, 9 switch off (place | kind << 16 | cuts << 24, mask |
  value << 8; kind 0 writes, 1 waits for it, 2 waits 1 ms); 16+n power of each rate (2 bands, 2
  radios, 12 rates); 32+n limits (256 channels, CCK and OFDM; the lowest of all the countries).
"""
import pathlib
import re
import struct
import sys

SRC = pathlib.Path(sys.argv[1])
OUT = pathlib.Path(__file__).resolve().parent.parent / "firmware" / "realtek"


def table(text: str, name: str) -> list[int]:
    m = re.search(r"\b%s\[\] = \{(.*?)\n\};" % name, text, re.S)
    return [int(x, 0) for x in re.findall(r"0x[0-9A-Fa-f]+|-?\b\d+\b", m[1])] if m else []


def bits(e: str) -> int:
    return eval(re.sub(r"BIT\((\d+)\)", r"(1<<\1)", e), {})


def steps(text: str, flow: str) -> list[int]:
    out = []
    names = re.search(r"\b%s\[\] = \{(.*?)\};" % flow, text, re.S)[1]
    for name in re.findall(r"trans_\w+", names):
        body = re.search(r"\b%s\[\] = \{(.*?)\n\};" % name, text, re.S)[1]
        for e in re.findall(r"\{([^{}]+)\}", body):
            at, cut, bus, _, what, mask, value = [re.sub(r"\s+", " ", x).strip() for x in e.split(",")][:7]
            if what.endswith("CMD_END") or not ("INTF_ALL" in bus or "PCI" in bus):
                continue
            if cut == "RTW_PWR_CUT_TEST_MSK":
                continue
            kind = {"RTW_PWR_CMD_WRITE": 0, "RTW_PWR_CMD_POLLING": 1, "RTW_PWR_CMD_DELAY": 2}[what]
            cuts = {"RTW_PWR_CUT_ALL_MSK": 0xFF, "RTW_PWR_CUT_C_MSK": 1 << 2}[cut]
            out += [int(at, 0) | kind << 16 | cuts << 24, 0 if kind == 2 else bits(mask) | bits(value) << 8]
    return out


def make(chip: str, decimal: bool, top: int) -> None:
    tab = (SRC / f"rtw{chip}_table.c").read_text()
    code = (SRC / f"rtw{chip}.c").read_text()
    parts = {}
    for i, n in enumerate(["mac", "bb", "agc", "agc_btg_type2", "rf_a", "rf_b", "array_mp_cal_init"], 1):
        parts[i] = table(tab, f"rtw{chip}_{n}")
        assert len(parts[i]) % 2 == 0
    parts[8] = steps(code, f"card_enable_flow_{chip}")
    parts[9] = steps(code, f"card_disable_flow_{chip}")
    raw = {k: struct.pack("<%dI" % len(v), *v) for k, v in parts.items() if v}
    for name, t in re.findall(r"(rtw%s_bb_pg(?:_type(\d))?)\[\]" % chip, tab):
        v = table(tab, name)
        rates = bytearray(48)
        for band, path, _, at, _, data in zip(*[iter(v)] * 6):
            if chip == "8723d":
                # Each register with its own rates.
                first, some = {0xE08: (-1, [1]), 0x86C: (0, [1, 2, 3]), 0xE00: (4, range(4)), 0xE04: (8, range(4))}.get(at, (None, []))
            else:
                first, some = {0x20: 0, 0x24: 4, 0x28: 8}.get(at & 0xFF), range(4)
            if first is not None and path < 2:
                for i in some:
                    b = data >> 8 * i & 0xFF
                    rates[band * 24 + path * 12 + first + i] = (b >> 4) * 10 + (b & 15) if decimal else b
        raw[16 + int(t or 0)] = bytes(rates)
    for name, t in re.findall(r"(rtw%s_txpwr_lmt(?:_type(\d))?)\[\]" % chip, tab):
        v = table(tab, name)
        most = [top] * 512
        for _, _, bw, kind, ch, p in zip(*[iter(v)] * 6):
            if bw == 0 and kind < 2:
                most[ch * 2 + kind] = min(most[ch * 2 + kind], p)
        raw[32 + int(t or 0)] = struct.pack("512b", *most)
    out = b"ORBYTRTW" + b"".join(struct.pack("<II", k, len(v)) + v for k, v in sorted(raw.items()))
    (OUT / f"rtw{chip}.tab").write_bytes(out)
    print(chip, len(out), {k: len(v) for k, v in sorted(raw.items())})


make("8723d", True, 0x3F)
make("8821c", True, 0x3F)
make("8822b", True, 0x3F)
make("8822c", False, 0x7F)
