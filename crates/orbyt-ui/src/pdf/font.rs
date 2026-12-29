//! PDF fonts: encodings, CMaps and glyph outlines from embedded TrueType, CFF (Type1C /
//! CIDFontType0C / OpenType) and Type 1 programs. Fonts that are not embedded are drawn
//! with the system web faces (see `render`).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Dict, Doc, Lexer, Obj, Tok};
use crate::web::svg::Seg;

// ───────────────────────────── tables ─────────────────────────────

const WINANSI_80: [u16; 32] = [
    0x20AC, 0x2022, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x2022, 0x017D, 0x2022, 0x2022, 0x2018, 0x2019, 0x201C,
    0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x2022, 0x017E, 0x0178,
];

const MACROMAN_80: [u16; 128] = [
    0xC4, 0xC5, 0xC7, 0xC9, 0xD1, 0xD6, 0xDC, 0xE1, 0xE0, 0xE2, 0xE4, 0xE3, 0xE5, 0xE7, 0xE9, 0xE8, 0xEA, 0xEB, 0xED, 0xEC, 0xEE, 0xEF, 0xF1, 0xF3, 0xF2, 0xF4, 0xF6,
    0xF5, 0xFA, 0xF9, 0xFB, 0xFC, 0x2020, 0xB0, 0xA2, 0xA3, 0xA7, 0x2022, 0xB6, 0xDF, 0xAE, 0xA9, 0x2122, 0xB4, 0xA8, 0x2260, 0xC6, 0xD8, 0x221E, 0xB1, 0x2264,
    0x2265, 0xA5, 0xB5, 0x2202, 0x2211, 0x220F, 0x3C0, 0x222B, 0xAA, 0xBA, 0x3A9, 0xE6, 0xF8, 0xBF, 0xA1, 0xAC, 0x221A, 0x192, 0x2248, 0x2206, 0xAB, 0xBB, 0x2026,
    0xA0, 0xC0, 0xC3, 0xD5, 0x152, 0x153, 0x2013, 0x2014, 0x201C, 0x201D, 0x2018, 0x2019, 0xF7, 0x25CA, 0xFF, 0x178, 0x2044, 0x20AC, 0x2039, 0x203A, 0xFB01, 0xFB02,
    0x2021, 0xB7, 0x201A, 0x201E, 0x2030, 0xC2, 0xCA, 0xC1, 0xCB, 0xC8, 0xCD, 0xCE, 0xCF, 0xCC, 0xD3, 0xD4, 0xF8FF, 0xD2, 0xDA, 0xDB, 0xD9, 0x131, 0x2C6, 0x2DC,
    0xAF, 0x2D8, 0x2D9, 0x2DA, 0xB8, 0x2DD, 0x2DB, 0x2C7,
];

pub fn winansi_char(c: u8) -> char {
    let u = if (0x80..0xA0).contains(&c) { WINANSI_80[(c - 0x80) as usize] as u32 } else { c as u32 };
    char::from_u32(u).unwrap_or('?')
}

/// CFF standard strings (SID 0–390); also the Adobe glyph names of StandardEncoding.
pub const STD_STRINGS: [&str; 391] = [
    ".notdef", "space", "exclam", "quotedbl", "numbersign", "dollar", "percent", "ampersand", "quoteright", "parenleft", "parenright", "asterisk", "plus", "comma",
    "hyphen", "period", "slash", "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "colon", "semicolon", "less", "equal", "greater",
    "question", "at", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
    "bracketleft", "backslash", "bracketright", "asciicircum", "underscore", "quoteleft", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n",
    "o", "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "braceleft", "bar", "braceright", "asciitilde", "exclamdown", "cent", "sterling", "fraction",
    "yen", "florin", "section", "currency", "quotesingle", "quotedblleft", "guillemotleft", "guilsinglleft", "guilsinglright", "fi", "fl", "endash", "dagger",
    "daggerdbl", "periodcentered", "paragraph", "bullet", "quotesinglbase", "quotedblbase", "quotedblright", "guillemotright", "ellipsis", "perthousand",
    "questiondown", "grave", "acute", "circumflex", "tilde", "macron", "breve", "dotaccent", "dieresis", "ring", "cedilla", "hungarumlaut", "ogonek", "caron",
    "emdash", "AE", "ordfeminine", "Lslash", "Oslash", "OE", "ordmasculine", "ae", "dotlessi", "lslash", "oslash", "oe", "germandbls", "onesuperior",
    "logicalnot", "mu", "trademark", "Eth", "onehalf", "plusminus", "Thorn", "onequarter", "divide", "brokenbar", "degree", "thorn", "threequarters",
    "twosuperior", "registered", "minus", "eth", "multiply", "threesuperior", "copyright", "Aacute", "Acircumflex", "Adieresis", "Agrave", "Aring", "Atilde",
    "Ccedilla", "Eacute", "Ecircumflex", "Edieresis", "Egrave", "Iacute", "Icircumflex", "Idieresis", "Igrave", "Ntilde", "Oacute", "Ocircumflex", "Odieresis",
    "Ograve", "Otilde", "Scaron", "Uacute", "Ucircumflex", "Udieresis", "Ugrave", "Yacute", "Ydieresis", "Zcaron", "aacute", "acircumflex", "adieresis",
    "agrave", "aring", "atilde", "ccedilla", "eacute", "ecircumflex", "edieresis", "egrave", "iacute", "icircumflex", "idieresis", "igrave", "ntilde", "oacute",
    "ocircumflex", "odieresis", "ograve", "otilde", "scaron", "uacute", "ucircumflex", "udieresis", "ugrave", "yacute", "ydieresis", "zcaron", "exclamsmall",
    "Hungarumlautsmall", "dollaroldstyle", "dollarsuperior", "ampersandsmall", "Acutesmall", "parenleftsuperior", "parenrightsuperior", "twodotenleader",
    "onedotenleader", "zerooldstyle", "oneoldstyle", "twooldstyle", "threeoldstyle", "fouroldstyle", "fiveoldstyle", "sixoldstyle", "sevenoldstyle",
    "eightoldstyle", "nineoldstyle", "commasuperior", "threequartersemdash", "periodsuperior", "questionsmall", "asuperior", "bsuperior", "centsuperior",
    "dsuperior", "esuperior", "isuperior", "lsuperior", "msuperior", "nsuperior", "osuperior", "rsuperior", "ssuperior", "tsuperior", "ff", "ffi", "ffl",
    "parenleftinferior", "parenrightinferior", "Circumflexsmall", "hyphensuperior", "Gravesmall", "Asmall", "Bsmall", "Csmall", "Dsmall", "Esmall", "Fsmall",
    "Gsmall", "Hsmall", "Ismall", "Jsmall", "Ksmall", "Lsmall", "Msmall", "Nsmall", "Osmall", "Psmall", "Qsmall", "Rsmall", "Ssmall", "Tsmall", "Usmall",
    "Vsmall", "Wsmall", "Xsmall", "Ysmall", "Zsmall", "colonmonetary", "onefitted", "rupiah", "Tildesmall", "exclamdownsmall", "centoldstyle", "Lslashsmall",
    "Scaronsmall", "Zcaronsmall", "Dieresissmall", "Brevesmall", "Caronsmall", "Dotaccentsmall", "Macronsmall", "figuredash", "hypheninferior", "Ogoneksmall",
    "Ringsmall", "Cedillasmall", "questiondownsmall", "oneeighth", "threeeighths", "fiveeighths", "seveneighths", "onethird", "twothirds", "zerosuperior",
    "foursuperior", "fivesuperior", "sixsuperior", "sevensuperior", "eightsuperior", "ninesuperior", "zeroinferior", "oneinferior", "twoinferior",
    "threeinferior", "fourinferior", "fiveinferior", "sixinferior", "seveninferior", "eightinferior", "nineinferior", "centinferior", "dollarinferior",
    "periodinferior", "commainferior", "Agravesmall", "Aacutesmall", "Acircumflexsmall", "Atildesmall", "Adieresissmall", "Aringsmall", "AEsmall",
    "Ccedillasmall", "Egravesmall", "Eacutesmall", "Ecircumflexsmall", "Edieresissmall", "Igravesmall", "Iacutesmall", "Icircumflexsmall", "Idieresissmall",
    "Ethsmall", "Ntildesmall", "Ogravesmall", "Oacutesmall", "Ocircumflexsmall", "Otildesmall", "Odieresissmall", "OEsmall", "Oslashsmall", "Ugravesmall",
    "Uacutesmall", "Ucircumflexsmall", "Udieresissmall", "Yacutesmall", "Thornsmall", "Ydieresissmall", "001.000", "001.001", "001.002", "001.003", "Black",
    "Bold", "Book", "Light", "Medium", "Regular", "Roman", "Semibold",
];

/// StandardEncoding as code → SID.
pub fn std_enc_sid(code: u8) -> u16 {
    match code {
        0x20..=0x7E => code as u16 - 31,
        0xA1..=0xAF => code as u16 - 0xA1 + 96,
        0xB1..=0xB4 => code as u16 - 0xB1 + 111,
        0xB6..=0xBD => code as u16 - 0xB6 + 115,
        0xBF => 123,
        0xC1..=0xC8 => code as u16 - 0xC1 + 124,
        0xCA..=0xCB => code as u16 - 0xCA + 132,
        0xCD..=0xCF => code as u16 - 0xCD + 134,
        0xD0 => 137,
        0xE1 => 138,
        0xE3 => 139,
        0xE8..=0xEB => code as u16 - 0xE8 + 140,
        0xF1 => 144,
        0xF5 => 145,
        0xF8..=0xFB => code as u16 - 0xF8 + 146,
        _ => 0,
    }
}

/// Unicode values of the standard strings 1..=228 plus common extras.
const AGL_EXTRA: &[(&str, u32)] = &[
    ("quoteright", 0x2019), ("quoteleft", 0x2018), ("exclamdown", 0xA1), ("cent", 0xA2), ("sterling", 0xA3), ("fraction", 0x2044), ("yen", 0xA5),
    ("florin", 0x192), ("section", 0xA7), ("currency", 0xA4), ("quotesingle", 0x27), ("quotedblleft", 0x201C), ("guillemotleft", 0xAB),
    ("guilsinglleft", 0x2039), ("guilsinglright", 0x203A), ("fi", 0xFB01), ("fl", 0xFB02), ("endash", 0x2013), ("dagger", 0x2020), ("daggerdbl", 0x2021),
    ("periodcentered", 0xB7), ("paragraph", 0xB6), ("bullet", 0x2022), ("quotesinglbase", 0x201A), ("quotedblbase", 0x201E), ("quotedblright", 0x201D),
    ("guillemotright", 0xBB), ("ellipsis", 0x2026), ("perthousand", 0x2030), ("questiondown", 0xBF), ("grave", 0x60), ("acute", 0xB4), ("circumflex", 0x2C6),
    ("tilde", 0x2DC), ("macron", 0xAF), ("breve", 0x2D8), ("dotaccent", 0x2D9), ("dieresis", 0xA8), ("ring", 0x2DA), ("cedilla", 0xB8), ("hungarumlaut", 0x2DD),
    ("ogonek", 0x2DB), ("caron", 0x2C7), ("emdash", 0x2014), ("AE", 0xC6), ("ordfeminine", 0xAA), ("Lslash", 0x141), ("Oslash", 0xD8), ("OE", 0x152),
    ("ordmasculine", 0xBA), ("ae", 0xE6), ("dotlessi", 0x131), ("lslash", 0x142), ("oslash", 0xF8), ("oe", 0x153), ("germandbls", 0xDF), ("onesuperior", 0xB9),
    ("logicalnot", 0xAC), ("mu", 0xB5), ("trademark", 0x2122), ("Eth", 0xD0), ("onehalf", 0xBD), ("plusminus", 0xB1), ("Thorn", 0xDE), ("onequarter", 0xBC),
    ("divide", 0xF7), ("brokenbar", 0xA6), ("degree", 0xB0), ("thorn", 0xFE), ("threequarters", 0xBE), ("twosuperior", 0xB2), ("registered", 0xAE),
    ("minus", 0x2212), ("eth", 0xF0), ("multiply", 0xD7), ("threesuperior", 0xB3), ("copyright", 0xA9), ("Aacute", 0xC1), ("Acircumflex", 0xC2),
    ("Adieresis", 0xC4), ("Agrave", 0xC0), ("Aring", 0xC5), ("Atilde", 0xC3), ("Ccedilla", 0xC7), ("Eacute", 0xC9), ("Ecircumflex", 0xCA), ("Edieresis", 0xCB),
    ("Egrave", 0xC8), ("Iacute", 0xCD), ("Icircumflex", 0xCE), ("Idieresis", 0xCF), ("Igrave", 0xCC), ("Ntilde", 0xD1), ("Oacute", 0xD3), ("Ocircumflex", 0xD4),
    ("Odieresis", 0xD6), ("Ograve", 0xD2), ("Otilde", 0xD5), ("Scaron", 0x160), ("Uacute", 0xDA), ("Ucircumflex", 0xDB), ("Udieresis", 0xDC), ("Ugrave", 0xD9),
    ("Yacute", 0xDD), ("Ydieresis", 0x178), ("Zcaron", 0x17D), ("aacute", 0xE1), ("acircumflex", 0xE2), ("adieresis", 0xE4), ("agrave", 0xE0), ("aring", 0xE5),
    ("atilde", 0xE3), ("ccedilla", 0xE7), ("eacute", 0xE9), ("ecircumflex", 0xEA), ("edieresis", 0xEB), ("egrave", 0xE8), ("iacute", 0xED), ("icircumflex", 0xEE),
    ("idieresis", 0xEF), ("igrave", 0xEC), ("ntilde", 0xF1), ("oacute", 0xF3), ("ocircumflex", 0xF4), ("odieresis", 0xF6), ("ograve", 0xF2), ("otilde", 0xF5),
    ("scaron", 0x161), ("uacute", 0xFA), ("ucircumflex", 0xFB), ("udieresis", 0xFC), ("ugrave", 0xF9), ("yacute", 0xFD), ("ydieresis", 0xFF), ("zcaron", 0x17E),
    ("ff", 0xFB00), ("ffi", 0xFB03), ("ffl", 0xFB04), ("Euro", 0x20AC), ("nbspace", 0xA0), ("sfthyphen", 0xAD), ("space", 0x20), ("hyphen", 0x2D),
    ("Alpha", 0x391), ("Beta", 0x392), ("Gamma", 0x393), ("Delta", 0x394), ("Epsilon", 0x395), ("Zeta", 0x396), ("Eta", 0x397), ("Theta", 0x398),
    ("Iota", 0x399), ("Kappa", 0x39A), ("Lambda", 0x39B), ("Mu", 0x39C), ("Nu", 0x39D), ("Xi", 0x39E), ("Omicron", 0x39F), ("Pi", 0x3A0), ("Rho", 0x3A1),
    ("Sigma", 0x3A3), ("Tau", 0x3A4), ("Upsilon", 0x3A5), ("Phi", 0x3A6), ("Chi", 0x3A7), ("Psi", 0x3A8), ("Omega", 0x3A9), ("alpha", 0x3B1), ("beta", 0x3B2),
    ("gamma", 0x3B3), ("delta", 0x3B4), ("epsilon", 0x3B5), ("zeta", 0x3B6), ("eta", 0x3B7), ("theta", 0x3B8), ("iota", 0x3B9), ("kappa", 0x3BA),
    ("lambda", 0x3BB), ("nu", 0x3BD), ("xi", 0x3BE), ("omicron", 0x3BF), ("pi", 0x3C0), ("rho", 0x3C1), ("sigma", 0x3C3), ("tau", 0x3C4), ("upsilon", 0x3C5),
    ("phi", 0x3C6), ("chi", 0x3C7), ("psi", 0x3C8), ("omega", 0x3C9), ("infinity", 0x221E), ("notequal", 0x2260), ("lessequal", 0x2264),
    ("greaterequal", 0x2265), ("approxequal", 0x2248), ("partialdiff", 0x2202), ("summation", 0x2211), ("product", 0x220F), ("integral", 0x222B),
    ("radical", 0x221A), ("arrowright", 0x2192), ("arrowleft", 0x2190), ("arrowup", 0x2191), ("arrowdown", 0x2193), ("lozenge", 0x25CA),
    ("Aogonek", 0x104), ("aogonek", 0x105), ("Cacute", 0x106), ("cacute", 0x107), ("Ccaron", 0x10C), ("ccaron", 0x10D), ("Eogonek", 0x118), ("eogonek", 0x119),
    ("Ecaron", 0x11A), ("ecaron", 0x11B), ("Nacute", 0x143), ("nacute", 0x144), ("Rcaron", 0x158), ("rcaron", 0x159), ("Sacute", 0x15A), ("sacute", 0x15B),
    ("Zacute", 0x179), ("zacute", 0x17A), ("Zdotaccent", 0x17B), ("zdotaccent", 0x17C), ("Gbreve", 0x11E), ("gbreve", 0x11F), ("Idotaccent", 0x130),
    ("Scedilla", 0x15E), ("scedilla", 0x15F), ("Uring", 0x16E), ("uring", 0x16F), ("Dcroat", 0x110), ("dcroat", 0x111), ("ldot", 0x140), ("Ldot", 0x13F),
];

/// Alternative spellings of a glyph name ("A" → "uni0041", "u0041").
fn alt_glyph_names(name: &str) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(u) = name_to_unicode(name) {
        v.push(format!("uni{:04X}", u));
        v.push(format!("u{:04X}", u));
        if let Some(n) = unicode_to_name(u) {
            v.push(String::from(n));
        }
    }
    v
}

pub fn name_to_unicode(name: &str) -> Option<u32> {
    let base = name.split('.').next().unwrap_or(name);
    let base = base.split('_').next().unwrap_or(base);
    if base.len() == 1 {
        return Some(base.as_bytes()[0] as u32);
    }
    for (i, s) in STD_STRINGS.iter().enumerate().take(96).skip(1) {
        if *s == base {
            return Some(match i {
                8 => 0x2019,
                65 => 0x2018,
                _ => (i as u32) + 31,
            });
        }
    }
    if let Some(&(_, u)) = AGL_EXTRA.iter().find(|(n, _)| *n == base) {
        return Some(u);
    }
    let hex = |s: &str| u32::from_str_radix(s, 16).ok();
    if let Some(h) = base.strip_prefix("uni") {
        if h.len() >= 4 {
            return hex(&h[..4]);
        }
    }
    if let Some(h) = base.strip_prefix('u') {
        if (4..=6).contains(&h.len()) {
            return hex(h);
        }
    }
    None
}

pub fn unicode_to_name(u: u32) -> Option<&'static str> {
    if (0x21..0x7F).contains(&u) && u != 0x27 && u != 0x60 {
        return Some(STD_STRINGS[(u - 31) as usize]);
    }
    if u == 0x20 {
        return Some("space");
    }
    AGL_EXTRA.iter().find(|(_, v)| *v == u).map(|(n, _)| *n)
}

#[derive(Clone, Copy, PartialEq)]
pub enum BaseEnc {
    Standard,
    WinAnsi,
    MacRoman,
    MacExpert,
    Builtin,
}

fn base_names(enc: BaseEnc) -> Vec<Option<String>> {
    (0..256u32)
        .map(|c| match enc {
            BaseEnc::Standard => {
                let sid = std_enc_sid(c as u8);
                if sid == 0 {
                    None
                } else {
                    Some(String::from(STD_STRINGS[sid as usize]))
                }
            }
            BaseEnc::WinAnsi | BaseEnc::MacRoman => {
                let u = base_unicode(enc, c as u8);
                if c < 0x20 {
                    return None;
                }
                unicode_to_name(u).map(String::from)
            }
            _ => None,
        })
        .collect()
}

fn base_unicode(enc: BaseEnc, c: u8) -> u32 {
    match enc {
        BaseEnc::MacRoman if c >= 0x80 => MACROMAN_80[(c - 0x80) as usize] as u32,
        BaseEnc::Standard => {
            let sid = std_enc_sid(c);
            if sid == 0 {
                c as u32
            } else {
                name_to_unicode(STD_STRINGS[sid as usize]).unwrap_or(c as u32)
            }
        }
        _ => winansi_char(c) as u32,
    }
}

// ───────────────────────────── byte readers ─────────────────────────────

#[inline]
fn u8_at(d: &[u8], p: usize) -> u32 {
    *d.get(p).unwrap_or(&0) as u32
}
#[inline]
fn u16_at(d: &[u8], p: usize) -> u32 {
    (u8_at(d, p) << 8) | u8_at(d, p + 1)
}
#[inline]
fn i16_at(d: &[u8], p: usize) -> i32 {
    u16_at(d, p) as u16 as i16 as i32
}
#[inline]
fn u32_at(d: &[u8], p: usize) -> u32 {
    (u16_at(d, p) << 16) | u16_at(d, p + 2)
}

// ───────────────────────────── CMaps ─────────────────────────────

#[derive(Default)]
pub struct CMap {
    /// Codespace ranges `(bytes, lo, hi)`.
    ranges: Vec<(usize, u32, u32)>,
    cid: Vec<(u32, u32, u32)>,
    pub uni: BTreeMap<u32, String>,
    identity: bool,
    /// Predefined Unicode CMap (codes are UCS-2).
    pub ucs2: bool,
}

fn bytes_to_u32(b: &[u8]) -> u32 {
    b.iter().take(4).fold(0u32, |a, &x| (a << 8) | x as u32)
}

fn utf16_string(b: &[u8]) -> String {
    if b.len() == 1 {
        return String::from(char::from_u32(b[0] as u32).unwrap_or('?'));
    }
    let units: Vec<u16> = b.chunks(2).filter(|c| c.len() == 2).map(|c| ((c[0] as u16) << 8) | c[1] as u16).collect();
    char::decode_utf16(units.into_iter()).map(|r| r.unwrap_or('\u{FFFD}')).collect()
}

impl CMap {
    pub fn identity() -> CMap {
        CMap { identity: true, ranges: vec![(2, 0, 0xFFFF)], ..CMap::default() }
    }

    pub fn predefined(name: &str) -> CMap {
        let mut c = CMap::identity();
        if name.starts_with("Uni") && (name.contains("UCS2") || name.contains("UTF16")) {
            c.ucs2 = true;
        }
        c
    }

    pub fn parse(data: &[u8]) -> CMap {
        let mut c = CMap::default();
        let mut lx = Lexer::new(data, 0);
        lx.refs = false;
        let mut ops: Vec<Obj> = Vec::new();
        loop {
            let t = lx.next();
            match t {
                Tok::Eof => break,
                Tok::Kw(k) => {
                    match k {
                        b"endcodespacerange" => {
                            for p in ops.chunks(2) {
                                if let (Some(a), Some(b)) = (p[0].as_str(), p.get(1).and_then(|x| x.as_str())) {
                                    c.ranges.push((a.len().clamp(1, 4), bytes_to_u32(a), bytes_to_u32(b)));
                                }
                            }
                        }
                        b"endcidrange" => {
                            for p in ops.chunks(3) {
                                if p.len() == 3 {
                                    if let (Some(a), Some(b), Some(v)) = (p[0].as_str(), p[1].as_str(), p[2].as_int()) {
                                        c.cid.push((bytes_to_u32(a), bytes_to_u32(b), v as u32));
                                    }
                                }
                            }
                        }
                        b"endcidchar" => {
                            for p in ops.chunks(2) {
                                if let (Some(a), Some(v)) = (p[0].as_str(), p.get(1).and_then(|x| x.as_int())) {
                                    let k = bytes_to_u32(a);
                                    c.cid.push((k, k, v as u32));
                                }
                            }
                        }
                        b"endbfchar" => {
                            for p in ops.chunks(2) {
                                if let (Some(a), Some(v)) = (p[0].as_str(), p.get(1)) {
                                    let s = match v {
                                        Obj::Str(b) => utf16_string(b),
                                        Obj::Name(n) => name_to_unicode(n).and_then(char::from_u32).map(String::from).unwrap_or_default(),
                                        _ => continue,
                                    };
                                    c.uni.insert(bytes_to_u32(a), s);
                                }
                            }
                        }
                        b"endbfrange" => {
                            for p in ops.chunks(3) {
                                if p.len() < 3 {
                                    continue;
                                }
                                let (Some(a), Some(b)) = (p[0].as_str(), p[1].as_str()) else {
                                    continue;
                                };
                                let lo = bytes_to_u32(a);
                                let hi = bytes_to_u32(b).min(lo.saturating_add(0xFFFF));
                                match &p[2] {
                                    Obj::Str(dst) => {
                                        let mut d = dst.clone();
                                        for code in lo..=hi {
                                            c.uni.insert(code, utf16_string(&d));
                                            // Increment the last byte (with carry into the one before).
                                            if let Some(last) = d.last_mut() {
                                                let (v, carry) = last.overflowing_add(1);
                                                *last = v;
                                                if carry && d.len() >= 2 {
                                                    let n = d.len();
                                                    d[n - 2] = d[n - 2].wrapping_add(1);
                                                }
                                            }
                                        }
                                    }
                                    Obj::Arr(arr) => {
                                        for (i, v) in arr.iter().enumerate() {
                                            if let Some(b) = v.as_str() {
                                                c.uni.insert(lo + i as u32, utf16_string(b));
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        b"usecmap" => {
                            if let Some(Obj::Name(n)) = ops.last() {
                                if n.starts_with("Identity") {
                                    c.identity = true;
                                }
                            }
                        }
                        _ => {}
                    }
                    ops.clear();
                }
                Tok::AOpen => {
                    let o = super::parse_obj(&mut lx, Tok::AOpen, 0);
                    ops.push(o);
                }
                Tok::DOpen => {
                    let _ = super::parse_obj(&mut lx, Tok::DOpen, 0);
                }
                other => {
                    let o = super::parse_obj(&mut lx, other, 0);
                    ops.push(o);
                    if ops.len() > 30000 {
                        ops.clear();
                    }
                }
            }
        }
        if c.ranges.is_empty() {
            c.ranges.push((2, 0, 0xFFFF));
        }
        c
    }

    /// Reads one character code from `s[i..]`: `(code, byte length)`.
    pub fn next_code(&self, s: &[u8], i: usize) -> (u32, usize) {
        for n in 1..=4usize {
            if i + n > s.len() {
                break;
            }
            let v = bytes_to_u32(&s[i..i + n]);
            for &(len, lo, hi) in &self.ranges {
                if len == n && v >= lo && v <= hi {
                    return (v, n);
                }
            }
        }
        // Fallback: the shortest declared length.
        let n = self.ranges.iter().map(|r| r.0).min().unwrap_or(1).min(s.len() - i).max(1);
        (bytes_to_u32(&s[i..i + n]), n)
    }

    pub fn cid_of(&self, code: u32) -> u32 {
        for &(lo, hi, base) in self.cid.iter().rev() {
            if code >= lo && code <= hi {
                return base + (code - lo);
            }
        }
        if self.identity || self.cid.is_empty() {
            code
        } else {
            0
        }
    }
}

// ───────────────────────────── TrueType ─────────────────────────────

pub struct TrueType {
    data: Vec<u8>,
    pub upem: f32,
    loca: Vec<u32>,
    glyf: usize,
    glyf_end: usize,
    cmaps: Vec<(u16, u16, usize)>,
    post: BTreeMap<String, u16>,
}

fn sfnt_table(d: &[u8], base: usize, tag: &[u8; 4]) -> Option<(usize, usize)> {
    let n = u16_at(d, base + 4) as usize;
    for i in 0..n.min(256) {
        let r = base + 12 + i * 16;
        if r + 16 > d.len() {
            break;
        }
        if &d[r..r + 4] == tag {
            let off = u32_at(d, r + 8) as usize;
            let len = u32_at(d, r + 12) as usize;
            if off <= d.len() {
                return Some((off, len.min(d.len() - off)));
            }
        }
    }
    None
}

impl TrueType {
    pub fn parse(data: Vec<u8>) -> Option<TrueType> {
        let base = if data.starts_with(b"ttcf") { u32_at(&data, 12) as usize } else { 0 };
        let (head, _) = sfnt_table(&data, base, b"head")?;
        let upem = (u16_at(&data, head + 18) as f32).max(16.0);
        let long_loca = i16_at(&data, head + 50) != 0;
        let (maxp, _) = sfnt_table(&data, base, b"maxp")?;
        let ng = u16_at(&data, maxp + 4) as usize;
        let (loca_off, loca_len) = sfnt_table(&data, base, b"loca")?;
        let (glyf, glyf_len) = sfnt_table(&data, base, b"glyf")?;
        let mut loca = Vec::with_capacity(ng + 1);
        for i in 0..=ng {
            let v = if long_loca {
                if i * 4 + 4 > loca_len {
                    break;
                }
                u32_at(&data, loca_off + i * 4)
            } else {
                if i * 2 + 2 > loca_len {
                    break;
                }
                u16_at(&data, loca_off + i * 2) * 2
            };
            loca.push(v);
        }
        let mut cmaps = Vec::new();
        if let Some((cm, _)) = sfnt_table(&data, base, b"cmap") {
            let n = u16_at(&data, cm + 2) as usize;
            for i in 0..n.min(64) {
                let r = cm + 4 + i * 8;
                cmaps.push((u16_at(&data, r) as u16, u16_at(&data, r + 2) as u16, cm + u32_at(&data, r + 4) as usize));
            }
        }
        let mut post = BTreeMap::new();
        if let Some((po, plen)) = sfnt_table(&data, base, b"post") {
            if u32_at(&data, po) == 0x0002_0000 {
                let n = u16_at(&data, po + 32) as usize;
                let mut names: Vec<String> = Vec::new();
                let mut p = po + 34 + n * 2;
                let end = po + plen;
                while p < end && p < data.len() {
                    let l = data[p] as usize;
                    p += 1;
                    let s: String = data[p..(p + l).min(data.len())].iter().map(|&c| c as char).collect();
                    names.push(s);
                    p += l;
                }
                for g in 0..n {
                    let idx = u16_at(&data, po + 34 + g * 2) as usize;
                    let name = if idx >= 258 {
                        names.get(idx - 258).cloned()
                    } else if (3..=97).contains(&idx) {
                        let ch = (idx as u32 - 3 + 0x20) as u8;
                        match ch {
                            0x20 => Some(String::from("space")),
                            0x27 => Some(String::from("quotesingle")),
                            0x60 => Some(String::from("grave")),
                            c => Some(String::from(STD_STRINGS[(c as u32 - 31) as usize])),
                        }
                    } else {
                        None
                    };
                    if let Some(nm) = name {
                        post.entry(nm).or_insert(g as u16);
                    }
                }
            }
        }
        Some(TrueType { data, upem, loca, glyf, glyf_end: glyf + glyf_len, cmaps, post })
    }

    pub fn has_cmap(&self, pid: u16, eid: u16) -> bool {
        self.cmaps.iter().any(|c| c.0 == pid && c.1 == eid)
    }

    pub fn cmap(&self, pid: u16, eid: u16, code: u32) -> Option<u16> {
        let &(_, _, off) = self.cmaps.iter().find(|c| c.0 == pid && c.1 == eid)?;
        let d = &self.data;
        let fmt = u16_at(d, off);
        let g = match fmt {
            0 => {
                if code < 256 {
                    u8_at(d, off + 6 + code as usize)
                } else {
                    0
                }
            }
            4 => {
                if code > 0xFFFF {
                    return None;
                }
                let segx2 = u16_at(d, off + 6) as usize;
                let ends = off + 14;
                let starts = ends + segx2 + 2;
                let deltas = starts + segx2;
                let ranges = deltas + segx2;
                let mut res = 0;
                for s in 0..segx2 / 2 {
                    let end = u16_at(d, ends + s * 2);
                    if code > end {
                        continue;
                    }
                    let start = u16_at(d, starts + s * 2);
                    if code < start {
                        break;
                    }
                    let delta = u16_at(d, deltas + s * 2);
                    let ro = u16_at(d, ranges + s * 2) as usize;
                    res = if ro == 0 {
                        (code + delta) & 0xFFFF
                    } else {
                        let p = ranges + s * 2 + ro + (code - start) as usize * 2;
                        let gg = u16_at(d, p);
                        if gg == 0 {
                            0
                        } else {
                            (gg + delta) & 0xFFFF
                        }
                    };
                    break;
                }
                res
            }
            6 => {
                let first = u16_at(d, off + 6);
                let count = u16_at(d, off + 8);
                if code >= first && code < first + count {
                    u16_at(d, off + 10 + (code - first) as usize * 2)
                } else {
                    0
                }
            }
            12 => {
                let n = u32_at(d, off + 12) as usize;
                let mut res = 0;
                for i in 0..n.min(100_000) {
                    let r = off + 16 + i * 12;
                    let s = u32_at(d, r);
                    let e = u32_at(d, r + 4);
                    if code >= s && code <= e {
                        res = u32_at(d, r + 8) + (code - s);
                        break;
                    }
                }
                res
            }
            _ => 0,
        };
        if g == 0 {
            None
        } else {
            Some(g as u16)
        }
    }

    pub fn by_name(&self, name: &str) -> Option<u16> {
        if let Some(&g) = self.post.get(name) {
            return Some(g);
        }
        alt_glyph_names(name).iter().find_map(|n| self.post.get(n.as_str()).copied())
    }

    pub fn num_glyphs(&self) -> usize {
        self.loca.len().saturating_sub(1)
    }

    pub fn outline(&self, gid: u16) -> Vec<Seg> {
        let mut out = Vec::new();
        self.glyph_into(gid, &[1.0, 0.0, 0.0, 1.0, 0.0, 0.0], &mut out, 0);
        out
    }

    fn glyph_into(&self, gid: u16, m: &[f32; 6], out: &mut Vec<Seg>, depth: u32) {
        if depth > 8 {
            return;
        }
        let g = gid as usize;
        if g + 1 >= self.loca.len() {
            return;
        }
        let start = self.glyf + self.loca[g] as usize;
        let end = self.glyf + self.loca[g + 1] as usize;
        if end <= start || end > self.glyf_end || end > self.data.len() {
            return;
        }
        let d = &self.data[..end];
        let nc = i16_at(d, start);
        let tf = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        if nc >= 0 {
            let nc = nc as usize;
            let mut ends = Vec::with_capacity(nc);
            for i in 0..nc {
                ends.push(u16_at(d, start + 10 + i * 2) as usize);
            }
            let npts = ends.last().map(|e| e + 1).unwrap_or(0);
            if npts == 0 || npts > 20000 {
                return;
            }
            let ilen = u16_at(d, start + 10 + nc * 2) as usize;
            let mut p = start + 12 + nc * 2 + ilen;
            let mut flags = Vec::with_capacity(npts);
            while flags.len() < npts && p < end {
                let f = d[p];
                p += 1;
                flags.push(f);
                if f & 8 != 0 && p < end {
                    let r = d[p];
                    p += 1;
                    for _ in 0..r {
                        if flags.len() < npts {
                            flags.push(f);
                        }
                    }
                }
            }
            while flags.len() < npts {
                flags.push(0);
            }
            let mut xs = Vec::with_capacity(npts);
            let mut v = 0i32;
            for &f in &flags {
                if f & 2 != 0 {
                    let dx = u8_at(d, p) as i32;
                    p += 1;
                    v += if f & 16 != 0 { dx } else { -dx };
                } else if f & 16 == 0 {
                    v += i16_at(d, p);
                    p += 2;
                }
                xs.push(v);
            }
            let mut ys = Vec::with_capacity(npts);
            v = 0;
            for &f in &flags {
                if f & 4 != 0 {
                    let dy = u8_at(d, p) as i32;
                    p += 1;
                    v += if f & 32 != 0 { dy } else { -dy };
                } else if f & 32 == 0 {
                    v += i16_at(d, p);
                    p += 2;
                }
                ys.push(v);
            }
            let mut s = 0usize;
            for &e in &ends {
                if e < s || e >= npts {
                    break;
                }
                let pts: Vec<(f32, f32, bool)> = (s..=e).map(|i| (xs[i] as f32, ys[i] as f32, flags[i] & 1 != 0)).collect();
                s = e + 1;
                quad_contour(&pts, &tf, out);
            }
        } else {
            let mut p = start + 10;
            loop {
                if p + 4 > end {
                    break;
                }
                let flags = u16_at(d, p);
                let cg = u16_at(d, p + 2) as u16;
                p += 4;
                let (a1, a2) = if flags & 1 != 0 {
                    let r = (i16_at(d, p), i16_at(d, p + 2));
                    p += 4;
                    r
                } else {
                    let r = (u8_at(d, p) as u8 as i8 as i32, u8_at(d, p + 1) as u8 as i8 as i32);
                    p += 2;
                    r
                };
                let f2 = |q: usize| i16_at(d, q) as f32 / 16384.0;
                let (mut a, mut b, mut c, mut dd) = (1.0, 0.0, 0.0, 1.0);
                if flags & 8 != 0 {
                    a = f2(p);
                    dd = a;
                    p += 2;
                } else if flags & 0x40 != 0 {
                    a = f2(p);
                    dd = f2(p + 2);
                    p += 4;
                } else if flags & 0x80 != 0 {
                    a = f2(p);
                    b = f2(p + 2);
                    c = f2(p + 4);
                    dd = f2(p + 6);
                    p += 8;
                }
                let (dx, dy) = if flags & 2 != 0 { (a1 as f32, a2 as f32) } else { (0.0, 0.0) };
                // Component matrix composed with the parent: m ∘ [a b c d dx dy].
                let cm = [
                    m[0] * a + m[2] * b,
                    m[1] * a + m[3] * b,
                    m[0] * c + m[2] * dd,
                    m[1] * c + m[3] * dd,
                    m[0] * dx + m[2] * dy + m[4],
                    m[1] * dx + m[3] * dy + m[5],
                ];
                self.glyph_into(cg, &cm, out, depth + 1);
                if flags & 0x20 == 0 {
                    break;
                }
            }
        }
    }
}

fn quad_contour(pts: &[(f32, f32, bool)], tf: &dyn Fn(f32, f32) -> (f32, f32), out: &mut Vec<Seg>) {
    let n = pts.len();
    if n < 2 {
        return;
    }
    // Start at an on-curve point (or the midpoint of the first two off-curve points).
    let first_on = pts.iter().position(|p| p.2);
    let (start, sx, sy) = match first_on {
        Some(i) => (i, pts[i].0, pts[i].1),
        None => (0, (pts[0].0 + pts[1].0) / 2.0, (pts[0].1 + pts[1].1) / 2.0),
    };
    let (x0, y0) = tf(sx, sy);
    out.push(Seg::M(x0, y0));
    let mut ctrl: Option<(f32, f32)> = None;
    for k in 1..=n {
        let p = pts[(start + k) % n];
        if p.2 {
            let (x, y) = tf(p.0, p.1);
            match ctrl.take() {
                Some((cx, cy)) => {
                    let (cx, cy) = tf(cx, cy);
                    out.push(Seg::Q(cx, cy, x, y));
                }
                None => out.push(Seg::L(x, y)),
            }
        } else {
            if let Some((cx, cy)) = ctrl {
                let mx = (cx + p.0) / 2.0;
                let my = (cy + p.1) / 2.0;
                let (tcx, tcy) = tf(cx, cy);
                let (tmx, tmy) = tf(mx, my);
                out.push(Seg::Q(tcx, tcy, tmx, tmy));
            }
            ctrl = Some((p.0, p.1));
        }
    }
    if let Some((cx, cy)) = ctrl {
        let (tcx, tcy) = tf(cx, cy);
        out.push(Seg::Q(tcx, tcy, x0, y0));
    }
    out.push(Seg::Z);
}

// ───────────────────────────── CFF ─────────────────────────────

pub struct Cff {
    data: Vec<u8>,
    cs: Vec<(usize, usize)>,
    gsubrs: Vec<(usize, usize)>,
    lsubrs: Vec<Vec<(usize, usize)>>,
    fdsel: Vec<u8>,
    /// gid → SID (name-keyed) or CID (CID-keyed).
    charset: Vec<u16>,
    strings: Vec<(usize, usize)>,
    pub cid: bool,
    enc: [u16; 256],
    pub matrix: [f32; 6],
    names: RefCell<Option<BTreeMap<String, u16>>>,
}

fn cff_index(d: &[u8], off: usize) -> (Vec<(usize, usize)>, usize) {
    let count = u16_at(d, off) as usize;
    if count == 0 || off + 3 > d.len() {
        return (Vec::new(), off + 2);
    }
    let osz = u8_at(d, off + 2) as usize;
    if !(1..=4).contains(&osz) {
        return (Vec::new(), d.len());
    }
    let rd = |i: usize| -> usize {
        let mut v = 0usize;
        for k in 0..osz {
            v = (v << 8) | u8_at(d, off + 3 + i * osz + k) as usize;
        }
        v
    };
    let base = off + 3 + (count + 1) * osz - 1;
    let mut v = Vec::with_capacity(count);
    for i in 0..count {
        let a = (base + rd(i)).min(d.len());
        let b = (base + rd(i + 1)).min(d.len()).max(a);
        v.push((a, b));
    }
    let end = (base + rd(count)).min(d.len());
    (v, end)
}

fn cff_dict(d: &[u8], (s, e): (usize, usize)) -> Vec<(u16, Vec<f32>)> {
    let mut out = Vec::new();
    let mut ops: Vec<f32> = Vec::new();
    let mut p = s;
    let e = e.min(d.len());
    while p < e {
        let b = d[p];
        p += 1;
        match b {
            0..=21 => {
                let op = if b == 12 {
                    let x = u8_at(d, p) as u16;
                    p += 1;
                    1200 + x
                } else {
                    b as u16
                };
                out.push((op, core::mem::take(&mut ops)));
            }
            28 => {
                ops.push(i16_at(d, p) as f32);
                p += 2;
            }
            29 => {
                ops.push(u32_at(d, p) as i32 as f32);
                p += 4;
            }
            30 => {
                let mut s = String::new();
                'outer: while p < e {
                    let byte = d[p];
                    p += 1;
                    for nib in [byte >> 4, byte & 15] {
                        match nib {
                            0..=9 => s.push((b'0' + nib) as char),
                            0xA => s.push('.'),
                            0xB => s.push('E'),
                            0xC => s.push_str("E-"),
                            0xE => s.push('-'),
                            0xF => break 'outer,
                            _ => {}
                        }
                    }
                }
                ops.push(parse_real(&s));
            }
            32..=246 => ops.push(b as f32 - 139.0),
            247..=250 => {
                ops.push(((b as f32 - 247.0) * 256.0) + u8_at(d, p) as f32 + 108.0);
                p += 1;
            }
            251..=254 => {
                ops.push(-((b as f32 - 251.0) * 256.0) - u8_at(d, p) as f32 - 108.0);
                p += 1;
            }
            _ => {}
        }
    }
    out
}

fn parse_real(s: &str) -> f32 {
    let (mant, exp) = match s.find('E') {
        Some(i) => (&s[..i], s[i + 1..].parse::<i32>().unwrap_or(0)),
        None => (s, 0),
    };
    let mut v = 0.0f64;
    let mut neg = false;
    let mut frac = false;
    let mut scale = 1.0f64;
    for c in mant.chars() {
        match c {
            '-' => neg = true,
            '.' => frac = true,
            d if d.is_ascii_digit() => {
                let dv = (d as u8 - b'0') as f64;
                if frac {
                    scale *= 0.1;
                    v += dv * scale;
                } else {
                    v = v * 10.0 + dv;
                }
            }
            _ => {}
        }
    }
    let mut e = exp;
    while e > 0 {
        v *= 10.0;
        e -= 1;
    }
    while e < 0 {
        v *= 0.1;
        e += 1;
    }
    (if neg { -v } else { v }) as f32
}

fn dict_get<'a>(d: &'a [(u16, Vec<f32>)], op: u16) -> Option<&'a [f32]> {
    d.iter().find(|(o, _)| *o == op).map(|(_, v)| v.as_slice())
}

impl Cff {
    pub fn parse(data: Vec<u8>) -> Option<Cff> {
        // OpenType wrapper: use its CFF table.
        if data.starts_with(b"OTTO") {
            let (off, len) = sfnt_table(&data, 0, b"CFF ")?;
            return Cff::parse(data[off..off + len].to_vec());
        }
        let d = &data;
        if d.len() < 4 || d[0] != 1 {
            return None;
        }
        let hdr = u8_at(d, 2) as usize;
        let (_names, p1) = cff_index(d, hdr);
        let (tops, p2) = cff_index(d, p1);
        let (strings, p3) = cff_index(d, p2);
        let (gsubrs, _) = cff_index(d, p3);
        let top = cff_dict(d, *tops.first()?);
        let cs_off = dict_get(&top, 17)?.first().copied()? as usize;
        let (cs, _) = cff_index(d, cs_off);
        if cs.is_empty() {
            return None;
        }
        let ng = cs.len();
        let cid = dict_get(&top, 1230).is_some();
        let mut matrix = [0.001, 0.0, 0.0, 0.001, 0.0, 0.0];
        if let Some(m) = dict_get(&top, 1207) {
            if m.len() >= 6 {
                matrix.copy_from_slice(&m[..6]);
            }
        }
        let private_subrs = |pd: Option<&[f32]>| -> Vec<(usize, usize)> {
            let Some(pd) = pd else { return Vec::new() };
            if pd.len() < 2 {
                return Vec::new();
            }
            let (size, off) = (pd[0] as usize, pd[1] as usize);
            let pdict = cff_dict(d, (off, off + size));
            match dict_get(&pdict, 19).and_then(|v| v.first()) {
                Some(&s) => cff_index(d, off + s as usize).0,
                None => Vec::new(),
            }
        };
        let mut lsubrs = Vec::new();
        let mut fdsel = Vec::new();
        if cid {
            if let Some(fa) = dict_get(&top, 1236).and_then(|v| v.first()) {
                let (fds, _) = cff_index(d, *fa as usize);
                for r in fds {
                    let fd = cff_dict(d, r);
                    lsubrs.push(private_subrs(dict_get(&fd, 18)));
                }
            }
            if let Some(fs) = dict_get(&top, 1237).and_then(|v| v.first()) {
                let o = *fs as usize;
                match u8_at(d, o) {
                    0 => fdsel = (0..ng).map(|i| u8_at(d, o + 1 + i) as u8).collect(),
                    3 => {
                        fdsel = vec![0u8; ng];
                        let nr = u16_at(d, o + 1) as usize;
                        for r in 0..nr {
                            let first = u16_at(d, o + 3 + r * 3) as usize;
                            let fd = u8_at(d, o + 5 + r * 3) as u8;
                            let next = u16_at(d, o + 3 + (r + 1) * 3) as usize;
                            for g in first..next.min(ng) {
                                fdsel[g] = fd;
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else {
            lsubrs.push(private_subrs(dict_get(&top, 18)));
        }
        // Charset.
        let cso = dict_get(&top, 15).and_then(|v| v.first()).copied().unwrap_or(0.0) as usize;
        let mut charset = vec![0u16; ng];
        if cso <= 2 {
            for (g, c) in charset.iter_mut().enumerate() {
                *c = g as u16;
            }
        } else {
            let mut p = cso + 1;
            let mut g = 1;
            match u8_at(d, cso) {
                0 => {
                    while g < ng {
                        charset[g] = u16_at(d, p) as u16;
                        p += 2;
                        g += 1;
                    }
                }
                f @ (1 | 2) => {
                    while g < ng && p < d.len() {
                        let first = u16_at(d, p);
                        let left = if f == 1 { u8_at(d, p + 2) } else { u16_at(d, p + 2) };
                        p += if f == 1 { 3 } else { 4 };
                        for k in 0..=left {
                            if g >= ng {
                                break;
                            }
                            charset[g] = (first + k) as u16;
                            g += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut cff = Cff { data: Vec::new(), cs, gsubrs, lsubrs, fdsel, charset, strings, cid, enc: [0u16; 256], matrix, names: RefCell::new(None) };
        // Encoding (name-keyed fonts only).
        if !cid {
            let eo = dict_get(&top, 16).and_then(|v| v.first()).copied().unwrap_or(0.0) as usize;
            let sid_gid = |sid: u16| cff.charset.iter().position(|&s| s == sid).unwrap_or(0) as u16;
            let mut enc = [0u16; 256];
            if eo == 0 {
                for c in 0..256 {
                    let sid = std_enc_sid(c as u8);
                    if sid != 0 {
                        enc[c] = sid_gid(sid);
                    }
                }
            } else if eo > 1 {
                let f = u8_at(d, eo);
                let mut p = eo + 1;
                match f & 0x7F {
                    0 => {
                        let n = u8_at(d, p) as usize;
                        p += 1;
                        for i in 0..n {
                            enc[u8_at(d, p + i) as usize] = (i + 1) as u16;
                        }
                        p += n;
                    }
                    1 => {
                        let nr = u8_at(d, p) as usize;
                        p += 1;
                        let mut g = 1u16;
                        for _ in 0..nr {
                            let first = u8_at(d, p) as usize;
                            let left = u8_at(d, p + 1) as usize;
                            p += 2;
                            for k in 0..=left {
                                if first + k < 256 {
                                    enc[first + k] = g;
                                }
                                g += 1;
                            }
                        }
                    }
                    _ => {}
                }
                if f & 0x80 != 0 {
                    let ns = u8_at(d, p) as usize;
                    p += 1;
                    for i in 0..ns {
                        let code = u8_at(d, p + i * 3) as usize;
                        let sid = u16_at(d, p + i * 3 + 1) as u16;
                        enc[code] = sid_gid(sid);
                    }
                }
            }
            cff.enc = enc;
        }
        cff.data = data;
        Some(cff)
    }

    fn sid_name(&self, sid: u16) -> Option<String> {
        if (sid as usize) < STD_STRINGS.len() {
            return Some(String::from(STD_STRINGS[sid as usize]));
        }
        let (a, b) = *self.strings.get(sid as usize - STD_STRINGS.len())?;
        Some(self.data[a..b].iter().map(|&c| c as char).collect())
    }

    pub fn by_name(&self, name: &str) -> Option<u16> {
        if self.cid {
            return None;
        }
        if self.names.borrow().is_none() {
            let mut m = BTreeMap::new();
            for (g, &sid) in self.charset.iter().enumerate() {
                if let Some(n) = self.sid_name(sid) {
                    m.entry(n).or_insert(g as u16);
                }
            }
            *self.names.borrow_mut() = Some(m);
        }
        let names = self.names.borrow();
        let m = names.as_ref()?;
        if let Some(&g) = m.get(name) {
            return Some(g);
        }
        alt_glyph_names(name).iter().find_map(|n| m.get(n.as_str()).copied())
    }

    pub fn builtin(&self, code: u8) -> u16 {
        self.enc[code as usize]
    }

    pub fn cid_to_gid(&self, cid: u32) -> u16 {
        if !self.cid {
            return cid as u16;
        }
        if (cid as usize) < self.charset.len() && self.charset[cid as usize] as u32 == cid {
            return cid as u16;
        }
        self.charset.iter().position(|&c| c as u32 == cid).unwrap_or(0) as u16
    }

    pub fn num_glyphs(&self) -> usize {
        self.cs.len()
    }

    pub fn outline(&self, gid: u16) -> Vec<Seg> {
        let mut st = T2 { out: Vec::new(), stack: Vec::with_capacity(48), x: 0.0, y: 0.0, nstems: 0, have_width: false, open: false, trans: [0.0; 32], depth: 0 };
        let Some(&(a, b)) = self.cs.get(gid as usize) else {
            return Vec::new();
        };
        let fd = self.fdsel.get(gid as usize).copied().unwrap_or(0) as usize;
        let empty: Vec<(usize, usize)> = Vec::new();
        let ls = self.lsubrs.get(fd).unwrap_or(&empty);
        self.run(&mut st, a, b, ls);
        if st.open {
            st.out.push(Seg::Z);
        }
        st.out
    }

    fn seac(&self, st: &mut T2, adx: f32, ady: f32, bchar: u8, achar: u8) {
        let bg = self.by_name(STD_STRINGS[std_enc_sid(bchar) as usize]).unwrap_or(0);
        let ag = self.by_name(STD_STRINGS[std_enc_sid(achar) as usize]).unwrap_or(0);
        let base = self.outline(bg);
        st.out.extend(base);
        for s in self.outline(ag) {
            st.out.push(match s {
                Seg::M(x, y) => Seg::M(x + adx, y + ady),
                Seg::L(x, y) => Seg::L(x + adx, y + ady),
                Seg::C(a, b, c, d, x, y) => Seg::C(a + adx, b + ady, c + adx, d + ady, x + adx, y + ady),
                Seg::Q(a, b, x, y) => Seg::Q(a + adx, b + ady, x + adx, y + ady),
                Seg::Z => Seg::Z,
            });
        }
    }

    fn run(&self, st: &mut T2, a: usize, b: usize, ls: &[(usize, usize)]) -> bool {
        st.depth += 1;
        if st.depth > 12 {
            st.depth -= 1;
            return true;
        }
        let d = &self.data;
        let mut p = a;
        let bias = |n: usize| -> i32 {
            if n < 1240 {
                107
            } else if n < 33900 {
                1131
            } else {
                32768
            }
        };
        while p < b {
            let v = d[p];
            p += 1;
            match v {
                32..=246 => st.stack.push(v as f32 - 139.0),
                247..=250 => {
                    st.stack.push((v as f32 - 247.0) * 256.0 + u8_at(d, p) as f32 + 108.0);
                    p += 1;
                }
                251..=254 => {
                    st.stack.push(-(v as f32 - 251.0) * 256.0 - u8_at(d, p) as f32 - 108.0);
                    p += 1;
                }
                28 => {
                    st.stack.push(i16_at(d, p) as f32);
                    p += 2;
                }
                255 => {
                    st.stack.push(u32_at(d, p) as i32 as f32 / 65536.0);
                    p += 4;
                }
                1 | 3 | 18 | 23 => {
                    st.width_odd();
                    st.nstems += st.stack.len() / 2;
                    st.stack.clear();
                }
                19 | 20 => {
                    st.width_odd();
                    st.nstems += st.stack.len() / 2;
                    st.stack.clear();
                    p += (st.nstems + 7) / 8;
                }
                21 => {
                    st.width_n(2);
                    let (dx, dy) = (st.stack.first().copied().unwrap_or(0.0), st.stack.get(1).copied().unwrap_or(0.0));
                    st.moveto(st.x + dx, st.y + dy);
                    st.stack.clear();
                }
                22 => {
                    st.width_n(1);
                    let dx = st.stack.first().copied().unwrap_or(0.0);
                    st.moveto(st.x + dx, st.y);
                    st.stack.clear();
                }
                4 => {
                    st.width_n(1);
                    let dy = st.stack.first().copied().unwrap_or(0.0);
                    st.moveto(st.x, st.y + dy);
                    st.stack.clear();
                }
                5 => {
                    let s = core::mem::take(&mut st.stack);
                    for c in s.chunks(2) {
                        if c.len() == 2 {
                            st.lineto(st.x + c[0], st.y + c[1]);
                        }
                    }
                }
                6 | 7 => {
                    let s = core::mem::take(&mut st.stack);
                    let mut horiz = v == 6;
                    for &dv in &s {
                        if horiz {
                            st.lineto(st.x + dv, st.y);
                        } else {
                            st.lineto(st.x, st.y + dv);
                        }
                        horiz = !horiz;
                    }
                }
                8 => {
                    let s = core::mem::take(&mut st.stack);
                    for c in s.chunks(6) {
                        if c.len() == 6 {
                            st.rcurve(c[0], c[1], c[2], c[3], c[4], c[5]);
                        }
                    }
                }
                24 => {
                    let s = core::mem::take(&mut st.stack);
                    let n = s.len();
                    let mut i = 0;
                    while i + 6 <= n.saturating_sub(2) {
                        st.rcurve(s[i], s[i + 1], s[i + 2], s[i + 3], s[i + 4], s[i + 5]);
                        i += 6;
                    }
                    if i + 2 <= n {
                        st.lineto(st.x + s[i], st.y + s[i + 1]);
                    }
                }
                25 => {
                    let s = core::mem::take(&mut st.stack);
                    let n = s.len();
                    let mut i = 0;
                    while i + 2 <= n.saturating_sub(6) {
                        st.lineto(st.x + s[i], st.y + s[i + 1]);
                        i += 2;
                    }
                    if i + 6 <= n {
                        st.rcurve(s[i], s[i + 1], s[i + 2], s[i + 3], s[i + 4], s[i + 5]);
                    }
                }
                26 => {
                    // vvcurveto
                    let s = core::mem::take(&mut st.stack);
                    let mut i = 0;
                    let mut dx1 = 0.0;
                    if s.len() % 4 == 1 {
                        dx1 = s[0];
                        i = 1;
                    }
                    while i + 4 <= s.len() {
                        st.rcurve(dx1, s[i], s[i + 1], s[i + 2], 0.0, s[i + 3]);
                        dx1 = 0.0;
                        i += 4;
                    }
                }
                27 => {
                    // hhcurveto
                    let s = core::mem::take(&mut st.stack);
                    let mut i = 0;
                    let mut dy1 = 0.0;
                    if s.len() % 4 == 1 {
                        dy1 = s[0];
                        i = 1;
                    }
                    while i + 4 <= s.len() {
                        st.rcurve(s[i], dy1, s[i + 1], s[i + 2], s[i + 3], 0.0);
                        dy1 = 0.0;
                        i += 4;
                    }
                }
                30 | 31 => {
                    let s = core::mem::take(&mut st.stack);
                    let mut horiz = v == 31;
                    let mut i = 0;
                    while i + 4 <= s.len() {
                        let extra = if i + 5 == s.len() { s[i + 4] } else { 0.0 };
                        if horiz {
                            st.rcurve(s[i], 0.0, s[i + 1], s[i + 2], extra, s[i + 3]);
                        } else {
                            st.rcurve(0.0, s[i], s[i + 1], s[i + 2], s[i + 3], extra);
                        }
                        horiz = !horiz;
                        i += 4;
                    }
                }
                10 | 29 => {
                    let idx = st.stack.pop().unwrap_or(0.0) as i32;
                    let subrs: &[(usize, usize)] = if v == 10 { ls } else { &self.gsubrs };
                    let i = idx + bias(subrs.len());
                    if i >= 0 && (i as usize) < subrs.len() {
                        let (sa, sb) = subrs[i as usize];
                        if !self.run(st, sa, sb, ls) {
                            st.depth -= 1;
                            return false;
                        }
                    }
                }
                11 => {
                    st.depth -= 1;
                    return true;
                }
                14 => {
                    if st.stack.len() == 5 || st.stack.len() == 4 {
                        let n = st.stack.len();
                        let s = core::mem::take(&mut st.stack);
                        let o = n - 4;
                        if st.open {
                            st.out.push(Seg::Z);
                            st.open = false;
                        }
                        self.seac(st, s[o], s[o + 1], s[o + 2] as u8, s[o + 3] as u8);
                    }
                    if st.open {
                        st.out.push(Seg::Z);
                        st.open = false;
                    }
                    st.depth -= 1;
                    return false;
                }
                12 => {
                    let e = u8_at(d, p);
                    p += 1;
                    let s = &mut st.stack;
                    macro_rules! pop {
                        () => {
                            s.pop().unwrap_or(0.0)
                        };
                    }
                    match e {
                        3 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(if a2 != 0.0 && b2 != 0.0 { 1.0 } else { 0.0 });
                        }
                        4 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(if a2 != 0.0 || b2 != 0.0 { 1.0 } else { 0.0 });
                        }
                        5 => {
                            let a2 = pop!();
                            s.push(if a2 == 0.0 { 1.0 } else { 0.0 });
                        }
                        9 => {
                            let a2 = pop!();
                            s.push(if a2 < 0.0 { -a2 } else { a2 });
                        }
                        10 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(a2 + b2);
                        }
                        11 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(a2 - b2);
                        }
                        12 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(if b2 != 0.0 { a2 / b2 } else { 0.0 });
                        }
                        14 => {
                            let a2 = pop!();
                            s.push(-a2);
                        }
                        15 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(if a2 == b2 { 1.0 } else { 0.0 });
                        }
                        18 => {
                            s.pop();
                        }
                        20 => {
                            let i = pop!() as usize;
                            let val = pop!();
                            if i < 32 {
                                st.trans[i] = val;
                            }
                        }
                        21 => {
                            let i = pop!() as usize;
                            let val = if i < 32 { st.trans[i] } else { 0.0 };
                            st.stack.push(val);
                        }
                        22 => {
                            let v2 = pop!();
                            let v1 = pop!();
                            let s2 = pop!();
                            let s1 = pop!();
                            s.push(if v1 <= v2 { s1 } else { s2 });
                        }
                        23 => s.push(0.5),
                        24 => {
                            let b2 = pop!();
                            let a2 = pop!();
                            s.push(a2 * b2);
                        }
                        26 => {
                            let a2 = pop!();
                            s.push(crate::web::svg::sqrtf(a2));
                        }
                        27 => {
                            let a2 = *s.last().unwrap_or(&0.0);
                            s.push(a2);
                        }
                        28 => {
                            let n = s.len();
                            if n >= 2 {
                                s.swap(n - 1, n - 2);
                            }
                        }
                        29 => {
                            let i = pop!().max(0.0) as usize;
                            let n = s.len();
                            let val = if i < n { s[n - 1 - i] } else { 0.0 };
                            s.push(val);
                        }
                        30 => {
                            let j = pop!() as i64;
                            let n = pop!().max(0.0) as usize;
                            let l = s.len();
                            if n > 0 && n <= l {
                                let k = (((j % n as i64) + n as i64) % n as i64) as usize;
                                s[l - n..].rotate_right(k);
                            }
                        }
                        34 => {
                            // hflex
                            let a = core::mem::take(&mut st.stack);
                            if a.len() >= 7 {
                                let y0 = st.y;
                                st.rcurve(a[0], 0.0, a[1], a[2], a[3], 0.0);
                                st.rcurve(a[4], 0.0, a[5], y0 - st.y, a[6], 0.0);
                            }
                        }
                        35 => {
                            let a = core::mem::take(&mut st.stack);
                            if a.len() >= 12 {
                                st.rcurve(a[0], a[1], a[2], a[3], a[4], a[5]);
                                st.rcurve(a[6], a[7], a[8], a[9], a[10], a[11]);
                            }
                        }
                        36 => {
                            // hflex1
                            let a = core::mem::take(&mut st.stack);
                            if a.len() >= 9 {
                                st.rcurve(a[0], a[1], a[2], a[3], a[4], 0.0);
                                st.rcurve(a[5], 0.0, a[6], a[7], a[8], -(a[1] + a[3] + a[7]));
                            }
                        }
                        37 => {
                            // flex1
                            let a = core::mem::take(&mut st.stack);
                            if a.len() >= 11 {
                                let (x0, y0) = (st.x, st.y);
                                let dx: f32 = a[0] + a[2] + a[4] + a[6] + a[8];
                                let dy: f32 = a[1] + a[3] + a[5] + a[7] + a[9];
                                st.rcurve(a[0], a[1], a[2], a[3], a[4], a[5]);
                                let (adx, ady) = (if dx < 0.0 { -dx } else { dx }, if dy < 0.0 { -dy } else { dy });
                                if adx > ady {
                                    st.rcurve(a[6], a[7], a[8], a[9], a[10], y0 - (st.y + a[7] + a[9]));
                                } else {
                                    st.rcurve(a[6], a[7], a[8], a[9], x0 - (st.x + a[6] + a[8]), a[10]);
                                }
                            }
                        }
                        _ => st.stack.clear(),
                    }
                }
                _ => st.stack.clear(),
            }
            if st.stack.len() > 96 {
                st.stack.clear();
            }
        }
        st.depth -= 1;
        true
    }
}

struct T2 {
    out: Vec<Seg>,
    stack: Vec<f32>,
    x: f32,
    y: f32,
    nstems: usize,
    have_width: bool,
    open: bool,
    trans: [f32; 32],
    depth: u32,
}

impl T2 {
    fn width_odd(&mut self) {
        if !self.have_width {
            self.have_width = true;
            if self.stack.len() % 2 == 1 {
                self.stack.remove(0);
            }
        }
    }
    fn width_n(&mut self, n: usize) {
        if !self.have_width {
            self.have_width = true;
            if self.stack.len() > n {
                self.stack.remove(0);
            }
        }
    }
    fn moveto(&mut self, x: f32, y: f32) {
        if self.open {
            self.out.push(Seg::Z);
        }
        self.x = x;
        self.y = y;
        self.out.push(Seg::M(x, y));
        self.open = true;
    }
    fn lineto(&mut self, x: f32, y: f32) {
        if !self.open {
            self.out.push(Seg::M(self.x, self.y));
            self.open = true;
        }
        self.x = x;
        self.y = y;
        self.out.push(Seg::L(x, y));
    }
    fn rcurve(&mut self, dx1: f32, dy1: f32, dx2: f32, dy2: f32, dx3: f32, dy3: f32) {
        if !self.open {
            self.out.push(Seg::M(self.x, self.y));
            self.open = true;
        }
        let x1 = self.x + dx1;
        let y1 = self.y + dy1;
        let x2 = x1 + dx2;
        let y2 = y1 + dy2;
        self.x = x2 + dx3;
        self.y = y2 + dy3;
        self.out.push(Seg::C(x1, y1, x2, y2, self.x, self.y));
    }
}

// ───────────────────────────── Type 1 ─────────────────────────────

pub struct Type1 {
    cs: BTreeMap<String, Vec<u8>>,
    subrs: Vec<Vec<u8>>,
    pub enc: Vec<Option<String>>,
    pub matrix: [f32; 6],
}

fn t1_decrypt(data: &[u8], key: u16, skip: usize) -> Vec<u8> {
    let mut r = key;
    let mut out = Vec::with_capacity(data.len());
    for &c in data {
        out.push(c ^ (r >> 8) as u8);
        r = (c as u16).wrapping_add(r).wrapping_mul(52845).wrapping_add(22719);
    }
    if out.len() > skip {
        out.drain(..skip);
    } else {
        out.clear();
    }
    out
}

fn skip_ws(d: &[u8], p: &mut usize) {
    while *p < d.len() && super::is_ws(d[*p]) {
        *p += 1;
    }
}

fn read_int(d: &[u8], p: &mut usize) -> Option<i64> {
    skip_ws(d, p);
    let s = *p;
    if *p < d.len() && d[*p] == b'-' {
        *p += 1;
    }
    while *p < d.len() && d[*p].is_ascii_digit() {
        *p += 1;
    }
    core::str::from_utf8(&d[s..*p]).ok()?.parse().ok()
}

fn read_token<'a>(d: &'a [u8], p: &mut usize) -> &'a [u8] {
    skip_ws(d, p);
    let s = *p;
    while *p < d.len() && !super::is_ws(d[*p]) {
        *p += 1;
    }
    &d[s..*p]
}

fn find_from(d: &[u8], n: &[u8], from: usize) -> Option<usize> {
    if d.len() < n.len() {
        return None;
    }
    (from..=d.len() - n.len()).find(|&i| &d[i..i + n.len()] == n)
}

impl Type1 {
    pub fn parse(data: &[u8], len1: usize) -> Option<Type1> {
        let ex = find_from(data, b"eexec", 0)?;
        let clear = &data[..ex];
        let mut p = ex + 5;
        while p < data.len() && super::is_ws(data[p]) {
            p += 1;
        }
        let _ = len1;
        let body = &data[p..];
        let is_hex = body.len() >= 4 && body[..4].iter().all(|&c| super::hexval(c).is_some());
        let enc_bytes: Vec<u8> = if is_hex {
            let mut v = Vec::new();
            let mut hi: Option<u8> = None;
            for &c in body {
                if let Some(h) = super::hexval(c) {
                    match hi {
                        None => hi = Some(h),
                        Some(x) => {
                            v.push(x * 16 + h);
                            hi = None;
                        }
                    }
                }
            }
            v
        } else {
            body.to_vec()
        };
        let pt = t1_decrypt(&enc_bytes, 55665, 4);
        let mut t1 = Type1 { cs: BTreeMap::new(), subrs: Vec::new(), enc: vec![None; 256], matrix: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0] };
        // FontMatrix and Encoding from the clear-text part.
        if let Some(fm) = find_from(clear, b"/FontMatrix", 0) {
            let mut lx = Lexer::new(clear, fm + 11);
            lx.refs = false;
            let t = lx.next();
            if let Obj::Arr(a) = super::parse_obj(&mut lx, t, 0) {
                if a.len() >= 6 {
                    for i in 0..6 {
                        t1.matrix[i] = a[i].as_f32().unwrap_or(0.0);
                    }
                }
            }
        }
        if let Some(e) = find_from(clear, b"/Encoding", 0) {
            let tail = &clear[e + 9..];
            let mut q = 0;
            let tok = read_token(tail, &mut q);
            if tok.starts_with(b"StandardEncoding") {
                for c in 0..256 {
                    let sid = std_enc_sid(c as u8);
                    if sid != 0 {
                        t1.enc[c] = Some(String::from(STD_STRINGS[sid as usize]));
                    }
                }
            } else {
                let mut q = 0;
                while let Some(dp) = find_from(tail, b"dup ", q) {
                    let mut r = dp + 4;
                    let Some(code) = read_int(tail, &mut r) else {
                        q = dp + 4;
                        continue;
                    };
                    skip_ws(tail, &mut r);
                    if r < tail.len() && tail[r] == b'/' {
                        r += 1;
                        let s = r;
                        while r < tail.len() && !super::is_ws(tail[r]) && !super::is_delim(tail[r]) {
                            r += 1;
                        }
                        if (0..256).contains(&code) {
                            t1.enc[code as usize] = Some(tail[s..r].iter().map(|&c| c as char).collect());
                        }
                    }
                    q = r;
                }
            }
        }
        // lenIV
        let mut leniv: i64 = 4;
        if let Some(l) = find_from(&pt, b"/lenIV", 0) {
            let mut q = l + 6;
            if let Some(v) = read_int(&pt, &mut q) {
                leniv = v;
            }
        }
        let decode_cs = |b: &[u8]| -> Vec<u8> {
            if leniv < 0 {
                b.to_vec()
            } else {
                t1_decrypt(b, 4330, leniv as usize)
            }
        };
        // Subrs
        if let Some(sp) = find_from(&pt, b"/Subrs", 0) {
            let mut q = sp + 6;
            let count = read_int(&pt, &mut q).unwrap_or(0).clamp(0, 10000) as usize;
            t1.subrs = vec![Vec::new(); count];
            for _ in 0..count {
                let Some(dp) = find_from(&pt, b"dup", q) else { break };
                q = dp + 3;
                let Some(idx) = read_int(&pt, &mut q) else { break };
                let Some(len) = read_int(&pt, &mut q) else { break };
                let _rd = read_token(&pt, &mut q);
                q += 1;
                let len = len.max(0) as usize;
                if q + len > pt.len() {
                    break;
                }
                if (idx as usize) < t1.subrs.len() {
                    t1.subrs[idx as usize] = decode_cs(&pt[q..q + len]);
                }
                q += len;
            }
        }
        // CharStrings
        let cp = find_from(&pt, b"/CharStrings", 0)?;
        let mut q = cp + 12;
        let _count = read_int(&pt, &mut q);
        loop {
            // Advance to the next "/name".
            while q < pt.len() && pt[q] != b'/' {
                if pt[q..].starts_with(b"end") && (q + 3 >= pt.len() || super::is_ws(pt[q + 3])) {
                    return Some(t1);
                }
                q += 1;
            }
            if q >= pt.len() {
                break;
            }
            q += 1;
            let s = q;
            while q < pt.len() && !super::is_ws(pt[q]) && !super::is_delim(pt[q]) {
                q += 1;
            }
            let name: String = pt[s..q].iter().map(|&c| c as char).collect();
            let save = q;
            let Some(len) = read_int(&pt, &mut q) else {
                q = save;
                continue;
            };
            let _rd = read_token(&pt, &mut q);
            q += 1;
            let len = len.max(0) as usize;
            if q + len > pt.len() {
                break;
            }
            t1.cs.insert(name, decode_cs(&pt[q..q + len]));
            q += len;
        }
        if t1.cs.is_empty() {
            None
        } else {
            Some(t1)
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.cs.contains_key(name)
    }

    pub fn outline(&self, name: &str) -> Vec<Seg> {
        let mut st = T1State { t2: T2 { out: Vec::new(), stack: Vec::new(), x: 0.0, y: 0.0, nstems: 0, have_width: true, open: false, trans: [0.0; 32], depth: 0 }, ps: Vec::new(), flex: None, sbx: 0.0 };
        if let Some(cs) = self.cs.get(name) {
            self.run(&mut st, cs, 0);
        }
        if st.t2.open {
            st.t2.out.push(Seg::Z);
        }
        st.t2.out
    }

    fn run(&self, st: &mut T1State, cs: &[u8], depth: u32) -> bool {
        if depth > 10 {
            return true;
        }
        let mut p = 0;
        while p < cs.len() {
            let v = cs[p];
            p += 1;
            let s = &mut st.t2.stack;
            match v {
                32..=246 => s.push(v as f32 - 139.0),
                247..=250 => {
                    s.push((v as f32 - 247.0) * 256.0 + u8_at(cs, p) as f32 + 108.0);
                    p += 1;
                }
                251..=254 => {
                    s.push(-(v as f32 - 251.0) * 256.0 - u8_at(cs, p) as f32 - 108.0);
                    p += 1;
                }
                255 => {
                    s.push(u32_at(cs, p) as i32 as f32);
                    p += 4;
                }
                13 => {
                    // hsbw
                    let sbx = s.first().copied().unwrap_or(0.0);
                    st.sbx = sbx;
                    st.t2.x = sbx;
                    st.t2.y = 0.0;
                    s.clear();
                }
                9 => {
                    if st.t2.open {
                        st.t2.out.push(Seg::Z);
                        st.t2.open = false;
                    }
                    s.clear();
                }
                21 => {
                    let (dx, dy) = (s.first().copied().unwrap_or(0.0), s.get(1).copied().unwrap_or(0.0));
                    s.clear();
                    self.t1_move(st, dx, dy);
                }
                22 => {
                    let dx = s.first().copied().unwrap_or(0.0);
                    s.clear();
                    self.t1_move(st, dx, 0.0);
                }
                4 => {
                    let dy = s.first().copied().unwrap_or(0.0);
                    s.clear();
                    self.t1_move(st, 0.0, dy);
                }
                5 => {
                    let (dx, dy) = (s.first().copied().unwrap_or(0.0), s.get(1).copied().unwrap_or(0.0));
                    s.clear();
                    st.t2.lineto(st.t2.x + dx, st.t2.y + dy);
                }
                6 => {
                    let dx = s.first().copied().unwrap_or(0.0);
                    s.clear();
                    st.t2.lineto(st.t2.x + dx, st.t2.y);
                }
                7 => {
                    let dy = s.first().copied().unwrap_or(0.0);
                    s.clear();
                    st.t2.lineto(st.t2.x, st.t2.y + dy);
                }
                8 => {
                    if s.len() >= 6 {
                        let a = [s[0], s[1], s[2], s[3], s[4], s[5]];
                        s.clear();
                        st.t2.rcurve(a[0], a[1], a[2], a[3], a[4], a[5]);
                    } else {
                        s.clear();
                    }
                }
                30 => {
                    if s.len() >= 4 {
                        let a = [s[0], s[1], s[2], s[3]];
                        s.clear();
                        st.t2.rcurve(0.0, a[0], a[1], a[2], a[3], 0.0);
                    } else {
                        s.clear();
                    }
                }
                31 => {
                    if s.len() >= 4 {
                        let a = [s[0], s[1], s[2], s[3]];
                        s.clear();
                        st.t2.rcurve(a[0], 0.0, a[1], a[2], 0.0, a[3]);
                    } else {
                        s.clear();
                    }
                }
                1 | 3 => s.clear(),
                10 => {
                    let i = s.pop().unwrap_or(-1.0) as i64;
                    if i >= 0 && (i as usize) < self.subrs.len() {
                        let sub = self.subrs[i as usize].clone();
                        if !self.run(st, &sub, depth + 1) {
                            return false;
                        }
                    }
                }
                11 => return true,
                14 => {
                    if st.t2.open {
                        st.t2.out.push(Seg::Z);
                        st.t2.open = false;
                    }
                    return false;
                }
                12 => {
                    let e = u8_at(cs, p);
                    p += 1;
                    match e {
                        0 | 1 | 2 => s.clear(),
                        6 => {
                            // seac
                            if s.len() >= 5 {
                                let (asb, adx, ady, b, a) = (s[0], s[1], s[2], s[3] as u8, s[4] as u8);
                                s.clear();
                                let bname = STD_STRINGS[std_enc_sid(b) as usize];
                                let aname = STD_STRINGS[std_enc_sid(a) as usize];
                                let base = self.outline(bname);
                                st.t2.out.extend(base);
                                let (ox, oy) = (adx + st.sbx - asb, ady);
                                for sg in self.outline(aname) {
                                    st.t2.out.push(match sg {
                                        Seg::M(x, y) => Seg::M(x + ox, y + oy),
                                        Seg::L(x, y) => Seg::L(x + ox, y + oy),
                                        Seg::C(a1, b1, c1, d1, x, y) => Seg::C(a1 + ox, b1 + oy, c1 + ox, d1 + oy, x + ox, y + oy),
                                        other => other,
                                    });
                                }
                            }
                            return false;
                        }
                        7 => {
                            // sbw
                            let sbx = s.first().copied().unwrap_or(0.0);
                            let sby = s.get(1).copied().unwrap_or(0.0);
                            st.sbx = sbx;
                            st.t2.x = sbx;
                            st.t2.y = sby;
                            s.clear();
                        }
                        12 => {
                            let b = s.pop().unwrap_or(1.0);
                            let a = s.pop().unwrap_or(0.0);
                            s.push(if b != 0.0 { a / b } else { 0.0 });
                        }
                        16 => {
                            let othersubr = s.pop().unwrap_or(0.0) as i32;
                            let n = s.pop().unwrap_or(0.0).max(0.0) as usize;
                            let n = n.min(s.len());
                            let args: Vec<f32> = s.split_off(s.len() - n);
                            match othersubr {
                                0 => {
                                    // End flex: draw the two curves from the 7 collected points.
                                    if let Some(pts) = st.flex.take() {
                                        if pts.len() >= 7 {
                                            if !st.t2.open {
                                                st.t2.out.push(Seg::M(st.t2.x, st.t2.y));
                                                st.t2.open = true;
                                            }
                                            st.t2.out.push(Seg::C(pts[1].0, pts[1].1, pts[2].0, pts[2].1, pts[3].0, pts[3].1));
                                            st.t2.out.push(Seg::C(pts[4].0, pts[4].1, pts[5].0, pts[5].1, pts[6].0, pts[6].1));
                                            st.t2.x = pts[6].0;
                                            st.t2.y = pts[6].1;
                                        }
                                    }
                                    st.ps = vec![args.get(2).copied().unwrap_or(st.t2.y), args.get(1).copied().unwrap_or(st.t2.x)];
                                }
                                1 => {
                                    st.flex = Some(Vec::new());
                                    st.ps.clear();
                                }
                                2 => st.ps.clear(),
                                3 => st.ps = vec![3.0],
                                _ => {
                                    st.ps = args.into_iter().collect();
                                }
                            }
                        }
                        17 => {
                            let v = st.ps.pop().unwrap_or(0.0);
                            st.t2.stack.push(v);
                        }
                        33 => {
                            let x = s.first().copied().unwrap_or(st.t2.x);
                            let y = s.get(1).copied().unwrap_or(st.t2.y);
                            s.clear();
                            st.t2.x = x;
                            st.t2.y = y;
                        }
                        _ => s.clear(),
                    }
                }
                _ => s.clear(),
            }
            if st.t2.stack.len() > 64 {
                st.t2.stack.clear();
            }
        }
        true
    }

    fn t1_move(&self, st: &mut T1State, dx: f32, dy: f32) {
        if let Some(f) = st.flex.as_mut() {
            st.t2.x += dx;
            st.t2.y += dy;
            f.push((st.t2.x, st.t2.y));
            return;
        }
        let (x, y) = (st.t2.x + dx, st.t2.y + dy);
        st.t2.moveto(x, y);
    }
}

struct T1State {
    t2: T2,
    ps: Vec<f32>,
    flex: Option<Vec<(f32, f32)>>,
    sbx: f32,
}

// ───────────────────────────── PDF font ─────────────────────────────

pub enum Prog {
    None,
    Tt(TrueType),
    Cff(Cff),
    T1(Type1),
}

pub struct Type3 {
    pub procs: Dict,
    pub resources: Option<Dict>,
}

pub struct Font {
    pub prog: Prog,
    pub type3: Option<Type3>,
    /// Glyph space → text space.
    pub matrix: [f32; 6],
    pub cid: bool,
    cmap: CMap,
    to_uni: Option<CMap>,
    widths: Vec<f32>,
    first: u32,
    missing: f32,
    cid_w: Vec<(u32, u32, f32)>,
    dw: f32,
    pub names: Vec<Option<String>>,
    uni: Vec<u32>,
    cid_to_gid: Option<Vec<u16>>,
    symbolic: bool,
    has_diff: bool,
    explicit_enc: bool,
    pub family: u8,
    pub bold: bool,
    pub italic: bool,
    cache: RefCell<BTreeMap<u32, Option<Rc<Vec<Seg>>>>>,
}

fn font_family(name: &str, flags: u32) -> (u8, bool, bool) {
    let l = name.to_ascii_lowercase();
    let family = if l.contains("courier") || l.contains("mono") || l.contains("consol") || flags & 1 != 0 {
        orbyt_gfx::webfont::FAMILY_MONO
    } else if l.contains("times") || (l.contains("serif") && !l.contains("sans")) || l.contains("roman") || l.contains("georgia") || l.contains("garamond") || l.contains("book") || l.contains("cmr") || l.contains("minion") || l.contains("cambria") || (flags & 2 != 0 && !l.contains("sans")) {
        orbyt_gfx::webfont::FAMILY_SERIF
    } else {
        orbyt_gfx::webfont::FAMILY_SANS
    };
    let bold = l.contains("bold") || l.contains("black") || l.contains("heavy") || l.contains("semibold") || l.contains("demi") || flags & 0x40000 != 0;
    let italic = l.contains("italic") || l.contains("oblique") || flags & 64 != 0;
    (family, bold, italic)
}

impl Font {
    pub fn load(doc: &Doc, fd: &Dict) -> Font {
        let subtype = fd.name("Subtype").unwrap_or("Type1");
        let mut f = Font {
            prog: Prog::None,
            type3: None,
            matrix: [0.001, 0.0, 0.0, 0.001, 0.0, 0.0],
            cid: false,
            cmap: CMap::identity(),
            to_uni: None,
            widths: Vec::new(),
            first: 0,
            missing: 0.0,
            cid_w: Vec::new(),
            dw: 1000.0,
            names: vec![None; 256],
            uni: (0..256u32).collect(),
            cid_to_gid: None,
            symbolic: false,
            has_diff: false,
            explicit_enc: false,
            family: 0,
            bold: false,
            italic: false,
            cache: RefCell::new(BTreeMap::new()),
        };
        if let Some(tu) = doc.dget(fd, "ToUnicode").as_stream() {
            f.to_uni = Some(CMap::parse(&doc.decode(tu)));
        }
        let base_font = String::from(fd.name("BaseFont").unwrap_or(""));
        let mut desc_dict = fd.clone();
        if subtype == "Type0" {
            f.cid = true;
            match doc.dget(fd, "Encoding") {
                Obj::Name(n) => f.cmap = CMap::predefined(&n),
                Obj::Stream(s) => {
                    let mut c = CMap::parse(&doc.decode(&s));
                    if let Some(Obj::Name(u)) = s.dict.get("UseCMap") {
                        if u.starts_with("Identity") {
                            c.identity = true;
                        }
                    }
                    f.cmap = c;
                }
                _ => {}
            }
            let df = doc.dget(fd, "DescendantFonts");
            if let Some(d0) = df.as_arr().and_then(|a| a.first()).map(|o| doc.res(o)) {
                if let Some(dd) = d0.as_dict() {
                    desc_dict = dd.clone();
                }
            }
            f.dw = doc.num(&desc_dict, "DW").unwrap_or(1000.0);
            if let Obj::Arr(w) = doc.dget(&desc_dict, "W") {
                let w: Vec<Obj> = w.iter().map(|o| doc.res(o)).collect();
                let mut i = 0;
                while i < w.len() {
                    let Some(c0) = w[i].as_int() else { break };
                    match w.get(i + 1) {
                        Some(Obj::Arr(list)) => {
                            for (k, v) in list.iter().enumerate() {
                                let v = doc.res(v).as_f32().unwrap_or(f.dw);
                                f.cid_w.push((c0 as u32 + k as u32, c0 as u32 + k as u32, v));
                            }
                            i += 2;
                        }
                        Some(o) if o.as_int().is_some() => {
                            let c1 = o.as_int().unwrap_or(c0);
                            let v = w.get(i + 2).and_then(|x| x.as_f32()).unwrap_or(f.dw);
                            f.cid_w.push((c0 as u32, c1 as u32, v));
                            i += 3;
                        }
                        _ => break,
                    }
                }
            }
            match doc.dget(&desc_dict, "CIDToGIDMap") {
                Obj::Stream(s) => {
                    let m = doc.decode(&s);
                    f.cid_to_gid = Some(m.chunks(2).map(|c| ((c[0] as u16) << 8) | *c.get(1).unwrap_or(&0) as u16).collect());
                }
                _ => {}
            }
        } else if subtype == "Type3" {
            if let Some(m) = doc.nums(fd, "FontMatrix") {
                if m.len() >= 6 {
                    f.matrix.copy_from_slice(&m[..6]);
                }
            }
            let procs = doc.dget(fd, "CharProcs").as_dict().cloned().unwrap_or_default();
            let resources = doc.dget(fd, "Resources").as_dict().cloned();
            f.type3 = Some(Type3 { procs, resources });
        }

        // Simple-font widths.
        if !f.cid {
            f.first = doc.num(fd, "FirstChar").unwrap_or(0.0).max(0.0) as u32;
            if let Some(w) = doc.nums(fd, "Widths") {
                f.widths = w;
            }
        }

        let desc = doc.dget(&desc_dict, "FontDescriptor");
        let mut flags = 0u32;
        if let Some(dd) = desc.as_dict() {
            flags = doc.num(dd, "Flags").unwrap_or(0.0) as u32;
            f.missing = doc.num(dd, "MissingWidth").unwrap_or(0.0);
            let weight = doc.num(dd, "FontWeight").unwrap_or(400.0);
            let it = doc.num(dd, "ItalicAngle").unwrap_or(0.0);
            let fname = String::from(dd.name("FontName").unwrap_or(&base_font));
            let (fam, b, i) = font_family(&fname, flags);
            f.family = fam;
            f.bold = b || weight >= 600.0;
            f.italic = i || it != 0.0;
            // Embedded program.
            if let Some(s) = doc.dget(dd, "FontFile2").as_stream() {
                if let Some(t) = TrueType::parse(doc.decode(s)) {
                    f.prog = Prog::Tt(t);
                }
            } else if let Some(s) = doc.dget(dd, "FontFile3").as_stream() {
                let data = doc.decode(s);
                if data.starts_with(b"OTTO") || s.dict.name("Subtype") != Some("OpenType") {
                    if let Some(c) = Cff::parse(data.clone()) {
                        f.prog = Prog::Cff(c);
                    }
                }
                if matches!(f.prog, Prog::None) {
                    if let Some(t) = TrueType::parse(data) {
                        f.prog = Prog::Tt(t);
                    }
                }
            } else if let Some(s) = doc.dget(dd, "FontFile").as_stream() {
                let l1 = doc.num(&s.dict, "Length1").unwrap_or(0.0) as usize;
                if let Some(t) = Type1::parse(&doc.decode(s), l1) {
                    f.prog = Prog::T1(t);
                }
            }
        } else {
            let (fam, b, i) = font_family(&base_font, 0);
            f.family = fam;
            f.bold = b;
            f.italic = i;
        }
        f.symbolic = flags & 4 != 0 && flags & 32 == 0;
        match &f.prog {
            Prog::Cff(c) => f.matrix = c.matrix,
            Prog::T1(t) => f.matrix = t.matrix,
            Prog::Tt(t) => {
                let s = 1.0 / t.upem;
                f.matrix = [s, 0.0, 0.0, s, 0.0, 0.0];
            }
            Prog::None => {}
        }
        if f.type3.is_some() {
            if let Some(m) = doc.nums(fd, "FontMatrix") {
                if m.len() >= 6 {
                    f.matrix.copy_from_slice(&m[..6]);
                }
            }
        }

        // Simple-font encoding.
        if !f.cid {
            let bl = base_font.to_ascii_lowercase();
            let is_symbol_std = bl.contains("symbol") || bl.contains("dingbats");
            let mut base = if f.symbolic || is_symbol_std || f.type3.is_some() {
                BaseEnc::Builtin
            } else if matches!(f.prog, Prog::Tt(_)) {
                BaseEnc::WinAnsi
            } else {
                BaseEnc::Standard
            };
            let mut diffs: Vec<(usize, String)> = Vec::new();
            match doc.dget(fd, "Encoding") {
                Obj::Name(n) => {
                    f.explicit_enc = true;
                    base = match n.as_str() {
                        "WinAnsiEncoding" => BaseEnc::WinAnsi,
                        "MacRomanEncoding" => BaseEnc::MacRoman,
                        "MacExpertEncoding" => BaseEnc::MacExpert,
                        "StandardEncoding" => BaseEnc::Standard,
                        _ => base,
                    };
                }
                Obj::Dict(ed) => {
                    if let Some(n) = ed.name("BaseEncoding") {
                        f.explicit_enc = true;
                        base = match n {
                            "WinAnsiEncoding" => BaseEnc::WinAnsi,
                            "MacRomanEncoding" => BaseEnc::MacRoman,
                            "MacExpertEncoding" => BaseEnc::MacExpert,
                            _ => BaseEnc::Standard,
                        };
                    }
                    if let Obj::Arr(a) = doc.dget(&ed, "Differences") {
                        let mut code = 0usize;
                        for o in a.iter() {
                            match doc.res(o) {
                                Obj::Int(i) => code = i.max(0) as usize,
                                Obj::Real(r) => code = r.max(0.0) as usize,
                                Obj::Name(n) => {
                                    if code < 256 {
                                        diffs.push((code, n));
                                    }
                                    code += 1;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
            f.has_diff = !diffs.is_empty();
            // Base names: the font's own encoding for Builtin.
            let mut names = match base {
                BaseEnc::Builtin => match &f.prog {
                    Prog::T1(t) => t.enc.clone(),
                    _ => vec![None; 256],
                },
                other => base_names(other),
            };
            // A Type 1 program's own encoding fills gaps of a missing /Encoding.
            if !f.explicit_enc {
                if let Prog::T1(t) = &f.prog {
                    names = t.enc.clone();
                }
            }
            for (c, n) in diffs {
                names[c] = Some(n);
            }
            for c in 0..256usize {
                let u = match &names[c] {
                    Some(n) => name_to_unicode(n).unwrap_or_else(|| base_unicode(if base == BaseEnc::Builtin { BaseEnc::Standard } else { base }, c as u8)),
                    None => base_unicode(if base == BaseEnc::Builtin { BaseEnc::WinAnsi } else { base }, c as u8),
                };
                f.uni[c] = u;
            }
            f.names = names;
        }
        f
    }

    /// Splits a string operand into `(code, byte length)` pairs.
    pub fn codes(&self, s: &[u8]) -> Vec<(u32, usize)> {
        if !self.cid {
            return s.iter().map(|&b| (b as u32, 1)).collect();
        }
        let mut out = Vec::with_capacity(s.len() / 2);
        let mut i = 0;
        while i < s.len() {
            let (c, n) = self.cmap.next_code(s, i);
            out.push((c, n));
            i += n.max(1);
        }
        out
    }

    /// Advance in 1/1000 text-space units (glyph space for Type 3 is handled by the caller).
    pub fn width(&self, code: u32) -> Option<f32> {
        if self.cid {
            let cid = self.cmap.cid_of(code);
            for &(a, b, w) in self.cid_w.iter() {
                if cid >= a && cid <= b {
                    return Some(w);
                }
            }
            return Some(self.dw);
        }
        if code >= self.first {
            if let Some(&w) = self.widths.get((code - self.first) as usize) {
                return Some(w);
            }
        }
        if !self.widths.is_empty() {
            return Some(self.missing);
        }
        None
    }

    pub fn unicode(&self, code: u32) -> String {
        if let Some(tu) = &self.to_uni {
            if let Some(s) = tu.uni.get(&code) {
                return s.clone();
            }
        }
        if self.cid {
            if self.cmap.ucs2 {
                return char::from_u32(code).map(String::from).unwrap_or_default();
            }
            return String::new();
        }
        char::from_u32(*self.uni.get(code as usize).unwrap_or(&code)).map(String::from).unwrap_or_default()
    }

    pub fn is_embedded(&self) -> bool {
        !matches!(self.prog, Prog::None)
    }

    /// Glyph outline (glyph space) for a code, cached.
    pub fn outline(&self, code: u32) -> Option<Rc<Vec<Seg>>> {
        if let Some(c) = self.cache.borrow().get(&code) {
            return c.clone();
        }
        let r = self.build_outline(code).map(Rc::new);
        let mut cache = self.cache.borrow_mut();
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(code, r.clone());
        r
    }

    fn build_outline(&self, code: u32) -> Option<Vec<Seg>> {
        match &self.prog {
            Prog::None => None,
            Prog::Tt(t) => {
                let gid = if self.cid {
                    let cid = self.cmap.cid_of(code);
                    match &self.cid_to_gid {
                        Some(m) => *m.get(cid as usize).unwrap_or(&0),
                        None => cid as u16,
                    }
                } else {
                    self.tt_simple_gid(t, code)
                };
                Some(t.outline(gid))
            }
            Prog::Cff(c) => {
                let gid = if self.cid {
                    c.cid_to_gid(self.cmap.cid_of(code))
                } else {
                    let by_name = self.names.get(code as usize).and_then(|n| n.as_deref()).and_then(|n| c.by_name(n));
                    match by_name {
                        Some(g) if !self.symbolic || self.has_diff => g,
                        _ => {
                            let b = c.builtin(code as u8);
                            if b != 0 {
                                b
                            } else {
                                by_name.unwrap_or_else(|| if c.cid { 0 } else { code as u16 })
                            }
                        }
                    }
                };
                Some(c.outline(gid))
            }
            Prog::T1(t) => {
                let name = self.names.get(code as usize).and_then(|n| n.clone());
                let name = match name {
                    Some(n) if t.has(&n) => n,
                    _ => t.enc.get(code as usize).and_then(|n| n.clone()).unwrap_or_default(),
                };
                Some(t.outline(&name))
            }
        }
    }

    fn tt_simple_gid(&self, t: &TrueType, code: u32) -> u16 {
        if let Some(n) = self.names.get(code as usize).and_then(|n| n.as_deref()) {
            if self.has_diff {
                if let Some(g) = t.by_name(n) {
                    return g;
                }
            }
        }
        if t.has_cmap(3, 0) && (self.symbolic || !t.has_cmap(3, 1)) {
            for base in [0xF000u32, 0, 0xF100, 0xF200] {
                if let Some(g) = t.cmap(3, 0, base + code) {
                    return g;
                }
            }
        }
        if t.has_cmap(3, 1) {
            let u = *self.uni.get(code as usize).unwrap_or(&code);
            if let Some(g) = t.cmap(3, 1, u) {
                return g;
            }
            if let Some(g) = t.cmap(3, 1, code) {
                return g;
            }
        }
        if t.has_cmap(1, 0) {
            if let Some(g) = t.cmap(1, 0, code) {
                return g;
            }
        }
        if let Some(n) = self.names.get(code as usize).and_then(|n| n.as_deref()) {
            if let Some(g) = t.by_name(n) {
                return g;
            }
        }
        if t.cmaps.is_empty() && (code as usize) < t.num_glyphs() {
            return code as u16;
        }
        0
    }

    /// Glyph name of a simple font code (for Type 3 CharProcs).
    pub fn glyph_name(&self, code: u32) -> Option<&str> {
        self.names.get(code as usize).and_then(|n| n.as_deref())
    }
}
