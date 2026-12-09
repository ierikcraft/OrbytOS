//! Tailwind CSS (v3 / v4 utilities) generated on the fly, like the Play CDN does: every class
//! used in the page that looks like a Tailwind utility becomes a real CSS rule, including
//! responsive variants (sm: md: lg: xl: 2xl: max-*:), first:/last:/odd:/even:, `!important`,
//! negative values, fractions, opacity modifiers (`bg-black/50`) and arbitrary values
//! (`w-[320px]`, `bg-[#0f172a]`, `grid-cols-[200px_1fr]`).

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

static PALETTE: &[(&str, [u32; 11])] = &[
    ("slate", [0xf8fafc, 0xf1f5f9, 0xe2e8f0, 0xcbd5e1, 0x94a3b8, 0x64748b, 0x475569, 0x334155, 0x1e293b, 0x0f172a, 0x020617]),
    ("gray", [0xf9fafb, 0xf3f4f6, 0xe5e7eb, 0xd1d5db, 0x9ca3af, 0x6b7280, 0x4b5563, 0x374151, 0x1f2937, 0x111827, 0x030712]),
    ("zinc", [0xfafafa, 0xf4f4f5, 0xe4e4e7, 0xd4d4d8, 0xa1a1aa, 0x71717a, 0x52525b, 0x3f3f46, 0x27272a, 0x18181b, 0x09090b]),
    ("neutral", [0xfafafa, 0xf5f5f5, 0xe5e5e5, 0xd4d4d4, 0xa3a3a3, 0x737373, 0x525252, 0x404040, 0x262626, 0x171717, 0x0a0a0a]),
    ("stone", [0xfafaf9, 0xf5f5f4, 0xe7e5e4, 0xd6d3d1, 0xa8a29e, 0x78716c, 0x57534e, 0x44403c, 0x292524, 0x1c1917, 0x0c0a09]),
    ("red", [0xfef2f2, 0xfee2e2, 0xfecaca, 0xfca5a5, 0xf87171, 0xef4444, 0xdc2626, 0xb91c1c, 0x991b1b, 0x7f1d1d, 0x450a0a]),
    ("orange", [0xfff7ed, 0xffedd5, 0xfed7aa, 0xfdba74, 0xfb923c, 0xf97316, 0xea580c, 0xc2410c, 0x9a3412, 0x7c2d12, 0x431407]),
    ("amber", [0xfffbeb, 0xfef3c7, 0xfde68a, 0xfcd34d, 0xfbbf24, 0xf59e0b, 0xd97706, 0xb45309, 0x92400e, 0x78350f, 0x451a03]),
    ("yellow", [0xfefce8, 0xfef9c3, 0xfef08a, 0xfde047, 0xfacc15, 0xeab308, 0xca8a04, 0xa16207, 0x854d0e, 0x713f12, 0x422006]),
    ("lime", [0xf7fee7, 0xecfccb, 0xd9f99d, 0xbef264, 0xa3e635, 0x84cc16, 0x65a30d, 0x4d7c0f, 0x3f6212, 0x365314, 0x1a2e05]),
    ("green", [0xf0fdf4, 0xdcfce7, 0xbbf7d0, 0x86efac, 0x4ade80, 0x22c55e, 0x16a34a, 0x15803d, 0x166534, 0x14532d, 0x052e16]),
    ("emerald", [0xecfdf5, 0xd1fae5, 0xa7f3d0, 0x6ee7b7, 0x34d399, 0x10b981, 0x059669, 0x047857, 0x065f46, 0x064e3b, 0x022c22]),
    ("teal", [0xf0fdfa, 0xccfbf1, 0x99f6e4, 0x5eead4, 0x2dd4bf, 0x14b8a6, 0x0d9488, 0x0f766e, 0x115e59, 0x134e4a, 0x042f2e]),
    ("cyan", [0xecfeff, 0xcffafe, 0xa5f3fc, 0x67e8f9, 0x22d3ee, 0x06b6d4, 0x0891b2, 0x0e7490, 0x155e75, 0x164e63, 0x083344]),
    ("sky", [0xf0f9ff, 0xe0f2fe, 0xbae6fd, 0x7dd3fc, 0x38bdf8, 0x0ea5e9, 0x0284c7, 0x0369a1, 0x075985, 0x0c4a6e, 0x082f49]),
    ("blue", [0xeff6ff, 0xdbeafe, 0xbfdbfe, 0x93c5fd, 0x60a5fa, 0x3b82f6, 0x2563eb, 0x1d4ed8, 0x1e40af, 0x1e3a8a, 0x172554]),
    ("indigo", [0xeef2ff, 0xe0e7ff, 0xc7d2fe, 0xa5b4fc, 0x818cf8, 0x6366f1, 0x4f46e5, 0x4338ca, 0x3730a3, 0x312e81, 0x1e1b4b]),
    ("violet", [0xf5f3ff, 0xede9fe, 0xddd6fe, 0xc4b5fd, 0xa78bfa, 0x8b5cf6, 0x7c3aed, 0x6d28d9, 0x5b21b6, 0x4c1d95, 0x2e1065]),
    ("purple", [0xfaf5ff, 0xf3e8ff, 0xe9d5ff, 0xd8b4fe, 0xc084fc, 0xa855f7, 0x9333ea, 0x7e22ce, 0x6b21a8, 0x581c87, 0x3b0764]),
    ("fuchsia", [0xfdf4ff, 0xfae8ff, 0xf5d0fe, 0xf0abfc, 0xe879f9, 0xd946ef, 0xc026d3, 0xa21caf, 0x86198f, 0x701a75, 0x4a044e]),
    ("pink", [0xfdf2f8, 0xfce7f3, 0xfbcfe8, 0xf9a8d4, 0xf472b6, 0xec4899, 0xdb2777, 0xbe185d, 0x9d174d, 0x831843, 0x500724]),
    ("rose", [0xfff1f2, 0xffe4e6, 0xfecdd3, 0xfda4af, 0xfb7185, 0xf43f5e, 0xe11d48, 0xbe123c, 0x9f1239, 0x881337, 0x4c0519]),
];

const SHADES: [&str; 11] = ["50", "100", "200", "300", "400", "500", "600", "700", "800", "900", "950"];

fn color_value(name: &str) -> Option<String> {
    // name like "blue-500", "white", "black/50", "[#123456]", "blue-500/[.3]"
    let (base, alpha) = match name.rfind('/') {
        Some(p) if !name[..p].contains('[') || name[..p].ends_with(']') => (&name[..p], Some(&name[p + 1..])),
        _ => (name, None),
    };
    let rgb: Option<(u8, u8, u8)> = match base {
        "white" => Some((255, 255, 255)),
        "black" => Some((0, 0, 0)),
        "transparent" => return Some(String::from("transparent")),
        "current" => return Some(String::from("currentColor")),
        "inherit" => return Some(String::from("inherit")),
        _ => {
            if let Some(arb) = base.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                let v = arb.replace('_', " ");
                let v = v.strip_prefix("color:").unwrap_or(&v).trim().into();
                if alpha.is_none() {
                    return Some(v);
                }
                let c = super::css::parse_color(&v)?;
                Some((c.r, c.g, c.b))
            } else {
                let dash = base.rfind('-')?;
                let fam = &base[..dash];
                let shade = &base[dash + 1..];
                let (_, row) = PALETTE.iter().find(|(f, _)| *f == fam)?;
                let si = SHADES.iter().position(|s| *s == shade)?;
                let v = row[si];
                Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
            }
        }
    };
    let (r, g, b) = rgb?;
    let a = match alpha {
        None => 1.0,
        Some(a) => {
            if let Some(x) = a.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
                x.trim_end_matches('%').parse::<f32>().map(|v| if x.ends_with('%') || v > 1.0 { v / 100.0 } else { v }).ok()?
            } else {
                a.parse::<f32>().ok()? / 100.0
            }
        }
    };
    if a >= 0.999 {
        Some(format!("rgb({} {} {})", r, g, b))
    } else {
        Some(format!("rgb({} {} {} / {})", r, g, b, a))
    }
}

fn arbitrary(v: &str) -> Option<String> {
    let inner = v.strip_prefix('[')?.strip_suffix(']')?;
    Some(inner.replace('_', " "))
}

fn spacing(key: &str) -> Option<String> {
    if let Some(a) = arbitrary(key) {
        return Some(a);
    }
    match key {
        "0" => return Some(String::from("0px")),
        "px" => return Some(String::from("1px")),
        "auto" => return Some(String::from("auto")),
        "full" => return Some(String::from("100%")),
        _ => {}
    }
    if let Some(p) = key.find('/') {
        let a: f32 = key[..p].parse().ok()?;
        let b: f32 = key[p + 1..].parse().ok()?;
        if b == 0.0 {
            return None;
        }
        return Some(format!("{}%", a / b * 100.0));
    }
    let n: f32 = key.parse().ok()?;
    Some(format!("{}rem", n * 0.25))
}

fn size_value(key: &str, axis_w: bool) -> Option<String> {
    match key {
        "screen" => Some(String::from(if axis_w { "100vw" } else { "100vh" })),
        "svh" | "dvh" | "lvh" => Some(String::from("100vh")),
        "svw" | "dvw" | "lvw" => Some(String::from("100vw")),
        "min" => Some(String::from("min-content")),
        "max" => Some(String::from("max-content")),
        "fit" => Some(String::from("fit-content")),
        "none" => Some(String::from("none")),
        _ => spacing(key),
    }
}

fn container_max(key: &str) -> Option<&'static str> {
    Some(match key {
        "3xs" => "16rem",
        "2xs" => "18rem",
        "xs" => "20rem",
        "sm" => "24rem",
        "md" => "28rem",
        "lg" => "32rem",
        "xl" => "36rem",
        "2xl" => "42rem",
        "3xl" => "48rem",
        "4xl" => "56rem",
        "5xl" => "64rem",
        "6xl" => "72rem",
        "7xl" => "80rem",
        "prose" => "65ch",
        "screen-sm" => "640px",
        "screen-md" => "768px",
        "screen-lg" => "1024px",
        "screen-xl" => "1280px",
        "screen-2xl" => "1536px",
        _ => return None,
    })
}

fn text_size(key: &str) -> Option<(&'static str, &'static str)> {
    Some(match key {
        "xs" => ("0.75rem", "1rem"),
        "sm" => ("0.875rem", "1.25rem"),
        "base" => ("1rem", "1.5rem"),
        "lg" => ("1.125rem", "1.75rem"),
        "xl" => ("1.25rem", "1.75rem"),
        "2xl" => ("1.5rem", "2rem"),
        "3xl" => ("1.875rem", "2.25rem"),
        "4xl" => ("2.25rem", "2.5rem"),
        "5xl" => ("3rem", "1"),
        "6xl" => ("3.75rem", "1"),
        "7xl" => ("4.5rem", "1"),
        "8xl" => ("6rem", "1"),
        "9xl" => ("8rem", "1"),
        _ => return None,
    })
}

fn radius(key: &str) -> Option<String> {
    Some(String::from(match key {
        "" => "0.25rem",
        "none" => "0px",
        "xs" => "0.125rem",
        "sm" => "0.125rem",
        "md" => "0.375rem",
        "lg" => "0.5rem",
        "xl" => "0.75rem",
        "2xl" => "1rem",
        "3xl" => "1.5rem",
        "4xl" => "2rem",
        "full" => "9999px",
        k => return arbitrary(k),
    }))
}

enum Out {
    Decls(String),
    /// selector suffix appended to the class selector, declarations
    Child(&'static str, String),
}

fn d(s: String) -> Option<Out> {
    Some(Out::Decls(s))
}

fn sides(prefix: &str, prop: &str, v: &str) -> Option<String> {
    Some(match prefix {
        "" => format!("{}:{}", prop, v),
        "x" => format!("{p}-left:{v};{p}-right:{v}", p = prop, v = v),
        "y" => format!("{p}-top:{v};{p}-bottom:{v}", p = prop, v = v),
        "t" => format!("{}-top:{}", prop, v),
        "r" | "e" => format!("{}-right:{}", prop, v),
        "b" => format!("{}-bottom:{}", prop, v),
        "l" | "s" => format!("{}-left:{}", prop, v),
        _ => return None,
    })
}

fn neg(v: String, negative: bool) -> String {
    if !negative {
        return v;
    }
    if v == "0px" || v == "auto" {
        return v;
    }
    if v.starts_with("calc(") || v.contains(' ') {
        return format!("calc({} * -1)", v);
    }
    format!("-{}", v)
}

fn utility(u: &str) -> Option<Out> {
    let (negative, u) = match u.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, u),
    };
    // Exact keywords first.
    let exact = match u {
        "block" => "display:block",
        "inline-block" => "display:inline-block",
        "inline" => "display:inline",
        "flex" => "display:flex",
        "inline-flex" => "display:inline-flex",
        "grid" => "display:grid",
        "inline-grid" => "display:inline-grid",
        "table" => "display:table",
        "table-row" => "display:table-row",
        "table-cell" => "display:table-cell",
        "contents" => "display:contents",
        "list-item" => "display:list-item",
        "flow-root" => "display:flow-root",
        "hidden" => "display:none",
        "static" => "position:static",
        "fixed" => "position:fixed",
        "absolute" => "position:absolute",
        "relative" => "position:relative",
        "sticky" => "position:sticky",
        "visible" => "visibility:visible",
        "invisible" => "visibility:hidden",
        "flex-row" => "flex-direction:row",
        "flex-row-reverse" => "flex-direction:row-reverse",
        "flex-col" => "flex-direction:column",
        "flex-col-reverse" => "flex-direction:column-reverse",
        "flex-wrap" => "flex-wrap:wrap",
        "flex-wrap-reverse" => "flex-wrap:wrap-reverse",
        "flex-nowrap" => "flex-wrap:nowrap",
        "flex-1" => "flex:1 1 0%",
        "flex-auto" => "flex:1 1 auto",
        "flex-initial" => "flex:0 1 auto",
        "flex-none" => "flex:none",
        "grow" | "flex-grow" => "flex-grow:1",
        "grow-0" | "flex-grow-0" => "flex-grow:0",
        "shrink" | "flex-shrink" => "flex-shrink:1",
        "shrink-0" | "flex-shrink-0" => "flex-shrink:0",
        "italic" => "font-style:italic",
        "not-italic" => "font-style:normal",
        "uppercase" => "text-transform:uppercase",
        "lowercase" => "text-transform:lowercase",
        "capitalize" => "text-transform:capitalize",
        "normal-case" => "text-transform:none",
        "underline" => "text-decoration-line:underline",
        "overline" => "text-decoration-line:overline",
        "line-through" => "text-decoration-line:line-through",
        "no-underline" => "text-decoration-line:none",
        "truncate" => "overflow:hidden;text-overflow:ellipsis;white-space:nowrap",
        "text-ellipsis" => "text-overflow:ellipsis",
        "break-words" => "overflow-wrap:break-word",
        "break-all" => "word-break:break-all",
        "antialiased" | "subpixel-antialiased" => "",
        "sr-only" => "position:absolute;width:1px;height:1px;padding:0;margin:-1px;overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border-width:0",
        "not-sr-only" => "position:static;width:auto;height:auto;padding:0;margin:0;overflow:visible;clip:auto;white-space:normal",
        "container" => "width:100%",
        "mx-auto" => "margin-left:auto;margin-right:auto",
        "my-auto" => "margin-top:auto;margin-bottom:auto",
        "box-border" => "box-sizing:border-box",
        "box-content" => "box-sizing:content-box",
        "float-left" => "float:left",
        "float-right" => "float:right",
        "float-none" => "float:none",
        "clear-both" => "clear:both",
        "clear-left" => "clear:left",
        "clear-right" => "clear:right",
        "list-none" => "list-style-type:none",
        "list-disc" => "list-style-type:disc",
        "list-decimal" => "list-style-type:decimal",
        "list-inside" => "list-style-position:inside",
        "list-outside" => "list-style-position:outside",
        "border-solid" => "border-style:solid",
        "border-dashed" => "border-style:dashed",
        "border-dotted" => "border-style:dotted",
        "border-double" => "border-style:double",
        "border-none" => "border-style:none",
        "border-collapse" => "border-collapse:collapse",
        "border-separate" => "border-collapse:separate",
        "object-cover" => "object-fit:cover",
        "object-contain" => "object-fit:contain",
        "object-fill" => "object-fit:fill",
        "object-none" => "object-fit:none",
        "object-scale-down" => "object-fit:scale-down",
        "object-center" | "object-top" | "object-bottom" => "",
        "aspect-square" => "aspect-ratio:1 / 1",
        "aspect-video" => "aspect-ratio:16 / 9",
        "aspect-auto" => "aspect-ratio:auto",
        "align-baseline" => "vertical-align:baseline",
        "align-top" => "vertical-align:top",
        "align-middle" => "vertical-align:middle",
        "align-bottom" => "vertical-align:bottom",
        "align-text-top" => "vertical-align:text-top",
        "whitespace-normal" => "white-space:normal",
        "whitespace-nowrap" => "white-space:nowrap",
        "whitespace-pre" => "white-space:pre",
        "whitespace-pre-line" => "white-space:pre-line",
        "whitespace-pre-wrap" => "white-space:pre-wrap",
        "text-left" | "text-start" => "text-align:left",
        "text-center" => "text-align:center",
        "text-right" | "text-end" => "text-align:right",
        "text-justify" => "text-align:justify",
        "text-wrap" | "text-balance" | "text-pretty" => "",
        "text-nowrap" => "white-space:nowrap",
        "font-sans" => "font-family:ui-sans-serif,system-ui,sans-serif",
        "font-serif" => "font-family:ui-serif,Georgia,serif",
        "font-mono" => "font-family:ui-monospace,Consolas,monospace",
        "font-thin" => "font-weight:100",
        "font-extralight" => "font-weight:200",
        "font-light" => "font-weight:300",
        "font-normal" => "font-weight:400",
        "font-medium" => "font-weight:500",
        "font-semibold" => "font-weight:600",
        "font-bold" => "font-weight:700",
        "font-extrabold" => "font-weight:800",
        "font-black" => "font-weight:900",
        "leading-none" => "line-height:1",
        "leading-tight" => "line-height:1.25",
        "leading-snug" => "line-height:1.375",
        "leading-normal" => "line-height:1.5",
        "leading-relaxed" => "line-height:1.625",
        "leading-loose" => "line-height:2",
        "tracking-tighter" => "letter-spacing:-0.05em",
        "tracking-tight" => "letter-spacing:-0.025em",
        "tracking-normal" => "letter-spacing:0em",
        "tracking-wide" => "letter-spacing:0.025em",
        "tracking-wider" => "letter-spacing:0.05em",
        "tracking-widest" => "letter-spacing:0.1em",
        "items-start" => "align-items:flex-start",
        "items-end" => "align-items:flex-end",
        "items-center" => "align-items:center",
        "items-baseline" => "align-items:baseline",
        "items-stretch" => "align-items:stretch",
        "justify-start" => "justify-content:flex-start",
        "justify-end" => "justify-content:flex-end",
        "justify-center" => "justify-content:center",
        "justify-between" => "justify-content:space-between",
        "justify-around" => "justify-content:space-around",
        "justify-evenly" => "justify-content:space-evenly",
        "justify-stretch" => "justify-content:stretch",
        "justify-normal" => "justify-content:normal",
        "justify-items-start" => "justify-items:start",
        "justify-items-end" => "justify-items:end",
        "justify-items-center" => "justify-items:center",
        "justify-items-stretch" => "justify-items:stretch",
        "justify-self-auto" => "justify-self:auto",
        "justify-self-start" => "justify-self:start",
        "justify-self-end" => "justify-self:end",
        "justify-self-center" => "justify-self:center",
        "justify-self-stretch" => "justify-self:stretch",
        "content-center" => "align-content:center",
        "content-start" => "align-content:flex-start",
        "content-end" => "align-content:flex-end",
        "content-between" => "align-content:space-between",
        "content-around" => "align-content:space-around",
        "content-evenly" => "align-content:space-evenly",
        "content-stretch" => "align-content:stretch",
        "self-auto" => "align-self:auto",
        "self-start" => "align-self:flex-start",
        "self-end" => "align-self:flex-end",
        "self-center" => "align-self:center",
        "self-stretch" => "align-self:stretch",
        "self-baseline" => "align-self:baseline",
        "place-items-center" => "place-items:center",
        "place-items-start" => "place-items:start",
        "place-items-end" => "place-items:end",
        "place-items-stretch" => "place-items:stretch",
        "place-content-center" => "place-content:center",
        "place-content-between" => "place-content:space-between",
        "place-self-center" => "place-self:center",
        "overflow-hidden" => "overflow:hidden",
        "overflow-auto" => "overflow:auto",
        "overflow-scroll" => "overflow:scroll",
        "overflow-visible" => "overflow:visible",
        "overflow-clip" => "overflow:clip",
        "overflow-x-hidden" => "overflow-x:hidden",
        "overflow-y-hidden" => "overflow-y:hidden",
        "overflow-x-auto" => "overflow-x:auto",
        "overflow-y-auto" => "overflow-y:auto",
        "overflow-x-scroll" => "overflow-x:scroll",
        "overflow-y-scroll" => "overflow-y:scroll",
        "grid-flow-row" => "grid-auto-flow:row",
        "grid-flow-col" => "grid-auto-flow:column",
        "grid-flow-dense" | "grid-flow-row-dense" => "grid-auto-flow:row",
        "col-auto" => "grid-column:auto",
        "col-span-full" => "grid-column:1 / -1",
        "row-span-full" => "grid-row:1 / -1",
        "grid-cols-none" => "grid-template-columns:none",
        "grid-rows-none" => "grid-template-rows:none",
        "auto-rows-auto" => "grid-auto-rows:auto",
        "auto-rows-min" => "grid-auto-rows:min-content",
        "auto-rows-max" => "grid-auto-rows:max-content",
        "auto-rows-fr" => "grid-auto-rows:minmax(0,1fr)",
        "shadow" => "box-shadow:0 1px 3px 0 rgb(0 0 0 / 0.1), 0 1px 2px -1px rgb(0 0 0 / 0.1)",
        "shadow-xs" => "box-shadow:0 1px 2px 0 rgb(0 0 0 / 0.05)",
        "shadow-sm" => "box-shadow:0 1px 2px 0 rgb(0 0 0 / 0.05)",
        "shadow-md" => "box-shadow:0 4px 6px -1px rgb(0 0 0 / 0.1), 0 2px 4px -2px rgb(0 0 0 / 0.1)",
        "shadow-lg" => "box-shadow:0 10px 15px -3px rgb(0 0 0 / 0.1), 0 4px 6px -4px rgb(0 0 0 / 0.1)",
        "shadow-xl" => "box-shadow:0 20px 25px -5px rgb(0 0 0 / 0.1), 0 8px 10px -6px rgb(0 0 0 / 0.1)",
        "shadow-2xl" => "box-shadow:0 25px 50px -12px rgb(0 0 0 / 0.25)",
        "shadow-inner" | "shadow-none" => "box-shadow:none",
        "border" => "border-width:1px;border-style:solid;border-color:#e5e7eb",
        "border-0" => "border-width:0px",
        "border-t" => "border-top-width:1px;border-top-style:solid;border-top-color:#e5e7eb",
        "border-b" => "border-bottom-width:1px;border-bottom-style:solid;border-bottom-color:#e5e7eb",
        "border-l" => "border-left-width:1px;border-left-style:solid;border-left-color:#e5e7eb",
        "border-r" => "border-right-width:1px;border-right-style:solid;border-right-color:#e5e7eb",
        "border-x" => "border-left-width:1px;border-right-width:1px;border-left-style:solid;border-right-style:solid;border-left-color:#e5e7eb;border-right-color:#e5e7eb",
        "border-y" => "border-top-width:1px;border-bottom-width:1px;border-top-style:solid;border-bottom-style:solid;border-top-color:#e5e7eb;border-bottom-color:#e5e7eb",
        "outline-none" | "outline" | "ring" | "ring-0" | "transition" | "transition-all" | "transition-colors" | "transform"
        | "transform-gpu" | "transform-none" | "filter" | "blur" | "backdrop-blur" | "backdrop-blur-sm" | "backdrop-blur-md"
        | "backdrop-blur-lg" | "backdrop-blur-xl" | "select-none" | "select-text" | "select-all" | "resize" | "resize-none"
        | "appearance-none" | "pointer-events-none" | "pointer-events-auto" | "will-change-transform" | "isolate"
        | "cursor-pointer" | "cursor-default" | "cursor-not-allowed" | "scroll-smooth" | "snap-x" | "snap-y" | "snap-start"
        | "snap-center" | "snap-mandatory" | "drop-shadow" | "grayscale" | "invert" | "sepia" | "touch-none" | "animate-spin"
        | "animate-pulse" | "animate-bounce" | "animate-ping" | "group" | "peer" | "prose" | "duration-150" | "duration-200"
        | "duration-300" | "duration-500" | "ease-in" | "ease-out" | "ease-in-out" | "ring-1" | "ring-2" | "ring-inset" => "",
        "inset-0" => "top:0px;right:0px;bottom:0px;left:0px",
        "bg-none" => "background-image:none",
        "bg-cover" => "background-size:cover",
        "bg-contain" => "background-size:contain",
        "bg-center" | "bg-no-repeat" | "bg-fixed" | "bg-top" | "bg-bottom" | "bg-repeat" | "bg-clip-text" => "",
        "bg-gradient-to-r" | "bg-linear-to-r" => "background-image:linear-gradient(to right,var(--tw-gradient-stops))",
        "bg-gradient-to-l" | "bg-linear-to-l" => "background-image:linear-gradient(to left,var(--tw-gradient-stops))",
        "bg-gradient-to-t" | "bg-linear-to-t" => "background-image:linear-gradient(to top,var(--tw-gradient-stops))",
        "bg-gradient-to-b" | "bg-linear-to-b" => "background-image:linear-gradient(to bottom,var(--tw-gradient-stops))",
        "bg-gradient-to-br" | "bg-linear-to-br" => "background-image:linear-gradient(to bottom right,var(--tw-gradient-stops))",
        "bg-gradient-to-bl" | "bg-linear-to-bl" => "background-image:linear-gradient(to bottom left,var(--tw-gradient-stops))",
        "bg-gradient-to-tr" | "bg-linear-to-tr" => "background-image:linear-gradient(to top right,var(--tw-gradient-stops))",
        "bg-gradient-to-tl" | "bg-linear-to-tl" => "background-image:linear-gradient(to top left,var(--tw-gradient-stops))",
        "underline-offset-2" | "underline-offset-4" | "decoration-2" | "line-clamp-1" | "line-clamp-2" | "line-clamp-3" => "",
        "table-auto" | "table-fixed" => "",
        "rounded" => "border-radius:0.25rem",
        _ => "\u{0}",
    };
    if exact != "\u{0}" {
        return d(String::from(exact));
    }

    // space-x-N / space-y-N
    if let Some(k) = u.strip_prefix("space-x-") {
        let v = neg(spacing(k)?, negative);
        return Some(Out::Child(" > :not([hidden]) ~ :not([hidden])", format!("margin-left:{}", v)));
    }
    if let Some(k) = u.strip_prefix("space-y-") {
        let v = neg(spacing(k)?, negative);
        return Some(Out::Child(" > :not([hidden]) ~ :not([hidden])", format!("margin-top:{}", v)));
    }
    if u == "divide-y" || u.starts_with("divide-y-") {
        let w = u.strip_prefix("divide-y-").map(|x| format!("{}px", x)).unwrap_or_else(|| String::from("1px"));
        return Some(Out::Child(" > :not([hidden]) ~ :not([hidden])", format!("border-top-width:{};border-top-style:solid;border-top-color:#e5e7eb", w)));
    }
    if u == "divide-x" || u.starts_with("divide-x-") {
        let w = u.strip_prefix("divide-x-").map(|x| format!("{}px", x)).unwrap_or_else(|| String::from("1px"));
        return Some(Out::Child(" > :not([hidden]) ~ :not([hidden])", format!("border-left-width:{};border-left-style:solid;border-left-color:#e5e7eb", w)));
    }
    if let Some(c) = u.strip_prefix("divide-") {
        let v = color_value(c)?;
        return Some(Out::Child(" > :not([hidden]) ~ :not([hidden])", format!("border-color:{}", v)));
    }

    // Spacing: p, m (with sides)
    for (pre, prop) in [("p", "padding"), ("m", "margin")] {
        for side in ["", "x", "y", "t", "r", "b", "l", "s", "e"] {
            let head = format!("{}{}-", pre, side);
            if let Some(k) = u.strip_prefix(head.as_str()) {
                let v = neg(spacing(k)?, negative);
                return d(sides(side, prop, &v)?);
            }
        }
    }
    // Inset
    for (pre, props) in [
        ("inset-x-", &["left", "right"][..]),
        ("inset-y-", &["top", "bottom"][..]),
        ("inset-", &["top", "right", "bottom", "left"][..]),
        ("top-", &["top"][..]),
        ("right-", &["right"][..]),
        ("bottom-", &["bottom"][..]),
        ("left-", &["left"][..]),
        ("start-", &["left"][..]),
        ("end-", &["right"][..]),
    ] {
        if let Some(k) = u.strip_prefix(pre) {
            let v = neg(spacing(k)?, negative);
            let mut s = String::new();
            for p in props {
                s.push_str(&format!("{}:{};", p, v));
            }
            return d(s);
        }
    }
    // Sizes
    if let Some(k) = u.strip_prefix("size-") {
        let v = size_value(k, true)?;
        return d(format!("width:{v};height:{v}", v = v));
    }
    if let Some(k) = u.strip_prefix("min-w-") {
        let v = match k {
            "0" => String::from("0px"),
            "full" => String::from("100%"),
            _ => container_max(k).map(String::from).or_else(|| size_value(k, true))?,
        };
        return d(format!("min-width:{}", v));
    }
    if let Some(k) = u.strip_prefix("max-w-") {
        let v = match k {
            "none" => String::from("none"),
            "full" => String::from("100%"),
            "screen" => String::from("100vw"),
            _ => container_max(k).map(String::from).or_else(|| size_value(k, true))?,
        };
        return d(format!("max-width:{}", v));
    }
    if let Some(k) = u.strip_prefix("min-h-") {
        return d(format!("min-height:{}", size_value(k, false)?));
    }
    if let Some(k) = u.strip_prefix("max-h-") {
        return d(format!("max-height:{}", size_value(k, false)?));
    }
    if let Some(k) = u.strip_prefix("w-") {
        return d(format!("width:{}", size_value(k, true)?));
    }
    if let Some(k) = u.strip_prefix("h-") {
        return d(format!("height:{}", size_value(k, false)?));
    }
    // Gap
    if let Some(k) = u.strip_prefix("gap-x-") {
        return d(format!("column-gap:{}", spacing(k)?));
    }
    if let Some(k) = u.strip_prefix("gap-y-") {
        return d(format!("row-gap:{}", spacing(k)?));
    }
    if let Some(k) = u.strip_prefix("gap-") {
        return d(format!("gap:{}", spacing(k)?));
    }
    // Grid
    if let Some(k) = u.strip_prefix("grid-cols-") {
        if let Some(a) = arbitrary(k) {
            return d(format!("grid-template-columns:{}", a));
        }
        let n: u32 = k.parse().ok()?;
        return d(format!("grid-template-columns:repeat({},minmax(0,1fr))", n));
    }
    if let Some(k) = u.strip_prefix("grid-rows-") {
        if let Some(a) = arbitrary(k) {
            return d(format!("grid-template-rows:{}", a));
        }
        let n: u32 = k.parse().ok()?;
        return d(format!("grid-template-rows:repeat({},minmax(0,1fr))", n));
    }
    if let Some(k) = u.strip_prefix("col-span-") {
        let n: u32 = k.parse().ok()?;
        return d(format!("grid-column:span {} / span {}", n, n));
    }
    if let Some(k) = u.strip_prefix("row-span-") {
        let n: u32 = k.parse().ok()?;
        return d(format!("grid-row:span {} / span {}", n, n));
    }
    if let Some(k) = u.strip_prefix("col-start-") {
        return d(format!("grid-column-start:{}", k));
    }
    if let Some(k) = u.strip_prefix("col-end-") {
        return d(format!("grid-column-end:{}", k));
    }
    if let Some(k) = u.strip_prefix("row-start-") {
        return d(format!("grid-row-start:{}", k));
    }
    if let Some(k) = u.strip_prefix("order-") {
        let v = match k {
            "first" => String::from("-9999"),
            "last" => String::from("9999"),
            "none" => String::from("0"),
            _ => k.parse::<i32>().ok()?.to_string_signed(negative),
        };
        return d(format!("order:{}", v));
    }
    if let Some(k) = u.strip_prefix("basis-") {
        return d(format!("flex-basis:{}", size_value(k, true)?));
    }
    if let Some(k) = u.strip_prefix("grow-") {
        return d(format!("flex-grow:{}", k));
    }
    if let Some(k) = u.strip_prefix("shrink-") {
        return d(format!("flex-shrink:{}", k));
    }
    if let Some(k) = u.strip_prefix("flex-") {
        if let Some(a) = arbitrary(k) {
            return d(format!("flex:{}", a));
        }
        return None;
    }
    if let Some(k) = u.strip_prefix("z-") {
        let v = if k == "auto" { String::from("auto") } else { arbitrary(k).unwrap_or_else(|| String::from(k)) };
        return d(format!("z-index:{}{}", if negative { "-" } else { "" }, v));
    }
    if let Some(k) = u.strip_prefix("opacity-") {
        let v: f32 = if let Some(a) = arbitrary(k) { a.parse().ok()? } else { k.parse::<f32>().ok()? / 100.0 };
        return d(format!("opacity:{}", v));
    }
    // Typography
    if let Some(k) = u.strip_prefix("text-") {
        if let Some((sz, lh)) = text_size(k.split('/').next().unwrap_or(k)) {
            let lh2 = k.split('/').nth(1).and_then(spacing).unwrap_or_else(|| String::from(lh));
            return d(format!("font-size:{};line-height:{}", sz, lh2));
        }
        if let Some(a) = arbitrary(k) {
            let first = a.chars().next().unwrap_or(' ');
            if first.is_ascii_digit() || first == '.' || a.starts_with("calc") || a.starts_with("clamp") {
                return d(format!("font-size:{}", a));
            }
            return d(format!("color:{}", a));
        }
        return d(format!("color:{}", color_value(k)?));
    }
    if let Some(k) = u.strip_prefix("font-") {
        if let Some(a) = arbitrary(k) {
            if a.chars().all(|c| c.is_ascii_digit()) {
                return d(format!("font-weight:{}", a));
            }
            return d(format!("font-family:{}", a));
        }
        return None;
    }
    if let Some(k) = u.strip_prefix("leading-") {
        let v = spacing(k)?;
        return d(format!("line-height:{}", v));
    }
    if let Some(k) = u.strip_prefix("tracking-") {
        return d(format!("letter-spacing:{}", arbitrary(k)?));
    }
    if let Some(k) = u.strip_prefix("indent-") {
        return d(format!("text-indent:{}", neg(spacing(k)?, negative)));
    }
    if let Some(k) = u.strip_prefix("decoration-") {
        return d(format!("text-decoration-color:{}", color_value(k)?));
    }
    if let Some(k) = u.strip_prefix("columns-") {
        return d(format!("columns:{}", k));
    }
    // Backgrounds
    if let Some(k) = u.strip_prefix("bg-") {
        if let Some(a) = arbitrary(k) {
            if a.starts_with("url(") || a.contains("gradient(") {
                return d(format!("background-image:{}", a));
            }
        }
        return d(format!("background-color:{}", color_value(k)?));
    }
    if let Some(k) = u.strip_prefix("from-") {
        let c = color_value(k)?;
        return d(format!("--tw-gradient-from:{c};--tw-gradient-to:transparent;--tw-gradient-stops:var(--tw-gradient-from), var(--tw-gradient-to)", c = c));
    }
    if let Some(k) = u.strip_prefix("via-") {
        let c = color_value(k)?;
        return d(format!("--tw-gradient-stops:var(--tw-gradient-from), {}, var(--tw-gradient-to)", c));
    }
    if let Some(k) = u.strip_prefix("to-") {
        return d(format!("--tw-gradient-to:{}", color_value(k)?));
    }
    // Borders
    if let Some(k) = u.strip_prefix("rounded") {
        let k = k.strip_prefix('-').unwrap_or(k);
        // rounded-t-lg, rounded-tl-md…
        for (side, corners) in [
            ("t", &["top-left", "top-right"][..]),
            ("b", &["bottom-left", "bottom-right"][..]),
            ("l", &["top-left", "bottom-left"][..]),
            ("r", &["top-right", "bottom-right"][..]),
            ("s", &["top-left", "bottom-left"][..]),
            ("e", &["top-right", "bottom-right"][..]),
            ("tl", &["top-left"][..]),
            ("tr", &["top-right"][..]),
            ("bl", &["bottom-left"][..]),
            ("br", &["bottom-right"][..]),
        ] {
            let rest = if k == side {
                Some("")
            } else {
                k.strip_prefix(side).and_then(|r| r.strip_prefix('-'))
            };
            if let Some(r) = rest {
                if let Some(v) = radius(r) {
                    let mut s = String::new();
                    for c in corners {
                        s.push_str(&format!("border-{}-radius:{};", c, v));
                    }
                    return d(s);
                }
            }
        }
        return d(format!("border-radius:{}", radius(k)?));
    }
    if let Some(k) = u.strip_prefix("border-") {
        // border-2, border-t-2, border-x-0, border-red-500, border-t-gray-200
        let (side, rest) = match k.split_once('-') {
            Some((s, r)) if matches!(s, "t" | "r" | "b" | "l" | "x" | "y" | "s" | "e") => (s, r),
            _ if matches!(k, "t" | "r" | "b" | "l" | "x" | "y") => (k, "1"),
            _ => ("", k),
        };
        let side_props: &[&str] = match side {
            "t" => &["top"],
            "r" | "e" => &["right"],
            "b" => &["bottom"],
            "l" | "s" => &["left"],
            "x" => &["left", "right"],
            "y" => &["top", "bottom"],
            _ => &["top", "right", "bottom", "left"],
        };
        let width = if let Ok(n) = rest.parse::<u32>() {
            Some(format!("{}px", n))
        } else if let Some(a) = arbitrary(rest) {
            if a.ends_with("px") || a.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                Some(a)
            } else {
                None
            }
        } else {
            None
        };
        let mut s = String::new();
        if let Some(w) = width {
            for p in side_props {
                s.push_str(&format!("border-{p}-width:{w};border-{p}-style:solid;", p = p, w = w));
            }
            return d(s);
        }
        let c = color_value(rest)?;
        for p in side_props {
            s.push_str(&format!("border-{}-color:{};", p, c));
        }
        return d(s);
    }
    // Transforms
    if let Some(k) = u.strip_prefix("translate-x-") {
        return d(format!("transform:translateX({})", neg(size_value(k, true)?, negative)));
    }
    if let Some(k) = u.strip_prefix("translate-y-") {
        return d(format!("transform:translateY({})", neg(size_value(k, false)?, negative)));
    }
    if let Some(k) = u.strip_prefix("scale-") {
        if k == "0" {
            return d(String::from("transform:scale(0)"));
        }
        return d(String::new());
    }
    if u.starts_with("ring-") || u.starts_with("outline-") || u.starts_with("shadow-") || u.starts_with("duration-")
        || u.starts_with("delay-") || u.starts_with("ease-") || u.starts_with("transition-") || u.starts_with("rotate-")
        || u.starts_with("skew-") || u.starts_with("blur-") || u.starts_with("backdrop-") || u.starts_with("cursor-")
        || u.starts_with("fill-") || u.starts_with("stroke-") || u.starts_with("caret-") || u.starts_with("accent-")
        || u.starts_with("placeholder-") || u.starts_with("scroll-") || u.starts_with("snap-") || u.starts_with("animate-")
        || u.starts_with("underline-offset-") || u.starts_with("line-clamp-") || u.starts_with("origin-") || u.starts_with("will-change-")
    {
        return d(String::new());
    }
    None
}

trait SignedStr {
    fn to_string_signed(self, negative: bool) -> String;
}

impl SignedStr for i32 {
    fn to_string_signed(self, negative: bool) -> String {
        if negative {
            format!("-{}", self)
        } else {
            format!("{}", self)
        }
    }
}

fn escape_class(c: &str) -> String {
    let mut out = String::with_capacity(c.len() + 8);
    for (i, ch) in c.chars().enumerate() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            if i == 0 && ch.is_ascii_digit() {
                out.push_str(&format!("\\3{} ", ch));
            } else {
                out.push(ch);
            }
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

/// Splits `md:hover:bg-red-500` into variants and the utility (brackets are respected).
fn split_variants(c: &str) -> (Vec<&str>, &str) {
    let b = c.as_bytes();
    let mut depth = 0;
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, &ch) in b.iter().enumerate() {
        match ch {
            b'[' | b'(' => depth += 1,
            b']' | b')' => depth -= 1,
            b':' if depth == 0 => {
                parts.push(&c[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    (parts, &c[start..])
}

/// Generates CSS for the classes that are not already defined by the page's own stylesheets.
pub fn generate(classes: &BTreeSet<String>, defined: &BTreeSet<String>, uses_tailwind: bool) -> String {
    let mut base = String::new();
    let mut media: [(u32, String); 5] = [(640, String::new()), (768, String::new()), (1024, String::new()), (1280, String::new()), (1536, String::new())];
    let mut maxm: Vec<(u32, String)> = Vec::new();
    for cls in classes {
        if defined.contains(cls) {
            continue;
        }
        let (variants, util0) = split_variants(cls);
        let (important, util) = match util0.strip_prefix('!').or_else(|| util0.strip_suffix('!')) {
            Some(u) => (true, u),
            None => (false, util0),
        };
        // Without the Tailwind script, only accept unambiguous utilities on plain sites.
        if !uses_tailwind && variants.is_empty() && !looks_tailwind(util) {
            continue;
        }
        let mut min_w: Option<u32> = None;
        let mut max_w: Option<u32> = None;
        let mut pseudo = String::new();
        let mut skip = false;
        for v in &variants {
            match *v {
                "sm" => min_w = Some(640),
                "md" => min_w = Some(768),
                "lg" => min_w = Some(1024),
                "xl" => min_w = Some(1280),
                "2xl" => min_w = Some(1536),
                "max-sm" => max_w = Some(639),
                "max-md" => max_w = Some(767),
                "max-lg" => max_w = Some(1023),
                "max-xl" => max_w = Some(1279),
                "max-2xl" => max_w = Some(1535),
                "first" => pseudo.push_str(":first-child"),
                "last" => pseudo.push_str(":last-child"),
                "odd" => pseudo.push_str(":nth-child(odd)"),
                "even" => pseudo.push_str(":nth-child(even)"),
                "only" => pseudo.push_str(":only-child"),
                "empty" => pseudo.push_str(":empty"),
                "disabled" => pseudo.push_str(":disabled"),
                "motion-safe" | "light" | "print:hidden" | "supports-grid" | "ltr" => {}
                "before" | "after" => skip = true,
                _ => skip = true, // hover:, focus:, dark:, group-hover:… are interaction states
            }
        }
        if skip {
            continue;
        }
        let Some(out) = utility(util) else { continue };
        let sel = format!(".{}{}", escape_class(cls), pseudo);
        let (sel, decls) = match out {
            Out::Decls(dc) => (sel, dc),
            Out::Child(suffix, dc) => (format!("{}{}", sel, suffix), dc),
        };
        if decls.is_empty() {
            continue;
        }
        let decls = if important {
            decls.split(';').filter(|x| !x.is_empty()).map(|x| format!("{} !important", x)).collect::<Vec<_>>().join(";")
        } else {
            decls
        };
        let rule = format!("{}{{{}}}\n", sel, decls);
        if let Some(mw) = min_w {
            if let Some(slot) = media.iter_mut().find(|(w, _)| *w == mw) {
                slot.1.push_str(&rule);
            }
        } else if let Some(xw) = max_w {
            maxm.push((xw, rule));
        } else {
            base.push_str(&rule);
        }
    }
    // Containers get their responsive max-widths.
    if classes.contains("container") && !defined.contains("container") {
        for (w, slot) in media.iter_mut() {
            slot.push_str(&format!(".container{{max-width:{}px}}\n", w));
        }
    }
    let mut css = base;
    for (w, rules) in media.iter() {
        if !rules.is_empty() {
            css.push_str(&format!("@media (min-width:{}px){{\n{}}}\n", w, rules));
        }
    }
    for (w, rule) in maxm {
        css.push_str(&format!("@media (max-width:{}px){{{}}}\n", w, rule));
    }
    css
}

/// Heuristic for pages that ship compiled Tailwind or use similar names without the CDN.
fn looks_tailwind(u: &str) -> bool {
    let u = u.trim_start_matches('-');
    const PREFIXES: &[&str] = &[
        "p-", "px-", "py-", "pt-", "pb-", "pl-", "pr-", "m-", "mx-", "my-", "mt-", "mb-", "ml-", "mr-", "w-", "h-", "min-w-",
        "max-w-", "min-h-", "max-h-", "gap-", "space-x-", "space-y-", "grid-cols-", "col-span-", "text-", "bg-", "border-",
        "rounded", "shadow", "font-", "leading-", "tracking-", "items-", "justify-", "flex-", "inset-", "top-", "left-",
        "right-", "bottom-", "z-", "opacity-", "from-", "to-", "via-", "divide-", "size-", "basis-", "order-",
    ];
    if PREFIXES.iter().any(|p| u.starts_with(p)) {
        // Ignore BEM-ish names like "text-block__title".
        return !u.contains("__") && !u.contains("--");
    }
    matches!(
        u,
        "flex" | "grid" | "hidden" | "block" | "inline-block" | "inline-flex" | "relative" | "absolute" | "fixed" | "sticky"
            | "italic" | "uppercase" | "underline" | "truncate" | "container" | "mx-auto" | "sr-only" | "shrink-0" | "grow"
            | "flex-1" | "flex-col" | "flex-wrap" | "items-center" | "justify-center" | "justify-between" | "text-center"
            | "font-bold" | "font-semibold" | "font-medium" | "border" | "rounded" | "shadow" | "overflow-hidden"
            | "w-full" | "h-full" | "invisible" | "visible"
    )
}
