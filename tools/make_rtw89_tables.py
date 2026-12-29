"""Makes firmware/realtek/rtw8852a.tab and rtw8852b.tab: the numbers Realtek publishes for the
radios of its Wi-Fi 6 chips.

    python tools/make_rtw89_tables.py FOLDER

FOLDER holds rtw8852a_table.c, rtw8852a_rfk_table.c, rtw8852a.c... as Realtek publishes them (Linux,
drivers/net/wireless/realtek/rtw89, BSD-3-Clause: see firmware/realtek/LICENCE.rtw89-tables). Only
tables of numbers are taken from them; the driver is crates/orbyt-kernel/src/net/wifi/rtw89.rs.

The file: "ORBYTR89", and then parts: name (28 bytes, zeros at the end), length (u32), data.
  bb, gain, radioa, radiob, nctl: pairs of u32 (place, value).
  on, off: steps of the power switch (u32: place | kind << 16 | cuts << 24; mask | value << 8; kind 0
    writes, 1 waits for it, 2 waits "place" us).
  rates: power of each rate, 2 bands of 12. limits: 67 channels (14 + 53) x 1 or 2 radios x CCK, OFDM.
  heat: 12 rows of 30 (2.4 GHz: b-, b+, a-, a+; then 5 GHz, three bands of each).
  the rest: small lists of a step of the adjustments (u32: kind << 28 | radio << 24 | place, mask, value;
    kind 0 radio, 1 value, 2 set, 3 clear, 4 wait "value" us).
"""
import pathlib
import re
import struct
import sys

SRC = pathlib.Path(sys.argv[1])
OUT = pathlib.Path(__file__).resolve().parent.parent / "firmware" / "realtek"
SKIP = re.compile(r"dpk|(?<!non)dbcc_path")


def number(e: str) -> int:
    e = re.sub(r"BIT\((\d+)\)", r"(1<<\1)", e.strip())
    e = re.sub(r"GENMASK\((\d+), *(\d+)\)", r"((2<<\1)-(1<<\2))", e)
    assert re.fullmatch(r"[0-9a-fA-Fx()|<\- ]+", e), e
    return eval(e, {})


def body(text: str, name: str) -> str:
    return re.search(r"\b%s(?:\[[^\]]*\]\s*)+ = \{(.*?)\};" % name, text, re.S)[1]


def pairs(text: str, name: str) -> bytes:
    v = [int(x, 0) for x in re.findall(r"0x[0-9A-Fa-f]+", body(text, name))]
    assert len(v) % 2 == 0
    return struct.pack("<%dI" % len(v), *v)


def steps(text: str, name: str) -> bytes:
    out = []
    kinds = {"PWR_CMD_WRITE": 0, "PWR_CMD_POLL": 1, "PWR_CMD_DELAY": 2}
    for e in re.findall(r"\{([^{}]+)\}", body(text, name)):
        at, cuts, bus, base, what, mask, value = [x.strip() for x in e.split(",")][:7]
        if what == "PWR_CMD_END":
            break
        if not ("ALL" in bus or "PCIE" in bus):
            continue
        assert base == "PWR_BASE_MAC" or what == "PWR_CMD_DELAY", e
        if "ALL" in cuts:
            cut = 0xFF
        else:
            cut = sum(1 << "ABCDEFG".index(c) for c in re.findall(r"PWR_CV_MSK_([A-G])\b", cuts))
        assert cut, e
        wait = what == "PWR_CMD_DELAY"
        if wait:
            assert "US" in value or value == "0", e
        out += [int(at, 0) | kinds[what] << 16 | cut << 24, 0 if wait else number(mask) | number(value) << 8]
    return struct.pack("<%dI" % len(out), *out)


def small(text: str) -> dict:
    out = {}
    for name in re.findall(r"reg5_def (\w+)\[\]", text):
        if SKIP.search(name):
            continue
        v = []
        for kind, args in re.findall(r"RTW89_DECL_RFK_(\w+)\(([^;]*?)\),?\n", body(text, name) + "\n"):
            a = [x.strip() for x in re.split(r",(?![^(]*\))", args)]
            if kind == "WRF":
                path = {"RF_PATH_A": 0, "RF_PATH_B": 1, "0x0": 0, "0x1": 1, "0": 0, "1": 1}[a[0]]
                v += [path << 24 | number(a[1]), number(a[2]), number(a[3])]
            elif kind == "WM":
                v += [1 << 28 | number(a[0]), number(a[1]), number(a[2])]
            elif kind == "DELAY":
                v += [4 << 28, 0, number(a[0])]
            else:
                v += [{"WS": 2, "WC": 3}[kind] << 28 | number(a[0]), number(a[1]), 0]
        assert len(v) // 3 == body(text, name).count("RTW89_DECL_RFK_"), name
        short = re.sub(r"^rtw8852[ab]_(rfk_)?|_defs", "", name)
        assert short not in out and len(short) <= 28, short
        out[short] = struct.pack("<%dI" % len(v), *v)
    return out


def make(chip: str) -> None:
    tab = (SRC / f"rtw8852{chip}_table.c").read_text()
    rfk = (SRC / f"rtw8852{chip}_rfk_table.c").read_text()
    code = (SRC / f"rtw8852{chip}.c").read_text()
    raw = {}
    for part in ["bb", "radioa", "radiob", "nctl"]:
        raw[part] = pairs(tab, f"rtw89_8852{chip}_phy_{part}_regs")
    if chip == "b":
        raw["gain"] = pairs(tab, "rtw89_8852b_phy_bb_reg_gain")
    else:
        raw["on"] = steps(code, "rtw8852a_pwron")
        raw["off"] = steps(code, "rtw8852a_pwroff")
    rates = [0] * 24
    for e in re.findall(r"\{([^{}]+)\}", body(tab, f"rtw89_8852{chip}_txpwr_byrate")):
        band, nss, kind, first, n, data = [int(x, 0) for x in e.split(",") if x.strip()]
        if nss == 0 and kind < 2 and band < 2:
            for i in range(n):
                rates[band * 12 + kind * 4 + first + i] = struct.unpack("b", bytes([data >> 8 * i & 255]))[0]
    raw["rates"] = struct.pack("24b", *rates)
    limits = [0] * (67 * 4)
    for band, base in ((2, 0), (5, 14)):
        text = body(tab, f"rtw89_8852{chip}_txpwr_lmt_{band}g")
        for n, kind, ch, p in re.findall(r"\[0\]\[(\d)\]\[([01])\]\[0\]\[RTW89_WW\]\[(\d+)\] = (-?\d+)", text):
            limits[(base + int(ch)) * 4 + int(n) * 2 + int(kind)] = int(p)
    raw["limits"] = struct.pack("268b", *limits)
    heat = []
    for name in ["2gb_n", "2gb_p", "2ga_n", "2ga_p", "5gb_n", "5gb_p", "5ga_n", "5ga_p"]:
        v = [int(x) for x in re.findall(r"-?\d+", body(tab, "_txpwr_track_delta_swingidx_" + name))]
        assert len(v) == (30 if name[0] == "2" else 90)
        heat += v
    raw["heat"] = struct.pack("%db" % len(heat), *heat)
    raw.update(small(rfk))
    if chip == "b":
        # These two are beside the code, with no kind: all are values.
        code = (SRC / "rtw8852b_rfk.c").read_text()
        for what in ["set", "restore"]:
            v = []
            for e in re.findall(r"\{([^{}]+)\}", body(code, f"rtw8852b_{what}_nondbcc_path01")):
                at, mask, value = [number(x) for x in e.split(",") if x.strip()]
                v += [1 << 28 | at, mask, value]
            raw[f"iqk_{what}_nondbcc_path01"] = struct.pack("<%dI" % len(v), *v)
    out = b"ORBYTR89" + b"".join(k.encode().ljust(28, b"\0") + struct.pack("<I", len(v)) + v for k, v in raw.items())
    (OUT / f"rtw8852{chip}.tab").write_bytes(out)
    print(chip, len(out), {k: len(v) for k, v in raw.items()}, rates, limits[:8], limits[56:64])


make("a")
make("b")
