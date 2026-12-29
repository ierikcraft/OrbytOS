//! OrbytShell language and extended command set.
//!
//! Parsing: quotes ('...' and "..."), backslash escapes, `$VAR` / `${VAR}` / `$?`, `~`,
//! globs (`*`, `?`, `[...]`), pipes `|`, redirections `>`, `>>`, `<`, lists `;`, `&&`, `||`,
//! comments `#`, aliases and `VAR=value` assignments.
//!
//! Commands here are pure text tools that read stdin and write stdout (with ANSI colors),
//! so they compose in pipelines. Commands that drive the UI (open, theme, kit, …) stay in
//! `terminal.rs`; anything not handled here falls back to them.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use orbyt_kernel::{fs, io, memory, net, pci, rtc, task, timer};

// ───────────────────────────── environment ─────────────────────────────

pub struct ShellEnv {
    pub vars: BTreeMap<String, String>,
    pub aliases: BTreeMap<String, String>,
    pub last_status: i32,
    rng: u64,
}

impl ShellEnv {
    pub fn new() -> ShellEnv {
        let mut vars = BTreeMap::new();
        for (k, v) in [
            ("HOME", "/Users/orbyt"),
            ("USER", "orbyt"),
            ("LOGNAME", "orbyt"),
            ("SHELL", "/System/bin/orbytsh"),
            ("HOSTNAME", "orbytos"),
            ("TERM", "orbyt-256color"),
            ("LANG", "es_ES.UTF-8"),
            ("PATH", "/System/bin:/Users/orbyt/bin"),
            ("EDITOR", "notes"),
            ("OS", "OrbytOS"),
        ] {
            vars.insert(String::from(k), String::from(v));
        }
        let mut aliases = BTreeMap::new();
        for (k, v) in [("ll", "ls -l"), ("la", "ls -la"), ("l", "ls"), ("..", "cd .."), ("cls", "clear"), ("dir", "ls")] {
            aliases.insert(String::from(k), String::from(v));
        }
        ShellEnv { vars, aliases, last_status: 0, rng: timer::uptime_ms() ^ 0x9E37_79B9_7F4A_7C15 }
    }

    pub fn rand(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng ^ timer::ticks();
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

impl Default for ShellEnv {
    fn default() -> Self {
        Self::new()
    }
}

// ───────────────────────────── parsing ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sep {
    Seq,
    And,
    Or,
}

#[derive(Clone, Debug, Default)]
pub struct Stage {
    pub argv: Vec<String>,
    pub out: Option<(String, bool)>,
    pub input: Option<String>,
    pub assigns: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
enum Tok {
    Word(String, bool), // (text, has unquoted glob chars)
    Pipe,
    And,
    Or,
    Semi,
    Gt,
    GtGt,
    Lt,
}

fn tokenize(line: &str, env: &ShellEnv) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut glob = false;
    let flush = |cur: &mut String, in_word: &mut bool, glob: &mut bool, out: &mut Vec<Tok>| {
        if *in_word {
            out.push(Tok::Word(core::mem::take(cur), *glob));
        }
        *in_word = false;
        *glob = false;
    };
    let expand_var = |c: &[char], i: &mut usize, cur: &mut String| {
        // at '$'
        *i += 1;
        if *i < c.len() && c[*i] == '?' {
            *i += 1;
            cur.push_str(&format!("{}", env.last_status));
            return;
        }
        if *i < c.len() && c[*i] == '$' {
            *i += 1;
            cur.push_str("1");
            return;
        }
        let braced = *i < c.len() && c[*i] == '{';
        if braced {
            *i += 1;
        }
        let start = *i;
        while *i < c.len() && (c[*i].is_ascii_alphanumeric() || c[*i] == '_') {
            *i += 1;
        }
        let name: String = c[start..*i].iter().collect();
        if braced && *i < c.len() && c[*i] == '}' {
            *i += 1;
        }
        if name.is_empty() {
            cur.push('$');
            return;
        }
        if let Some(v) = env.vars.get(&name) {
            cur.push_str(v);
        } else if name == "PWD" {
            // filled by caller via vars
        } else if name == "RANDOM" {
            cur.push_str(&format!("{}", (timer::ticks() * 2_654_435_761) % 32768));
        }
    };
    while i < c.len() {
        let ch = c[i];
        match ch {
            ' ' | '\t' => {
                flush(&mut cur, &mut in_word, &mut glob, &mut out);
                i += 1;
            }
            '#' if !in_word => break,
            '\'' => {
                in_word = true;
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    cur.push(c[i]);
                    i += 1;
                }
                if i >= c.len() {
                    return Err(String::from("comilla simple sin cerrar"));
                }
                i += 1;
            }
            '"' => {
                in_word = true;
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() && matches!(c[i + 1], '"' | '\\' | '$' | '`') {
                        cur.push(c[i + 1]);
                        i += 2;
                    } else if c[i] == '$' {
                        expand_var(&c, &mut i, &mut cur);
                    } else {
                        cur.push(c[i]);
                        i += 1;
                    }
                }
                if i >= c.len() {
                    return Err(String::from("comilla doble sin cerrar"));
                }
                i += 1;
            }
            '\\' => {
                in_word = true;
                if i + 1 < c.len() {
                    cur.push(c[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            '$' => {
                in_word = true;
                expand_var(&c, &mut i, &mut cur);
            }
            '~' if !in_word && (i + 1 >= c.len() || c[i + 1] == '/' || c[i + 1] == ' ') => {
                in_word = true;
                cur.push_str(env.vars.get("HOME").map(|s| s.as_str()).unwrap_or("/Users/orbyt"));
                i += 1;
            }
            '|' => {
                flush(&mut cur, &mut in_word, &mut glob, &mut out);
                if i + 1 < c.len() && c[i + 1] == '|' {
                    out.push(Tok::Or);
                    i += 2;
                } else {
                    out.push(Tok::Pipe);
                    i += 1;
                }
            }
            '&' if i + 1 < c.len() && c[i + 1] == '&' => {
                flush(&mut cur, &mut in_word, &mut glob, &mut out);
                out.push(Tok::And);
                i += 2;
            }
            ';' => {
                flush(&mut cur, &mut in_word, &mut glob, &mut out);
                out.push(Tok::Semi);
                i += 1;
            }
            '>' => {
                // `2>` / `2>&1` are accepted and treated as stdout
                if in_word && cur == "2" {
                    cur.clear();
                    in_word = false;
                }
                flush(&mut cur, &mut in_word, &mut glob, &mut out);
                if i + 1 < c.len() && c[i + 1] == '>' {
                    out.push(Tok::GtGt);
                    i += 2;
                } else if i + 2 < c.len() && c[i + 1] == '&' && c[i + 2] == '1' {
                    i += 3; // 2>&1: merge (stderr already goes to stdout)
                } else {
                    out.push(Tok::Gt);
                    i += 1;
                }
            }
            '<' => {
                flush(&mut cur, &mut in_word, &mut glob, &mut out);
                out.push(Tok::Lt);
                i += 1;
            }
            '*' | '?' | '[' => {
                in_word = true;
                glob = true;
                cur.push(ch);
                i += 1;
            }
            _ => {
                in_word = true;
                cur.push(ch);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut in_word, &mut glob, &mut out);
    Ok(out)
}

fn expand_glob(word: &str, cwd: &str) -> Vec<String> {
    // Only the last path component may contain wildcards.
    let (dir, pat) = match word.rfind('/') {
        Some(p) => (&word[..p + 1], &word[p + 1..]),
        None => ("", word),
    };
    if dir.contains('*') || dir.contains('?') {
        return vec![String::from(word)];
    }
    let abs_dir = fs::normalize_path(cwd, if dir.is_empty() { "." } else { dir });
    let mut out = Vec::new();
    if let Ok(entries) = fs::list_dir(&abs_dir) {
        for e in entries {
            if e.name.starts_with('.') && !pat.starts_with('.') {
                continue;
            }
            if glob_match(pat, &e.name) {
                out.push(format!("{}{}", dir, e.name));
            }
        }
    }
    out.sort();
    if out.is_empty() {
        out.push(String::from(word));
    }
    out
}

/// Parses a command line into pipelines joined by `;`, `&&`, `||`.
pub fn parse(line: &str, env: &ShellEnv, cwd: &str) -> Result<Vec<(Vec<Stage>, Sep)>, String> {
    let toks = tokenize(line, env)?;
    let mut list: Vec<(Vec<Stage>, Sep)> = Vec::new();
    let mut pipe: Vec<Stage> = Vec::new();
    let mut st = Stage::default();
    let mut it = toks.into_iter().peekable();
    let mut sep_before = Sep::Seq;
    let finish_stage = |st: &mut Stage, pipe: &mut Vec<Stage>| -> Result<(), String> {
        if st.argv.is_empty() && st.assigns.is_empty() {
            return Err(String::from("error de sintaxis: comando vacío"));
        }
        pipe.push(core::mem::take(st));
        Ok(())
    };
    while let Some(t) = it.next() {
        match t {
            Tok::Word(w, g) => {
                // VAR=value before the command name
                if st.argv.is_empty() {
                    if let Some(eq) = w.find('=') {
                        let name = &w[..eq];
                        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.chars().next().unwrap().is_ascii_digit() {
                            st.assigns.push((String::from(name), String::from(&w[eq + 1..])));
                            continue;
                        }
                    }
                }
                if g {
                    st.argv.extend(expand_glob(&w, cwd));
                } else {
                    st.argv.push(w);
                }
            }
            Tok::Gt | Tok::GtGt => {
                let append = matches!(t, Tok::GtGt);
                match it.next() {
                    Some(Tok::Word(f, _)) => st.out = Some((f, append)),
                    _ => return Err(String::from("error de sintaxis: falta el archivo tras '>'")),
                }
            }
            Tok::Lt => match it.next() {
                Some(Tok::Word(f, _)) => st.input = Some(f),
                _ => return Err(String::from("error de sintaxis: falta el archivo tras '<'")),
            },
            Tok::Pipe => finish_stage(&mut st, &mut pipe)?,
            Tok::And | Tok::Or | Tok::Semi => {
                if st.argv.is_empty() && st.assigns.is_empty() && pipe.is_empty() {
                    if matches!(t, Tok::Semi) {
                        continue;
                    }
                    return Err(String::from("error de sintaxis cerca de '&&' / '||'"));
                }
                finish_stage(&mut st, &mut pipe)?;
                list.push((core::mem::take(&mut pipe), sep_before));
                sep_before = match t {
                    Tok::And => Sep::And,
                    Tok::Or => Sep::Or,
                    _ => Sep::Seq,
                };
            }
        }
    }
    if !st.argv.is_empty() || !st.assigns.is_empty() {
        finish_stage(&mut st, &mut pipe)?;
    }
    if !pipe.is_empty() {
        list.push((pipe, sep_before));
    } else if matches!(sep_before, Sep::And | Sep::Or) {
        return Err(String::from("error de sintaxis: falta un comando al final"));
    }
    // aliases (first word of each stage, non-recursive)
    for (p, _) in list.iter_mut() {
        for s in p.iter_mut() {
            if let Some(first) = s.argv.first() {
                if let Some(a) = env.aliases.get(first) {
                    let a = a.clone();
                    if let Ok(toks) = tokenize(&a, env) {
                        let mut words: Vec<String> = toks
                            .into_iter()
                            .filter_map(|t| if let Tok::Word(w, _) = t { Some(w) } else { None })
                            .collect();
                        words.extend(s.argv.drain(1..));
                        s.argv = words;
                    }
                }
            }
        }
    }
    Ok(list)
}

// ───────────────────────────── glob & regex ─────────────────────────────

pub fn glob_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    fn rec(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        match p[0] {
            '*' => (0..=t.len()).any(|k| rec(&p[1..], &t[k..])),
            '?' => !t.is_empty() && rec(&p[1..], &t[1..]),
            '[' => {
                if t.is_empty() {
                    return false;
                }
                let Some(end) = p.iter().position(|&c| c == ']') else { return p[0] == t[0] && rec(&p[1..], &t[1..]) };
                let set = &p[1..end];
                let (neg, set) = if set.first() == Some(&'!') || set.first() == Some(&'^') { (true, &set[1..]) } else { (false, set) };
                let mut hit = false;
                let mut k = 0;
                while k < set.len() {
                    if k + 2 < set.len() && set[k + 1] == '-' {
                        if t[0] >= set[k] && t[0] <= set[k + 2] {
                            hit = true;
                        }
                        k += 3;
                    } else {
                        if t[0] == set[k] {
                            hit = true;
                        }
                        k += 1;
                    }
                }
                hit != neg && rec(&p[end + 1..], &t[1..])
            }
            c => !t.is_empty() && t[0] == c && rec(&p[1..], &t[1..]),
        }
    }
    rec(&p, &t)
}

#[derive(Clone, Debug)]
enum Atom {
    Ch(char),
    Any,
    Class(Vec<(char, char)>, bool),
    Group(Vec<Vec<Node>>),
}

#[derive(Clone, Debug)]
struct Node {
    atom: Atom,
    min: u32,
    max: u32,
}

/// A small backtracking regex: literals, `.`, `[...]`, `\d \w \s \D \W \S`, `*`, `+`, `?`,
/// `{n,m}`, `^`, `$`, groups `( )` and alternation `|`.
#[derive(Clone, Debug)]
pub struct Regex {
    alts: Vec<Vec<Node>>,
    start: bool,
    end: bool,
    icase: bool,
}

fn class_escape(c: char) -> Option<(Vec<(char, char)>, bool)> {
    Some(match c {
        'd' => (vec![('0', '9')], false),
        'D' => (vec![('0', '9')], true),
        'w' => (vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], false),
        'W' => (vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')], true),
        's' => (vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')], false),
        'S' => (vec![(' ', ' '), ('\t', '\t'), ('\n', '\n'), ('\r', '\r')], true),
        _ => return None,
    })
}

fn parse_alts(p: &[char], i: &mut usize, depth: u32) -> Result<Vec<Vec<Node>>, String> {
    let mut alts = vec![Vec::new()];
    while *i < p.len() {
        let c = p[*i];
        let atom = match c {
            '|' => {
                *i += 1;
                alts.push(Vec::new());
                continue;
            }
            ')' if depth > 0 => break,
            '(' => {
                *i += 1;
                if *i + 1 < p.len() && p[*i] == '?' && p[*i + 1] == ':' {
                    *i += 2;
                }
                let g = parse_alts(p, i, depth + 1)?;
                if *i >= p.len() || p[*i] != ')' {
                    return Err(String::from("paréntesis sin cerrar"));
                }
                *i += 1;
                Atom::Group(g)
            }
            '.' => {
                *i += 1;
                Atom::Any
            }
            '[' => {
                *i += 1;
                let mut neg = false;
                if *i < p.len() && p[*i] == '^' {
                    neg = true;
                    *i += 1;
                }
                let mut set = Vec::new();
                let mut first = true;
                while *i < p.len() && (p[*i] != ']' || first) {
                    first = false;
                    let mut a = p[*i];
                    if a == '\\' && *i + 1 < p.len() {
                        *i += 1;
                        if let Some((cls, false)) = class_escape(p[*i]) {
                            set.extend(cls);
                            *i += 1;
                            continue;
                        }
                        a = match p[*i] {
                            'n' => '\n',
                            't' => '\t',
                            x => x,
                        };
                    }
                    if *i + 2 < p.len() && p[*i + 1] == '-' && p[*i + 2] != ']' {
                        set.push((a, p[*i + 2]));
                        *i += 3;
                    } else {
                        set.push((a, a));
                        *i += 1;
                    }
                }
                if *i >= p.len() {
                    return Err(String::from("corchete sin cerrar"));
                }
                *i += 1;
                Atom::Class(set, neg)
            }
            '\\' if *i + 1 < p.len() => {
                *i += 2;
                let e = p[*i - 1];
                if let Some((cls, neg)) = class_escape(e) {
                    Atom::Class(cls, neg)
                } else {
                    Atom::Ch(match e {
                        'n' => '\n',
                        't' => '\t',
                        x => x,
                    })
                }
            }
            _ => {
                *i += 1;
                Atom::Ch(c)
            }
        };
        let (mut min, mut max) = (1u32, 1u32);
        if *i < p.len() {
            match p[*i] {
                '*' => {
                    min = 0;
                    max = u32::MAX;
                    *i += 1;
                }
                '+' => {
                    max = u32::MAX;
                    *i += 1;
                }
                '?' => {
                    min = 0;
                    *i += 1;
                }
                '{' => {
                    let close = p[*i..].iter().position(|&c| c == '}').map(|k| *i + k);
                    if let Some(cl) = close {
                        let inner: String = p[*i + 1..cl].iter().collect();
                        let mut parts = inner.split(',');
                        let a = parts.next().and_then(|s| s.trim().parse::<u32>().ok());
                        if let Some(a) = a {
                            min = a;
                            max = match parts.next() {
                                None => a,
                                Some(s) if s.trim().is_empty() => u32::MAX,
                                Some(s) => s.trim().parse::<u32>().unwrap_or(a),
                            };
                            *i = cl + 1;
                        }
                    }
                }
                _ => {}
            }
        }
        alts.last_mut().unwrap().push(Node { atom, min, max });
    }
    Ok(alts)
}

impl Regex {
    pub fn new(pat: &str, icase: bool) -> Result<Regex, String> {
        let mut p: Vec<char> = if icase { pat.to_lowercase().chars().collect() } else { pat.chars().collect() };
        let start = p.first() == Some(&'^');
        if start {
            p.remove(0);
        }
        let end = p.last() == Some(&'$') && !(p.len() >= 2 && p[p.len() - 2] == '\\');
        if end {
            p.pop();
        }
        let mut i = 0;
        let alts = parse_alts(&p, &mut i, 0)?;
        Ok(Regex { alts, start, end, icase })
    }

    fn atom_match(a: &Atom, c: char) -> bool {
        match a {
            Atom::Ch(x) => *x == c,
            Atom::Any => c != '\n',
            Atom::Class(set, neg) => set.iter().any(|&(lo, hi)| c >= lo && c <= hi) != *neg,
            Atom::Group(_) => false,
        }
    }

    /// Matches `nodes` at `pos`; calls `k(end)` for continuation (backtracking).
    fn m(nodes: &[Node], t: &[char], pos: usize, k: &mut dyn FnMut(usize) -> bool) -> bool {
        let Some(n) = nodes.first() else { return k(pos) };
        let rest = &nodes[1..];
        if let Atom::Group(alts) = &n.atom {
            // repeat group greedily (bounded)
            fn rep(alts: &[Vec<Node>], n: &Node, rest: &[Node], t: &[char], pos: usize, count: u32, k: &mut dyn FnMut(usize) -> bool) -> bool {
                if count < n.max && count < 1000 {
                    for alt in alts {
                        let mut tried = false;
                        if Regex::m(alt, t, pos, &mut |e| {
                            if e == pos {
                                return false; // empty iteration
                            }
                            tried = true;
                            rep(alts, n, rest, t, e, count + 1, k)
                        }) {
                            return true;
                        }
                        let _ = tried;
                    }
                }
                count >= n.min && Regex::m(rest, t, pos, k)
            }
            return rep(alts, n, rest, t, pos, 0, k);
        }
        // count max repetitions available
        let mut cnt = 0usize;
        while (cnt as u32) < n.max && pos + cnt < t.len() && Self::atom_match(&n.atom, t[pos + cnt]) {
            cnt += 1;
        }
        if (cnt as u32) < n.min {
            return false;
        }
        let mut c = cnt as i64;
        while c >= n.min as i64 {
            if Self::m(rest, t, pos + c as usize, k) {
                return true;
            }
            c -= 1;
        }
        false
    }

    /// First match `(start, end)` in char indices.
    pub fn find_chars(&self, t: &[char], from: usize) -> Option<(usize, usize)> {
        let last = if self.start { from.min(0) } else { t.len() };
        let mut s = from;
        while s <= last.max(from) && s <= t.len() {
            if self.start && s != 0 {
                break;
            }
            for alt in &self.alts {
                let mut found = None;
                let end_req = self.end;
                if Self::m(alt, t, s, &mut |e| {
                    if end_req && e != t.len() {
                        return false;
                    }
                    found = Some(e);
                    true
                }) {
                    return Some((s, found.unwrap_or(s)));
                }
            }
            s += 1;
        }
        None
    }

    pub fn find(&self, text: &str) -> Option<(usize, usize)> {
        let t: Vec<char> = if self.icase { text.to_lowercase().chars().collect() } else { text.chars().collect() };
        self.find_chars(&t, 0)
    }

    pub fn is_match(&self, text: &str) -> bool {
        self.find(text).is_some()
    }

    /// Replaces the first (or every) match; `&` in `rep` is the matched text.
    pub fn replace(&self, text: &str, rep: &str, global: bool) -> String {
        let orig: Vec<char> = text.chars().collect();
        let t: Vec<char> = if self.icase { text.to_lowercase().chars().collect() } else { orig.clone() };
        let mut out = String::new();
        let mut pos = 0;
        let mut guard = 0;
        while pos <= t.len() && guard < 10_000 {
            guard += 1;
            let Some((s, e)) = self.find_chars(&t, pos) else { break };
            out.extend(orig[pos..s].iter());
            let m: String = orig[s..e].iter().collect();
            let mut rc = rep.chars().peekable();
            while let Some(c) = rc.next() {
                match c {
                    '&' => out.push_str(&m),
                    '\\' => match rc.next() {
                        Some('n') => out.push('\n'),
                        Some('t') => out.push('\t'),
                        Some(x) => out.push(x),
                        None => {}
                    },
                    _ => out.push(c),
                }
            }
            if e == s {
                if s < orig.len() {
                    out.push(orig[s]);
                }
                pos = s + 1;
            } else {
                pos = e;
            }
            if !global {
                break;
            }
        }
        if pos < orig.len() {
            out.extend(orig[pos..].iter());
        }
        out
    }
}

// ───────────────────────────── math ─────────────────────────────

fn fabs(x: f64) -> f64 {
    if x < 0.0 {
        -x
    } else {
        x
    }
}
fn ffloor(x: f64) -> f64 {
    if !x.is_finite() || fabs(x) > 4.5e15 {
        return x;
    }
    let t = x as i64 as f64;
    if t > x {
        t - 1.0
    } else {
        t
    }
}
pub(crate) fn fsqrt(x: f64) -> f64 {
    if x <= 0.0 {
        return if x == 0.0 { 0.0 } else { f64::NAN };
    }
    let mut y = f64::from_bits((x.to_bits() >> 1) + 0x1ff8_0000_0000_0000);
    for _ in 0..6 {
        y = 0.5 * (y + x / y);
    }
    y
}
const PI: f64 = core::f64::consts::PI;
pub(crate) fn fexp(x: f64) -> f64 {
    if x > 709.0 {
        return f64::INFINITY;
    }
    if x < -745.0 {
        return 0.0;
    }
    // e^x = 2^k * e^r
    let ln2 = core::f64::consts::LN_2;
    let k = ffloor(x / ln2 + 0.5);
    let r = x - k * ln2;
    let mut term = 1.0;
    let mut sum = 1.0;
    for n in 1..25 {
        term *= r / n as f64;
        sum += term;
    }
    let ki = k as i64;
    sum * f64::from_bits(((1023 + ki) as u64) << 52)
}
pub(crate) fn fln(x: f64) -> f64 {
    if x <= 0.0 {
        return f64::NAN;
    }
    // x = m * 2^e, ln x = ln m + e ln2, ln m via atanh series
    let bits = x.to_bits();
    let e = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    let y = (m - 1.0) / (m + 1.0);
    let y2 = y * y;
    let mut term = y;
    let mut sum = 0.0;
    let mut n = 1.0;
    for _ in 0..40 {
        sum += term / n;
        term *= y2;
        n += 2.0;
    }
    2.0 * sum + e as f64 * core::f64::consts::LN_2
}
pub(crate) fn fsin(x: f64) -> f64 {
    let tau = 2.0 * PI;
    let mut x = x - ffloor(x / tau) * tau;
    if x > PI {
        x -= tau;
    }
    let mut term = x;
    let mut sum = x;
    for n in 1..14 {
        term *= -x * x / ((2 * n) as f64 * (2 * n + 1) as f64);
        sum += term;
    }
    sum
}
pub(crate) fn fcos(x: f64) -> f64 {
    fsin(x + PI / 2.0)
}
pub(crate) fn fpow(a: f64, b: f64) -> f64 {
    if b == ffloor(b) && fabs(b) < 1e9 {
        let mut e = fabs(b) as u64;
        let mut base = a;
        let mut r = 1.0;
        while e > 0 {
            if e & 1 == 1 {
                r *= base;
            }
            base *= base;
            e >>= 1;
        }
        return if b < 0.0 { 1.0 / r } else { r };
    }
    fexp(b * fln(a))
}

struct Calc<'a> {
    t: &'a [u8],
    i: usize,
}

impl<'a> Calc<'a> {
    fn ws(&mut self) {
        while self.i < self.t.len() && self.t[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.i < self.t.len() && self.t[self.i] == c {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expr(&mut self) -> Result<f64, String> {
        let mut v = self.term()?;
        loop {
            if self.eat(b'+') {
                v += self.term()?;
            } else if self.eat(b'-') {
                v -= self.term()?;
            } else {
                return Ok(v);
            }
        }
    }
    fn term(&mut self) -> Result<f64, String> {
        let mut v = self.power()?;
        loop {
            if self.eat(b'*') || self.eat(b'x') {
                v *= self.power()?;
            } else if self.eat(b'/') {
                let d = self.power()?;
                if d == 0.0 {
                    return Err(String::from("división por cero"));
                }
                v /= d;
            } else if self.eat(b'%') {
                let d = self.power()?;
                if d == 0.0 {
                    return Err(String::from("división por cero"));
                }
                v -= ffloor(v / d) * d;
            } else {
                return Ok(v);
            }
        }
    }
    fn power(&mut self) -> Result<f64, String> {
        let b = self.unary()?;
        if self.eat(b'^') {
            let e = self.power()?;
            return Ok(fpow(b, e));
        }
        Ok(b)
    }
    fn unary(&mut self) -> Result<f64, String> {
        if self.eat(b'-') {
            return Ok(-self.unary()?);
        }
        if self.eat(b'+') {
            return self.unary();
        }
        let mut v = self.atom()?;
        while self.eat(b'!') {
            let n = v as u64;
            let mut f = 1.0;
            for k in 2..=n.min(170) {
                f *= k as f64;
            }
            v = f;
        }
        Ok(v)
    }
    fn atom(&mut self) -> Result<f64, String> {
        self.ws();
        if self.eat(b'(') {
            let v = self.expr()?;
            if !self.eat(b')') {
                return Err(String::from("falta ')'"));
            }
            return Ok(v);
        }
        let start = self.i;
        if self.i < self.t.len() && (self.t[self.i].is_ascii_digit() || self.t[self.i] == b'.') {
            if self.t[self.i] == b'0' && self.i + 1 < self.t.len() && (self.t[self.i + 1] == b'x' || self.t[self.i + 1] == b'b') {
                let radix = if self.t[self.i + 1] == b'x' { 16 } else { 2 };
                self.i += 2;
                let s0 = self.i;
                while self.i < self.t.len() && (self.t[self.i] as char).is_digit(radix) {
                    self.i += 1;
                }
                let s = core::str::from_utf8(&self.t[s0..self.i]).unwrap_or("0");
                return u64::from_str_radix(s, radix).map(|v| v as f64).map_err(|_| String::from("número inválido"));
            }
            while self.i < self.t.len() && (self.t[self.i].is_ascii_digit() || self.t[self.i] == b'.') {
                self.i += 1;
            }
            if self.i < self.t.len() && (self.t[self.i] == b'e' || self.t[self.i] == b'E') {
                let save = self.i;
                self.i += 1;
                if self.i < self.t.len() && (self.t[self.i] == b'-' || self.t[self.i] == b'+') {
                    self.i += 1;
                }
                if self.i < self.t.len() && self.t[self.i].is_ascii_digit() {
                    while self.i < self.t.len() && self.t[self.i].is_ascii_digit() {
                        self.i += 1;
                    }
                } else {
                    self.i = save;
                }
            }
            let s = core::str::from_utf8(&self.t[start..self.i]).unwrap_or("0");
            return s.parse::<f64>().map_err(|_| format!("número inválido: {}", s));
        }
        while self.i < self.t.len() && self.t[self.i].is_ascii_alphabetic() {
            self.i += 1;
        }
        let name = core::str::from_utf8(&self.t[start..self.i]).unwrap_or("").to_ascii_lowercase();
        match name.as_str() {
            "pi" => return Ok(PI),
            "e" => return Ok(core::f64::consts::E),
            "" => return Err(String::from("expresión incompleta")),
            _ => {}
        }
        if !self.eat(b'(') {
            return Err(format!("función o constante desconocida: {}", name));
        }
        let a = self.expr()?;
        let b = if self.eat(b',') { Some(self.expr()?) } else { None };
        if !self.eat(b')') {
            return Err(String::from("falta ')'"));
        }
        let deg = PI / 180.0;
        Ok(match name.as_str() {
            "sqrt" => fsqrt(a),
            "abs" => fabs(a),
            "sin" => fsin(a),
            "cos" => fcos(a),
            "tan" => fsin(a) / fcos(a),
            "sind" => fsin(a * deg),
            "cosd" => fcos(a * deg),
            "ln" => fln(a),
            "log" | "log10" => fln(a) / core::f64::consts::LN_10,
            "log2" => fln(a) / core::f64::consts::LN_2,
            "exp" => fexp(a),
            "floor" => ffloor(a),
            "ceil" => -ffloor(-a),
            "round" => ffloor(a + 0.5),
            "pow" => fpow(a, b.unwrap_or(2.0)),
            "min" => a.min(b.unwrap_or(a)),
            "max" => a.max(b.unwrap_or(a)),
            "hypot" => fsqrt(a * a + b.unwrap_or(0.0) * b.unwrap_or(0.0)),
            _ => return Err(format!("función desconocida: {}", name)),
        })
    }
}

pub fn calc(expr: &str) -> Result<f64, String> {
    let mut c = Calc { t: expr.as_bytes(), i: 0 };
    let v = c.expr()?;
    c.ws();
    if c.i != c.t.len() {
        return Err(format!("símbolo inesperado en la posición {}", c.i + 1));
    }
    Ok(v)
}

fn fmt_num(v: f64) -> String {
    if v.is_nan() {
        return String::from("NaN");
    }
    if v.is_infinite() {
        return String::from(if v > 0.0 { "∞" } else { "-∞" });
    }
    if v == ffloor(v) && fabs(v) < 1e15 {
        return format!("{}", v as i64);
    }
    let s = format!("{:.10}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    String::from(s)
}

// ───────────────────────────── hashes & encodings ─────────────────────────────

pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
        0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
        0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut msg = data.to_vec();
    let bitlen = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = v[7].wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let maj = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            let t2 = s0.wrapping_add(maj);
            v[7] = v[6];
            v[6] = v[5];
            v[5] = v[4];
            v[4] = v[3].wrapping_add(t1);
            v[3] = v[2];
            v[2] = v[1];
            v[1] = v[0];
            v[0] = t1.wrapping_add(t2);
        }
        for i in 0..8 {
            h[i] = h[i].wrapping_add(v[i]);
        }
    }
    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    out
}

pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4,
        11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    let mut msg = data.to_vec();
    let bitlen = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_le_bytes());
    for chunk in msg.chunks(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f2 = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f2.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for ch in data.chunks(3) {
        let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if ch.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if ch.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn b64_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

// ───────────────────────────── ANSI helpers ─────────────────────────────

pub const RESET: &str = "\x1b[0m";
pub fn fg(r: u8, g: u8, b: u8) -> String {
    format!("\x1b[38;2;{};{};{}m", r, g, b)
}
const BLUE: &str = "\x1b[38;2;104;182;255m";
const GREEN: &str = "\x1b[38;2;92;214;148m";
const RED: &str = "\x1b[38;2;248;113;113m";
const YELLOW: &str = "\x1b[38;2;250;204;21m";
const DIM: &str = "\x1b[38;2;145;154;170m";
const CYAN: &str = "\x1b[38;2;56;189;248m";
const MAGENTA: &str = "\x1b[38;2;232;121;249m";

fn hsv(h: f64) -> (u8, u8, u8) {
    let h = h - ffloor(h);
    let i = (h * 6.0) as i32;
    let f = h * 6.0 - i as f64;
    let (r, g, b) = match i % 6 {
        0 => (1.0, f, 0.0),
        1 => (1.0 - f, 1.0, 0.0),
        2 => (0.0, 1.0, f),
        3 => (0.0, 1.0 - f, 1.0),
        4 => (f, 0.0, 1.0),
        _ => (1.0, 0.0, 1.0 - f),
    };
    ((70.0 + r * 185.0) as u8, (70.0 + g * 185.0) as u8, (70.0 + b * 185.0) as u8)
}

// ───────────────────────────── command runner ─────────────────────────────

pub struct Out {
    pub text: String,
    pub status: i32,
}

impl Out {
    fn ok(text: String) -> Out {
        Out { text, status: 0 }
    }
    fn err(text: String) -> Out {
        Out { text: format!("{}{}{}", RED, text, RESET), status: 1 }
    }
}

pub struct ShCtx<'a> {
    pub cwd: &'a str,
    pub env: &'a mut ShellEnv,
    pub history: &'a mut Vec<String>,
}

fn lines_of(s: &str) -> Vec<&str> {
    let s = s.strip_suffix('\n').unwrap_or(s);
    if s.is_empty() {
        return Vec::new();
    }
    s.split('\n').collect()
}

fn join_lines(v: &[String]) -> String {
    let mut s = v.join("\n");
    if !v.is_empty() {
        s.push('\n');
    }
    s
}

/// Splits flags like `-la` / `-n 5` from operands. `with_val` lists flags that take a value.
fn getopts<'a>(args: &'a [String], with_val: &[char]) -> (Vec<(char, Option<String>)>, Vec<&'a str>) {
    let mut flags = Vec::new();
    let mut ops = Vec::new();
    let mut i = 0;
    let mut no_more = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !no_more && a == "--" {
            no_more = true;
        } else if !no_more && a.starts_with('-') && a.len() > 1 && !a[1..].chars().next().unwrap().is_ascii_digit() {
            let cs: Vec<char> = a[1..].chars().collect();
            let mut k = 0;
            while k < cs.len() {
                let f = cs[k];
                if with_val.contains(&f) {
                    let rest: String = cs[k + 1..].iter().collect();
                    if !rest.is_empty() {
                        flags.push((f, Some(rest)));
                    } else {
                        i += 1;
                        flags.push((f, args.get(i).cloned()));
                    }
                    break;
                }
                flags.push((f, None));
                k += 1;
            }
        } else {
            ops.push(a);
        }
        i += 1;
    }
    (flags, ops)
}

fn has(flags: &[(char, Option<String>)], c: char) -> bool {
    flags.iter().any(|(f, _)| *f == c)
}

fn val(flags: &[(char, Option<String>)], c: char) -> Option<String> {
    flags.iter().rev().find(|(f, _)| *f == c).and_then(|(_, v)| v.clone())
}

fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < 4 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{}{}", n, U[0])
    } else {
        format!("{:.1}{}", v, U[u])
    }
}

fn read_inputs(ctx: &ShCtx, files: &[&str], stdin: Option<&str>) -> Result<String, String> {
    if files.is_empty() || files == ["-"] {
        return Ok(String::from(stdin.unwrap_or("")));
    }
    let mut s = String::new();
    for f in files {
        if *f == "-" {
            s.push_str(stdin.unwrap_or(""));
            continue;
        }
        let p = fs::normalize_path(ctx.cwd, f);
        if fs::is_dir(&p) {
            return Err(format!("{}: es un directorio", f));
        }
        match fs::read_to_string(&p) {
            Ok(t) => {
                s.push_str(&t);
                if !t.is_empty() && !t.ends_with('\n') {
                    s.push('\n');
                }
            }
            Err(e) => return Err(format!("{}: {}", f, e)),
        }
    }
    Ok(s)
}

fn walk(path: &str, depth: usize, max_depth: usize, out: &mut Vec<(String, bool, usize)>) {
    if out.len() > 20_000 {
        return;
    }
    if let Ok(entries) = fs::list_dir(path) {
        for e in entries {
            let child = if path == "/" { format!("/{}", e.name) } else { format!("{}/{}", path, e.name) };
            out.push((child.clone(), e.is_dir, e.size));
            if e.is_dir && depth < max_depth {
                walk(&child, depth + 1, max_depth, out);
            }
        }
    }
}

fn dir_size(path: &str) -> u64 {
    let mut v = Vec::new();
    walk(path, 0, 64, &mut v);
    v.iter().filter(|e| !e.1).map(|e| e.2 as u64).sum()
}

fn copy_path(src: &str, dst: &str, recursive: bool) -> Result<usize, String> {
    if fs::is_dir(src) {
        if !recursive {
            return Err(format!("{} es un directorio (usa -r)", src));
        }
        if !fs::exists(dst) {
            fs::mkdir(dst).map_err(String::from)?;
        }
        let mut n = 0;
        for e in fs::list_dir(src).map_err(String::from)? {
            n += copy_path(&format!("{}/{}", src, e.name), &format!("{}/{}", dst, e.name), true)?;
        }
        Ok(n)
    } else {
        let data = fs::read_file(src).map_err(String::from)?;
        fs::write_file(dst, &data).map_err(String::from)?;
        Ok(1)
    }
}

fn remove_path(p: &str, recursive: bool) -> Result<usize, String> {
    if fs::is_dir(p) {
        let entries = fs::list_dir(p).map_err(String::from)?;
        if !entries.is_empty() && !recursive {
            return Err(format!("{}: el directorio no está vacío (usa -r)", p));
        }
        let mut n = 0;
        for e in entries {
            n += remove_path(&format!("{}/{}", p, e.name), true)?;
        }
        fs::remove(p).map_err(String::from)?;
        Ok(n + 1)
    } else {
        fs::remove(p).map_err(String::from)?;
        Ok(1)
    }
}

fn file_kind(data: &[u8], name: &str) -> &'static str {
    if data.is_empty() {
        return "vacío";
    }
    if data.starts_with(b"\x89PNG") {
        return "imagen PNG";
    }
    if data.starts_with(b"\xff\xd8\xff") {
        return "imagen JPEG";
    }
    if data.starts_with(b"GIF8") {
        return "imagen GIF";
    }
    if data.starts_with(b"PK\x03\x04") {
        return "archivo ZIP / paquete .orp";
    }
    if data.starts_with(b"%PDF") {
        return "documento PDF";
    }
    if data.starts_with(b"ID3") || data.starts_with(b"\xff\xfb") {
        return "audio MP3";
    }
    if data.starts_with(b"RIFF") {
        return "audio WAV (RIFF)";
    }
    if data.starts_with(b"\x7fELF") {
        return "ejecutable ELF";
    }
    if data.starts_with(b"MZ") {
        return "ejecutable PE/EFI";
    }
    let lower = name.to_ascii_lowercase();
    let text = core::str::from_utf8(data).is_ok();
    if text {
        if lower.ends_with(".html") || lower.ends_with(".htm") {
            return "documento HTML, texto UTF-8";
        }
        if lower.ends_with(".md") {
            return "Markdown, texto UTF-8";
        }
        if lower.ends_with(".json") {
            return "JSON, texto UTF-8";
        }
        if lower.ends_with(".js") || lower.ends_with(".orbs") || lower.ends_with(".rs") || lower.ends_with(".py") {
            return "código fuente, texto UTF-8";
        }
        if lower.ends_with(".svg") {
            return "imagen SVG, texto XML";
        }
        return "texto UTF-8";
    }
    "datos binarios"
}

const FORTUNES: &[&str] = &[
    "La simplicidad es la máxima sofisticación. — Leonardo da Vinci",
    "Primero resuelve el problema. Después, escribe el código. — John Johnson",
    "Hablar es barato. Enséñame el código. — Linus Torvalds",
    "Los programas deben escribirse para que los lean las personas. — H. Abelson",
    "Cualquier tonto escribe código que entiende un ordenador. — Martin Fowler",
    "El mejor momento para plantar un árbol fue hace 20 años. El segundo, ahora.",
    "Haz que funcione, hazlo bien, hazlo rápido. — Kent Beck",
    "Un bug encontrado es un bug que ya no te encontrará a ti.",
    "La perfección se alcanza no cuando no hay nada más que añadir, sino cuando no queda nada que quitar.",
    "Antes de optimizar, mide. — Rob Pike",
    "Orbyt no necesita sudo: ya confías en ti mismo.",
    "Si funciona, no lo toques... pero haz copia de seguridad.",
];

// 5x5 banner font: A-Z, 0-9 and a few symbols.
fn glyph5(c: char) -> [&'static str; 5] {
    match c.to_ascii_uppercase() {
        'A' => [" ### ", "#   #", "#####", "#   #", "#   #"],
        'B' => ["#### ", "#   #", "#### ", "#   #", "#### "],
        'C' => [" ####", "#    ", "#    ", "#    ", " ####"],
        'D' => ["#### ", "#   #", "#   #", "#   #", "#### "],
        'E' => ["#####", "#    ", "#### ", "#    ", "#####"],
        'F' => ["#####", "#    ", "#### ", "#    ", "#    "],
        'G' => [" ####", "#    ", "#  ##", "#   #", " ### "],
        'H' => ["#   #", "#   #", "#####", "#   #", "#   #"],
        'I' => ["#####", "  #  ", "  #  ", "  #  ", "#####"],
        'J' => ["#####", "   # ", "   # ", "#  # ", " ##  "],
        'K' => ["#   #", "#  # ", "###  ", "#  # ", "#   #"],
        'L' => ["#    ", "#    ", "#    ", "#    ", "#####"],
        'M' => ["#   #", "## ##", "# # #", "#   #", "#   #"],
        'N' => ["#   #", "##  #", "# # #", "#  ##", "#   #"],
        'O' => [" ### ", "#   #", "#   #", "#   #", " ### "],
        'P' => ["#### ", "#   #", "#### ", "#    ", "#    "],
        'Q' => [" ### ", "#   #", "# # #", "#  # ", " ## #"],
        'R' => ["#### ", "#   #", "#### ", "#  # ", "#   #"],
        'S' => [" ####", "#    ", " ### ", "    #", "#### "],
        'T' => ["#####", "  #  ", "  #  ", "  #  ", "  #  "],
        'U' => ["#   #", "#   #", "#   #", "#   #", " ### "],
        'V' => ["#   #", "#   #", "#   #", " # # ", "  #  "],
        'W' => ["#   #", "#   #", "# # #", "## ##", "#   #"],
        'X' => ["#   #", " # # ", "  #  ", " # # ", "#   #"],
        'Y' => ["#   #", " # # ", "  #  ", "  #  ", "  #  "],
        'Z' => ["#####", "   # ", "  #  ", " #   ", "#####"],
        '0' => [" ### ", "#  ##", "# # #", "##  #", " ### "],
        '1' => ["  #  ", " ##  ", "  #  ", "  #  ", " ### "],
        '2' => [" ### ", "#   #", "  ## ", " #   ", "#####"],
        '3' => ["#### ", "    #", " ### ", "    #", "#### "],
        '4' => ["#   #", "#   #", "#####", "    #", "    #"],
        '5' => ["#####", "#    ", "#### ", "    #", "#### "],
        '6' => [" ### ", "#    ", "#### ", "#   #", " ### "],
        '7' => ["#####", "    #", "   # ", "  #  ", "  #  "],
        '8' => [" ### ", "#   #", " ### ", "#   #", " ### "],
        '9' => [" ### ", "#   #", " ####", "    #", " ### "],
        '!' => ["  #  ", "  #  ", "  #  ", "     ", "  #  "],
        '?' => [" ### ", "#   #", "  ## ", "     ", "  #  "],
        '.' => ["     ", "     ", "     ", "     ", "  #  "],
        '-' => ["     ", "     ", " ### ", "     ", "     "],
        ':' => ["     ", "  #  ", "     ", "  #  ", "     "],
        _ => ["     ", "     ", "     ", "     ", "     "],
    }
}

pub const COMMANDS: &[(&str, &str)] = &[
    // archivos
    ("ls", "Lista archivos [-l detalles] [-a ocultos] [-h tamaños legibles] [-1 una columna]"),
    ("cat", "Muestra archivos o la entrada [-n numerar]"),
    ("cp", "Copia archivos [-r carpetas]"),
    ("rm", "Elimina archivos [-r carpetas] [-f sin errores]"),
    ("mkdir", "Crea carpetas [-p con padres]"),
    ("touch", "Crea archivos vacíos (no borra los existentes)"),
    ("find", "Busca archivos [ruta] [-name patrón] [-type f|d] [-maxdepth n]"),
    ("du", "Espacio usado por una ruta [-h] [-s]"),
    ("df", "Espacio del disco y de la memoria"),
    ("stat", "Información de un archivo"),
    ("file", "Tipo de un archivo"),
    ("basename", "Nombre final de una ruta"),
    ("dirname", "Carpeta de una ruta"),
    ("realpath", "Ruta absoluta"),
    ("tee", "Copia la entrada a un archivo y a la salida [-a añadir]"),
    ("wget", "Descarga una URL a un archivo [-O nombre]"),
    // texto
    ("echo", "Imprime texto [-n sin salto] [-e escapes]"),
    ("printf", "Imprime con formato (%s %d %f %x %%)"),
    ("head", "Primeras líneas [-n N]"),
    ("tail", "Últimas líneas [-n N]"),
    ("wc", "Cuenta líneas, palabras y bytes [-l -w -c]"),
    ("zip", "Comprime archivos y carpetas: zip destino.zip ruta..."),
    ("unzip", "Extrae un ZIP: unzip archivo.zip [-d carpeta] [-o reemplazar] [-l sólo listar]"),
    ("grep", "Busca con expresiones regulares [-i -v -n -c -o -r -l]"),
    ("sed", "Edita texto: 's/a/b/g', '3d', '/re/d', -n '2p'"),
    ("awk", "Columnas: awk -F, '/re/ {print $1, $3}' (NR, NF)"),
    ("sort", "Ordena líneas [-r -n -u -f]"),
    ("uniq", "Quita duplicados contiguos [-c -d -u]"),
    ("cut", "Corta columnas [-d sep -f 1,3] [-c 1-5]"),
    ("tr", "Cambia caracteres: tr a-z A-Z, tr -d ' '"),
    ("rev", "Invierte cada línea"),
    ("tac", "Invierte el orden de las líneas"),
    ("nl", "Numera líneas"),
    ("fold", "Ajusta líneas a un ancho [-w N]"),
    ("diff", "Diferencias entre dos archivos"),
    ("cmp", "Compara dos archivos byte a byte"),
    ("seq", "Secuencia de números: seq [inicio [paso]] fin"),
    ("yes", "Repite un texto (máx. 100 líneas)"),
    ("shuf", "Mezcla líneas al azar"),
    ("jq", "Formatea JSON de la entrada"),
    ("lorem", "Texto de relleno [párrafos]"),
    ("upper", "Pasa a MAYÚSCULAS"),
    ("lower", "Pasa a minúsculas"),
    // datos
    ("calc", "Calculadora: calc '2^10 + sqrt(16) * pi'"),
    ("bc", "Alias de calc"),
    ("expr", "Evalúa una expresión aritmética"),
    ("factor", "Factores primos de un número"),
    ("primes", "Números primos hasta N"),
    ("conv", "Convierte un número a binario, octal y hexadecimal"),
    ("base64", "Codifica en base64 [-d decodificar]"),
    ("sha256sum", "Hash SHA-256"),
    ("md5sum", "Hash MD5"),
    ("cksum", "CRC32 y tamaño"),
    ("xxd", "Volcado hexadecimal (también hexdump)"),
    ("random", "Número aleatorio [max] o [min max]"),
    ("uuidgen", "Genera un UUID v4"),
    ("ascii", "Tabla ASCII"),
    // sistema
    ("whoami", "Usuario actual"),
    ("hostname", "Nombre del equipo"),
    ("id", "Identidad del usuario"),
    ("arch", "Arquitectura"),
    ("nproc", "Número de hilos de CPU"),
    ("lscpu", "Información de la CPU"),
    ("free", "Memoria libre y usada [-h]"),
    ("top", "Procesos ordenados por uso de CPU"),
    ("lsblk", "Discos y particiones"),
    ("lsusb", "Controladores USB detectados"),
    ("env", "Variables de entorno (también printenv)"),
    ("export", "Define una variable: export NOMBRE=valor"),
    ("unset", "Borra una variable"),
    ("alias", "Crea atajos: alias ll='ls -l'"),
    ("unalias", "Borra un alias"),
    ("history", "Historial de comandos [-c borrar]"),
    ("which", "Dice si un comando existe (también type)"),
    ("date", "Fecha y hora [+%Y-%m-%d %H:%M:%S]"),
    ("cal", "Calendario del mes [mes año]"),
    ("sleep", "Espera N segundos (máx. 10)"),
    ("true", "Termina con éxito"),
    ("false", "Termina con error"),
    ("test", "Comprueba condiciones: test -f archivo, [ 1 -lt 2 ]"),
    ("man", "Ayuda de un comando"),
    ("sudo", "Ejecuta un comando (en OrbytOS ya tienes permisos)"),
    // diversión
    ("fortune", "Una frase al azar"),
    ("cowsay", "Una vaca que habla"),
    ("figlet", "Texto en letras grandes (también banner)"),
    ("lolcat", "Colorea la entrada con un arcoíris"),
    ("colors", "Paleta de colores de la terminal"),
    ("matrix", "Lluvia de caracteres estilo Matrix"),
    ("weather", "El tiempo de una ciudad (vía wttr.in)"),
];

/// Runs an extended command. Returns `None` when `argv[0]` is not one of them (the caller
/// then tries the terminal's own commands).
pub fn run(argv: &[String], stdin: Option<&str>, ctx: &mut ShCtx) -> Option<Out> {
    let cmd = argv.first()?.as_str();
    let args = &argv[1..];
    let out = match cmd {
        "echo" => {
            let mut no_nl = false;
            let mut esc = false;
            let mut i = 0;
            while i < args.len() && args[i].starts_with('-') && args[i].len() > 1 && args[i][1..].chars().all(|c| c == 'n' || c == 'e' || c == 'E') {
                no_nl |= args[i].contains('n');
                esc |= args[i].contains('e');
                i += 1;
            }
            let mut s = args[i..].join(" ");
            if esc {
                s = unescape(&s);
            }
            if !no_nl {
                s.push('\n');
            }
            Out::ok(s)
        }
        "printf" => {
            let Some(f) = args.first() else { return Some(Out::err(String::from("uso: printf FORMATO [args...]"))) };
            Out::ok(printf(f, &args[1..]))
        }
        "cat" => {
            let (flags, files) = getopts(args, &[]);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    if has(&flags, 'n') {
                        let v: Vec<String> = lines_of(&t).iter().enumerate().map(|(i, l)| format!("{:>6}  {}", i + 1, l)).collect();
                        Out::ok(join_lines(&v))
                    } else {
                        Out::ok(t)
                    }
                }
                Err(e) => Out::err(format!("cat: {}", e)),
            }
        }
        "tac" | "rev" | "nl" | "upper" | "lower" => {
            let (_, files) = getopts(args, &[]);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    let ls = lines_of(&t);
                    let v: Vec<String> = match cmd {
                        "tac" => ls.iter().rev().map(|s| String::from(*s)).collect(),
                        "rev" => ls.iter().map(|s| s.chars().rev().collect()).collect(),
                        "upper" => ls.iter().map(|s| s.to_uppercase()).collect(),
                        "lower" => ls.iter().map(|s| s.to_lowercase()).collect(),
                        _ => {
                            let mut n = 0;
                            ls.iter()
                                .map(|s| {
                                    if s.trim().is_empty() {
                                        String::from(*s)
                                    } else {
                                        n += 1;
                                        format!("{:>6}\t{}", n, s)
                                    }
                                })
                                .collect()
                        }
                    };
                    Out::ok(join_lines(&v))
                }
                Err(e) => Out::err(format!("{}: {}", cmd, e)),
            }
        }
        "head" | "tail" => {
            let mut a2: Vec<String> = Vec::new();
            for a in args {
                // -5 → -n 5
                if a.len() > 1 && a.starts_with('-') && a[1..].chars().all(|c| c.is_ascii_digit()) {
                    a2.push(String::from("-n"));
                    a2.push(String::from(&a[1..]));
                } else {
                    a2.push(a.clone());
                }
            }
            let (flags, files) = getopts(&a2, &['n', 'c']);
            let n = val(&flags, 'n').and_then(|v| v.trim_start_matches('+').parse::<usize>().ok()).unwrap_or(10);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    if let Some(c) = val(&flags, 'c').and_then(|v| v.parse::<usize>().ok()) {
                        let ch: Vec<char> = t.chars().collect();
                        let s: String = if cmd == "head" { ch[..c.min(ch.len())].iter().collect() } else { ch[ch.len().saturating_sub(c)..].iter().collect() };
                        Out::ok(s)
                    } else {
                        let ls = lines_of(&t);
                        let v: Vec<String> = if cmd == "head" {
                            ls.iter().take(n).map(|s| String::from(*s)).collect()
                        } else {
                            ls[ls.len().saturating_sub(n)..].iter().map(|s| String::from(*s)).collect()
                        };
                        Out::ok(join_lines(&v))
                    }
                }
                Err(e) => Out::err(format!("{}: {}", cmd, e)),
            }
        }
        "wc" => {
            let (flags, files) = getopts(args, &[]);
            let count = |t: &str| (lines_of(t).len(), t.split_whitespace().count(), t.len(), t.chars().count());
            let fmt = |l: usize, w: usize, c: usize, ch: usize, name: &str| {
                let mut parts = Vec::new();
                let any = has(&flags, 'l') || has(&flags, 'w') || has(&flags, 'c') || has(&flags, 'm');
                if !any || has(&flags, 'l') {
                    parts.push(format!("{:>7}", l));
                }
                if !any || has(&flags, 'w') {
                    parts.push(format!("{:>7}", w));
                }
                if !any || has(&flags, 'c') {
                    parts.push(format!("{:>7}", c));
                }
                if has(&flags, 'm') {
                    parts.push(format!("{:>7}", ch));
                }
                format!("{} {}", parts.join(""), name)
            };
            if files.is_empty() {
                let t = stdin.unwrap_or("");
                let (l, w, c, ch) = count(t);
                Out::ok(format!("{}\n", fmt(l, w, c, ch, "").trim_end()))
            } else {
                let mut v = Vec::new();
                let mut tot = (0, 0, 0, 0);
                for f in &files {
                    match read_inputs(ctx, &[f], None) {
                        Ok(t) => {
                            let (l, w, c, ch) = count(&t);
                            tot = (tot.0 + l, tot.1 + w, tot.2 + c, tot.3 + ch);
                            v.push(fmt(l, w, c, ch, f));
                        }
                        Err(e) => v.push(format!("{}wc: {}{}", RED, e, RESET)),
                    }
                }
                if files.len() > 1 {
                    v.push(fmt(tot.0, tot.1, tot.2, tot.3, "total"));
                }
                Out::ok(join_lines(&v))
            }
        }
        "grep" | "egrep" | "fgrep" => {
            let (flags, ops) = getopts(args, &['e', 'm', 'A', 'B']);
            let pat = val(&flags, 'e').or_else(|| ops.first().map(|s| String::from(*s)));
            let Some(pat) = pat else { return Some(Out::err(String::from("uso: grep [-ivncorl] PATRÓN [archivos...]"))) };
            let files: Vec<&str> = if val(&flags, 'e').is_some() { ops.clone() } else { ops.iter().skip(1).copied().collect() };
            let icase = has(&flags, 'i');
            let fixed = cmd == "fgrep" || has(&flags, 'F');
            let re = if fixed {
                let mut esc = String::new();
                for c in pat.chars() {
                    if "\\.^$*+?()[]{}|".contains(c) {
                        esc.push('\\');
                    }
                    esc.push(c);
                }
                Regex::new(&esc, icase)
            } else {
                Regex::new(&pat, icase)
            };
            let re = match re {
                Ok(r) => r,
                Err(e) => return Some(Out::err(format!("grep: patrón inválido: {}", e))),
            };
            let invert = has(&flags, 'v');
            let max = val(&flags, 'm').and_then(|v| v.parse::<usize>().ok()).unwrap_or(usize::MAX);
            // inputs: (name, text)
            let mut inputs: Vec<(String, String)> = Vec::new();
            if files.is_empty() {
                inputs.push((String::new(), String::from(stdin.unwrap_or(""))));
            } else {
                for f in &files {
                    let p = fs::normalize_path(ctx.cwd, f);
                    if fs::is_dir(&p) {
                        if has(&flags, 'r') || has(&flags, 'R') {
                            let mut all = Vec::new();
                            walk(&p, 0, 32, &mut all);
                            for (fp, d, _) in all {
                                if !d {
                                    if let Ok(t) = fs::read_to_string(&fp) {
                                        inputs.push((fp, t));
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    match fs::read_to_string(&p) {
                        Ok(t) => inputs.push((String::from(*f), t)),
                        Err(e) => return Some(Out::err(format!("grep: {}: {}", f, e))),
                    }
                }
            }
            let multi = inputs.len() > 1;
            let mut v = Vec::new();
            let mut total = 0usize;
            for (name, text) in &inputs {
                let mut cnt = 0;
                for (ln, line) in lines_of(text).iter().enumerate() {
                    if cnt >= max {
                        break;
                    }
                    let m = re.find(line);
                    if m.is_some() == invert {
                        continue;
                    }
                    cnt += 1;
                    if has(&flags, 'c') || has(&flags, 'l') || has(&flags, 'q') {
                        continue;
                    }
                    let mut s = String::new();
                    if multi {
                        s.push_str(&format!("{}{}{}:", MAGENTA, name, RESET));
                    }
                    if has(&flags, 'n') {
                        s.push_str(&format!("{}{}{}:", GREEN, ln + 1, RESET));
                    }
                    match m {
                        Some((a, b)) if !invert => {
                            let ch: Vec<char> = line.chars().collect();
                            if has(&flags, 'o') {
                                s.push_str(&ch[a..b].iter().collect::<String>());
                            } else {
                                s.push_str(&ch[..a].iter().collect::<String>());
                                s.push_str(RED);
                                s.push_str(&ch[a..b].iter().collect::<String>());
                                s.push_str(RESET);
                                s.push_str(&ch[b..].iter().collect::<String>());
                            }
                        }
                        _ => s.push_str(line),
                    }
                    v.push(s);
                }
                total += cnt;
                if has(&flags, 'c') {
                    v.push(if multi { format!("{}:{}", name, cnt) } else { format!("{}", cnt) });
                }
                if has(&flags, 'l') && cnt > 0 {
                    v.push(name.clone());
                }
            }
            Out { text: if has(&flags, 'q') { String::new() } else { join_lines(&v) }, status: if total > 0 { 0 } else { 1 } }
        }
        "sort" => {
            let (flags, files) = getopts(args, &['k', 't']);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    let mut v: Vec<String> = lines_of(&t).iter().map(|s| String::from(*s)).collect();
                    let key_col = val(&flags, 'k').and_then(|k| k.split(',').next().and_then(|x| x.parse::<usize>().ok()));
                    let sep = val(&flags, 't');
                    let key = |s: &String| -> String {
                        match key_col {
                            Some(k) if k > 0 => {
                                let parts: Vec<&str> = match &sep {
                                    Some(d) => s.split(d.as_str()).collect(),
                                    None => s.split_whitespace().collect(),
                                };
                                String::from(*parts.get(k - 1).unwrap_or(&""))
                            }
                            _ => s.clone(),
                        }
                    };
                    if has(&flags, 'n') || has(&flags, 'h') {
                        v.sort_by(|a, b| {
                            let na = key(a).trim().parse::<f64>().unwrap_or(0.0);
                            let nb = key(b).trim().parse::<f64>().unwrap_or(0.0);
                            na.partial_cmp(&nb).unwrap_or(core::cmp::Ordering::Equal)
                        });
                    } else if has(&flags, 'f') {
                        v.sort_by_key(|a| key(a).to_lowercase());
                    } else {
                        v.sort_by_key(|a| key(a));
                    }
                    if has(&flags, 'r') {
                        v.reverse();
                    }
                    if has(&flags, 'u') {
                        v.dedup();
                    }
                    Out::ok(join_lines(&v))
                }
                Err(e) => Out::err(format!("sort: {}", e)),
            }
        }
        "uniq" => {
            let (flags, files) = getopts(args, &[]);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    let mut groups: Vec<(String, usize)> = Vec::new();
                    for l in lines_of(&t) {
                        let same = groups.last().map(|g| if has(&flags, 'i') { g.0.to_lowercase() == l.to_lowercase() } else { g.0 == l }).unwrap_or(false);
                        if same {
                            groups.last_mut().unwrap().1 += 1;
                        } else {
                            groups.push((String::from(l), 1));
                        }
                    }
                    let v: Vec<String> = groups
                        .into_iter()
                        .filter(|g| (!has(&flags, 'd') || g.1 > 1) && (!has(&flags, 'u') || g.1 == 1))
                        .map(|g| if has(&flags, 'c') { format!("{:>7} {}", g.1, g.0) } else { g.0 })
                        .collect();
                    Out::ok(join_lines(&v))
                }
                Err(e) => Out::err(format!("uniq: {}", e)),
            }
        }
        "cut" => {
            let (flags, files) = getopts(args, &['d', 'f', 'c']);
            let ranges = |spec: &str| -> Vec<(usize, usize)> {
                spec.split(',')
                    .filter_map(|p| {
                        let p = p.trim();
                        if let Some((a, b)) = p.split_once('-') {
                            let a = if a.is_empty() { 1 } else { a.parse().ok()? };
                            let b = if b.is_empty() { usize::MAX } else { b.parse().ok()? };
                            Some((a, b))
                        } else {
                            let v: usize = p.parse().ok()?;
                            Some((v, v))
                        }
                    })
                    .collect()
            };
            let inr = |i: usize, r: &[(usize, usize)]| r.iter().any(|&(a, b)| i >= a && i <= b);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    let mut v = Vec::new();
                    if let Some(cs) = val(&flags, 'c') {
                        let r = ranges(&cs);
                        for l in lines_of(&t) {
                            v.push(l.chars().enumerate().filter(|(i, _)| inr(i + 1, &r)).map(|(_, c)| c).collect());
                        }
                    } else if let Some(fs_) = val(&flags, 'f') {
                        let r = ranges(&fs_);
                        let d = val(&flags, 'd').unwrap_or_else(|| String::from("\t"));
                        for l in lines_of(&t) {
                            if !l.contains(d.as_str()) {
                                v.push(String::from(l));
                                continue;
                            }
                            let parts: Vec<&str> = l.split(d.as_str()).collect();
                            v.push(parts.iter().enumerate().filter(|(i, _)| inr(i + 1, &r)).map(|(_, p)| *p).collect::<Vec<_>>().join(&d));
                        }
                    } else {
                        return Some(Out::err(String::from("cut: indica -f CAMPOS o -c CARACTERES")));
                    }
                    Out::ok(join_lines(&v))
                }
                Err(e) => Out::err(format!("cut: {}", e)),
            }
        }
        "tr" => {
            let (flags, ops) = getopts(args, &[]);
            let expand = |s: &str| -> Vec<char> {
                let s = s.replace("[:upper:]", "A-Z").replace("[:lower:]", "a-z").replace("[:digit:]", "0-9").replace("[:space:]", " \t\n");
                let c: Vec<char> = unescape(&s).chars().collect();
                let mut out = Vec::new();
                let mut i = 0;
                while i < c.len() {
                    if i + 2 < c.len() && c[i + 1] == '-' {
                        let (a, b) = (c[i] as u32, c[i + 2] as u32);
                        for x in a..=b.max(a) {
                            if let Some(ch) = char::from_u32(x) {
                                out.push(ch);
                            }
                        }
                        i += 3;
                    } else {
                        out.push(c[i]);
                        i += 1;
                    }
                }
                out
            };
            let text = stdin.unwrap_or("");
            let Some(s1) = ops.first() else { return Some(Out::err(String::from("uso: tr [-d] SET1 [SET2]"))) };
            let a = expand(s1);
            if has(&flags, 'd') {
                Out::ok(text.chars().filter(|c| !a.contains(c)).collect())
            } else if has(&flags, 's') && ops.len() == 1 {
                let mut out = String::new();
                let mut last: Option<char> = None;
                for c in text.chars() {
                    if Some(c) == last && a.contains(&c) {
                        continue;
                    }
                    out.push(c);
                    last = Some(c);
                }
                Out::ok(out)
            } else {
                let Some(s2) = ops.get(1) else { return Some(Out::err(String::from("tr: falta SET2"))) };
                let b = expand(s2);
                Out::ok(
                    text.chars()
                        .map(|c| match a.iter().position(|x| *x == c) {
                            Some(i) => *b.get(i).or(b.last()).unwrap_or(&c),
                            None => c,
                        })
                        .collect(),
                )
            }
        }
        "fold" => {
            let (flags, files) = getopts(args, &['w']);
            let w = val(&flags, 'w').and_then(|v| v.parse::<usize>().ok()).unwrap_or(80).max(1);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    let mut v = Vec::new();
                    for l in lines_of(&t) {
                        let ch: Vec<char> = l.chars().collect();
                        if ch.is_empty() {
                            v.push(String::new());
                        }
                        for part in ch.chunks(w) {
                            v.push(part.iter().collect());
                        }
                    }
                    Out::ok(join_lines(&v))
                }
                Err(e) => Out::err(format!("fold: {}", e)),
            }
        }
        "seq" => {
            let nums: Vec<f64> = args.iter().filter_map(|a| a.parse::<f64>().ok()).collect();
            let (a, step, b) = match nums.len() {
                1 => (1.0, 1.0, nums[0]),
                2 => (nums[0], 1.0, nums[1]),
                3 => (nums[0], nums[1], nums[2]),
                _ => return Some(Out::err(String::from("uso: seq [inicio [paso]] fin"))),
            };
            if step == 0.0 {
                return Some(Out::err(String::from("seq: el paso no puede ser 0")));
            }
            let mut v = Vec::new();
            let mut x = a;
            while (step > 0.0 && x <= b + 1e-9) || (step < 0.0 && x >= b - 1e-9) {
                v.push(fmt_num(x));
                x += step;
                if v.len() >= 10_000 {
                    break;
                }
            }
            Out::ok(join_lines(&v))
        }
        "yes" => {
            let s = if args.is_empty() { String::from("y") } else { args.join(" ") };
            let v: Vec<String> = (0..100).map(|_| s.clone()).collect();
            Out::ok(join_lines(&v))
        }
        "shuf" => {
            let (flags, files) = getopts(args, &['n']);
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => {
                    let mut v: Vec<String> = lines_of(&t).iter().map(|s| String::from(*s)).collect();
                    for i in (1..v.len()).rev() {
                        let j = (ctx.env.rand() % (i as u64 + 1)) as usize;
                        v.swap(i, j);
                    }
                    if let Some(n) = val(&flags, 'n').and_then(|x| x.parse::<usize>().ok()) {
                        v.truncate(n);
                    }
                    Out::ok(join_lines(&v))
                }
                Err(e) => Out::err(format!("shuf: {}", e)),
            }
        }
        "sed" => sed(args, stdin, ctx),
        "awk" => awk(args, stdin, ctx),
        "jq" => {
            let (_, files) = getopts(args, &[]);
            let files: Vec<&str> = files.into_iter().filter(|f| !f.starts_with('.')).collect();
            match read_inputs(ctx, &files, stdin) {
                Ok(t) => match json_pretty(&t) {
                    Ok(s) => Out::ok(s),
                    Err(e) => Out::err(format!("jq: JSON inválido: {}", e)),
                },
                Err(e) => Out::err(format!("jq: {}", e)),
            }
        }
        "diff" => {
            if args.len() < 2 {
                return Some(Out::err(String::from("uso: diff ARCHIVO1 ARCHIVO2")));
            }
            let a = match read_inputs(ctx, &[args[0].as_str()], stdin) {
                Ok(t) => t,
                Err(e) => return Some(Out::err(format!("diff: {}", e))),
            };
            let b = match read_inputs(ctx, &[args[1].as_str()], stdin) {
                Ok(t) => t,
                Err(e) => return Some(Out::err(format!("diff: {}", e))),
            };
            let d = diff_lines(&lines_of(&a), &lines_of(&b));
            Out { status: if d.is_empty() { 0 } else { 1 }, text: d }
        }
        "cmp" => {
            if args.len() < 2 {
                return Some(Out::err(String::from("uso: cmp ARCHIVO1 ARCHIVO2")));
            }
            let pa = fs::normalize_path(ctx.cwd, &args[0]);
            let pb = fs::normalize_path(ctx.cwd, &args[1]);
            match (fs::read_file(&pa), fs::read_file(&pb)) {
                (Ok(a), Ok(b)) => match a.iter().zip(b.iter()).position(|(x, y)| x != y) {
                    Some(i) => Out { text: format!("{} {} son distintos: byte {}\n", args[0], args[1], i + 1), status: 1 },
                    None if a.len() != b.len() => Out { text: format!("cmp: EOF en el más corto ({} vs {} bytes)\n", a.len(), b.len()), status: 1 },
                    None => Out::ok(String::new()),
                },
                _ => Out::err(String::from("cmp: no se pudo leer algún archivo")),
            }
        }
        "tee" => {
            let (flags, files) = getopts(args, &[]);
            let text = stdin.unwrap_or("");
            for f in &files {
                let p = fs::normalize_path(ctx.cwd, f);
                let mut data = if has(&flags, 'a') { fs::read_file(&p).unwrap_or_default() } else { Vec::new() };
                data.extend_from_slice(text.as_bytes());
                if let Err(e) = fs::write_file(&p, &data) {
                    return Some(Out::err(format!("tee: {}: {}", f, e)));
                }
            }
            orbyt_kernel::persist::mark_dirty();
            Out::ok(String::from(text))
        }
        "lorem" => {
            let n = args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(1).clamp(1, 20);
            let p = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat.";
            let v: Vec<String> = (0..n).map(|_| String::from(p)).collect();
            Out::ok(v.join("\n\n") + "\n")
        }
        // ── data ──
        "calc" | "bc" | "expr" | "=" => {
            let e = if args.is_empty() { String::from(stdin.unwrap_or("").trim()) } else { args.join(" ") };
            if e.is_empty() {
                return Some(Out::err(format!("uso: {} EXPRESIÓN   (ej: {} '2^10 + sqrt(9)')", cmd, cmd)));
            }
            let mut v = Vec::new();
            for line in e.split(|c| c == '\n' || c == ';') {
                if line.trim().is_empty() {
                    continue;
                }
                match calc(line) {
                    Ok(x) => v.push(fmt_num(x)),
                    Err(er) => return Some(Out::err(format!("{}: {}", cmd, er))),
                }
            }
            Out::ok(join_lines(&v))
        }
        "factor" => {
            let mut v = Vec::new();
            let nums: Vec<String> = if args.is_empty() { stdin.unwrap_or("").split_whitespace().map(String::from).collect() } else { args.to_vec() };
            for a in nums {
                let Ok(mut n) = a.parse::<u64>() else { return Some(Out::err(format!("factor: '{}' no es un número natural", a))) };
                let mut f = Vec::new();
                let mut d = 2u64;
                let orig = n;
                while d.saturating_mul(d) <= n && f.len() < 64 {
                    while n % d == 0 {
                        f.push(d);
                        n /= d;
                    }
                    d += if d == 2 { 1 } else { 2 };
                }
                if n > 1 {
                    f.push(n);
                }
                v.push(format!("{}: {}", orig, f.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(" ")));
            }
            Out::ok(join_lines(&v))
        }
        "primes" => {
            let n = args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(100).min(200_000);
            let mut sieve = vec![true; n + 1];
            let mut v = Vec::new();
            for i in 2..=n {
                if sieve[i] {
                    v.push(i.to_string());
                    let mut j = i * i;
                    while j <= n {
                        sieve[j] = false;
                        j += i;
                    }
                }
            }
            let mut lines = Vec::new();
            for ch in v.chunks(12) {
                lines.push(ch.iter().map(|s| format!("{:>7}", s)).collect::<String>());
            }
            Out::ok(join_lines(&lines))
        }
        "conv" => {
            let Some(a) = args.first() else { return Some(Out::err(String::from("uso: conv NÚMERO (decimal, 0x.., 0b.. o 0o..)"))) };
            let s = a.to_ascii_lowercase();
            let parsed = if let Some(h) = s.strip_prefix("0x") {
                u64::from_str_radix(h, 16)
            } else if let Some(b) = s.strip_prefix("0b") {
                u64::from_str_radix(b, 2)
            } else if let Some(o) = s.strip_prefix("0o") {
                u64::from_str_radix(o, 8)
            } else {
                s.parse::<u64>()
            };
            match parsed {
                Ok(n) => Out::ok(format!(
                    "{}dec{} {}\n{}hex{} 0x{:X}\n{}oct{} 0o{:o}\n{}bin{} 0b{:b}\n",
                    CYAN, RESET, n, CYAN, RESET, n, CYAN, RESET, n, CYAN, RESET, n
                )),
                Err(_) => Out::err(format!("conv: número inválido '{}'", a)),
            }
        }
        "base64" => {
            let (flags, files) = getopts(args, &[]);
            let data = if files.is_empty() {
                stdin.unwrap_or("").as_bytes().to_vec()
            } else {
                match fs::read_file(&fs::normalize_path(ctx.cwd, files[0])) {
                    Ok(d) => d,
                    Err(e) => return Some(Out::err(format!("base64: {}", e))),
                }
            };
            if has(&flags, 'd') {
                let s = String::from_utf8_lossy(&data).into_owned();
                Out::ok(String::from_utf8_lossy(&b64_decode(&s)).into_owned())
            } else {
                let enc = b64_encode(&data);
                let v: Vec<String> = enc.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect();
                Out::ok(join_lines(&v))
            }
        }
        "sha256sum" | "md5sum" | "cksum" | "crc32" => {
            let (_, files) = getopts(args, &[]);
            let mut items: Vec<(String, Vec<u8>)> = Vec::new();
            if files.is_empty() {
                items.push((String::from("-"), stdin.unwrap_or("").as_bytes().to_vec()));
            } else {
                for f in &files {
                    match fs::read_file(&fs::normalize_path(ctx.cwd, f)) {
                        Ok(d) => items.push((String::from(*f), d)),
                        Err(e) => return Some(Out::err(format!("{}: {}: {}", cmd, f, e))),
                    }
                }
            }
            let v: Vec<String> = items
                .iter()
                .map(|(n, d)| match cmd {
                    "sha256sum" => format!("{}  {}", hex(&sha256(d)), n),
                    "md5sum" => format!("{}  {}", hex(&md5(d)), n),
                    _ => format!("{} {} {}", crc32(d), d.len(), n),
                })
                .collect();
            Out::ok(join_lines(&v))
        }
        "xxd" | "hexdump" | "od" => {
            let (_, files) = getopts(args, &[]);
            let data = if files.is_empty() {
                stdin.unwrap_or("").as_bytes().to_vec()
            } else {
                match fs::read_file(&fs::normalize_path(ctx.cwd, files[0])) {
                    Ok(d) => d,
                    Err(e) => return Some(Out::err(format!("{}: {}", cmd, e))),
                }
            };
            let mut v = Vec::new();
            for (i, ch) in data.chunks(16).enumerate().take(4096) {
                let mut hexs = String::new();
                for (k, b) in ch.iter().enumerate() {
                    hexs.push_str(&format!("{:02x}", b));
                    if k % 2 == 1 {
                        hexs.push(' ');
                    }
                }
                let asc: String = ch.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
                v.push(format!("{}{:08x}{}: {:<40} {}{}{}", DIM, i * 16, RESET, hexs, GREEN, asc, RESET));
            }
            Out::ok(join_lines(&v))
        }
        "random" | "rand" => {
            let nums: Vec<i64> = args.iter().filter_map(|a| a.parse::<i64>().ok()).collect();
            let (lo, hi) = match nums.len() {
                0 => (0, 32767),
                1 => (0, nums[0]),
                _ => (nums[0].min(nums[1]), nums[0].max(nums[1])),
            };
            let span = (hi - lo + 1).max(1) as u64;
            Out::ok(format!("{}\n", lo + (ctx.env.rand() % span) as i64))
        }
        "uuidgen" | "uuid" => {
            let a = ctx.env.rand();
            let b = ctx.env.rand();
            let mut by = [0u8; 16];
            by[..8].copy_from_slice(&a.to_le_bytes());
            by[8..].copy_from_slice(&b.to_le_bytes());
            by[6] = (by[6] & 0x0f) | 0x40;
            by[8] = (by[8] & 0x3f) | 0x80;
            let h = hex(&by);
            Out::ok(format!("{}-{}-{}-{}-{}\n", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
        }
        "ascii" => {
            let mut v = Vec::new();
            for row in 0..16 {
                let mut s = String::new();
                for col in 0..6 {
                    let c = 32 + col * 16 + row;
                    if c < 127 {
                        s.push_str(&format!("{}{:>3}{} {:<4}", DIM, c, RESET, c as u8 as char));
                    }
                }
                v.push(s);
            }
            Out::ok(join_lines(&v))
        }
        // ── files ──
        "ls" => ls(args, ctx),
        "cp" => {
            let (flags, ops) = getopts(args, &[]);
            if ops.len() < 2 {
                return Some(Out::err(String::from("uso: cp [-r] ORIGEN... DESTINO")));
            }
            let dst = fs::normalize_path(ctx.cwd, ops[ops.len() - 1]);
            let mut n = 0;
            for s in &ops[..ops.len() - 1] {
                let src = fs::normalize_path(ctx.cwd, s);
                let target = if fs::is_dir(&dst) { format!("{}/{}", dst.trim_end_matches('/'), src.rsplit('/').next().unwrap_or("")) } else { dst.clone() };
                match copy_path(&src, &target, has(&flags, 'r') || has(&flags, 'R') || has(&flags, 'a')) {
                    Ok(k) => n += k,
                    Err(e) => return Some(Out::err(format!("cp: {}", e))),
                }
            }
            orbyt_kernel::persist::mark_dirty();
            Out::ok(if has(&flags, 'v') { format!("{} archivo(s) copiado(s)\n", n) } else { String::new() })
        }
        "zip" => {
            // Folders are always added whole, so -r is accepted and ignored.
            let (_, ops) = getopts(args, &[]);
            if ops.len() < 2 {
                return Some(Out::err(String::from("uso: zip DESTINO.zip RUTA...")));
            }
            let mut dest = fs::normalize_path(ctx.cwd, ops[0]);
            if !crate::zipkit::is_zip_filename(&dest) {
                dest.push_str(".zip");
            }
            if fs::exists(&dest) {
                return Some(Out::err(format!("zip: ya existe '{}'", dest)));
            }
            let paths: Vec<String> = ops[1..].iter().map(|o| fs::normalize_path(ctx.cwd, o)).collect();
            match crate::zipkit::compress(&paths, &dest, &mut |_, _| true) {
                Ok(n) => Out::ok(format!("{}: {} archivo(s), {}\n", dest, n, human(fs::file_size(&dest).unwrap_or(0) as u64))),
                Err(e) => Out::err(format!("zip: {}", e)),
            }
        }
        "unzip" => {
            let (flags, ops) = getopts(args, &['d']);
            let Some(file) = ops.first() else {
                return Some(Out::err(String::from("uso: unzip [-l] [-o] ARCHIVO.zip [-d CARPETA]")));
            };
            let path = fs::normalize_path(ctx.cwd, file);
            if has(&flags, 'l') {
                return Some(match crate::zipkit::open(&path) {
                    Ok(ix) => {
                        let mut v: Vec<String> = ix
                            .entries
                            .iter()
                            .map(|e| format!("{:>8}  {}{}", human(e.size), e.name, if e.is_dir { "/" } else { "" }))
                            .collect();
                        v.push(format!("{} elemento(s)", ix.entries.len()));
                        Out::ok(join_lines(&v))
                    }
                    Err(e) => Out::err(format!("unzip: {}", e)),
                });
            }
            let dir = fs::normalize_path(ctx.cwd, &val(&flags, 'd').unwrap_or_else(|| String::from(ctx.cwd)));
            let target = crate::zipkit::Target::Into { dir, overwrite: has(&flags, 'o') };
            match crate::zipkit::extract(&path, "", &[], target, &mut |_, _| true) {
                Ok(r) => {
                    let mut s = format!("{} archivo(s) extraído(s) en {}\n", r.files, r.path);
                    if r.kept > 0 {
                        s.push_str(&format!("{} ya existía(n) y no se han tocado (usa -o para reemplazar)\n", r.kept));
                    }
                    if r.failed > 0 {
                        s.push_str(&format!("{}{} con error: {}{}\n", RED, r.failed, r.first_error, RESET));
                    }
                    Out { text: s, status: (r.failed > 0) as i32 }
                }
                Err(e) => Out::err(format!("unzip: {}", e)),
            }
        }
        "rm" => {
            let (flags, ops) = getopts(args, &[]);
            if ops.is_empty() {
                return Some(Out::err(String::from("uso: rm [-rf] RUTA...")));
            }
            let rec = has(&flags, 'r') || has(&flags, 'R');
            let mut v = Vec::new();
            let mut st = 0;
            for o in &ops {
                let p = fs::normalize_path(ctx.cwd, o);
                if p == "/" || p == "/Users" || p == "/Users/orbyt" || p == "/System" {
                    v.push(format!("{}rm: '{}' está protegido{}", RED, p, RESET));
                    st = 1;
                    continue;
                }
                if !fs::exists(&p) {
                    if !has(&flags, 'f') {
                        v.push(format!("{}rm: no existe '{}'{}", RED, o, RESET));
                        st = 1;
                    }
                    continue;
                }
                match remove_path(&p, rec) {
                    Ok(_) => {
                        if has(&flags, 'v') {
                            v.push(format!("eliminado '{}'", o));
                        }
                    }
                    Err(e) => {
                        v.push(format!("{}rm: {}{}", RED, e, RESET));
                        st = 1;
                    }
                }
            }
            orbyt_kernel::persist::mark_dirty();
            Out { text: join_lines(&v), status: st }
        }
        "mkdir" => {
            let (flags, ops) = getopts(args, &[]);
            if ops.is_empty() {
                return Some(Out::err(String::from("uso: mkdir [-p] CARPETA...")));
            }
            for o in &ops {
                let p = fs::normalize_path(ctx.cwd, o);
                if has(&flags, 'p') {
                    let mut acc = String::new();
                    for part in p.split('/').filter(|s| !s.is_empty()) {
                        acc.push('/');
                        acc.push_str(part);
                        if !fs::exists(&acc) {
                            if let Err(e) = fs::mkdir(&acc) {
                                return Some(Out::err(format!("mkdir: {}: {}", acc, e)));
                            }
                        }
                    }
                } else if fs::exists(&p) {
                    return Some(Out::err(format!("mkdir: '{}' ya existe", o)));
                } else if let Err(e) = fs::mkdir(&p) {
                    return Some(Out::err(format!("mkdir: {}: {}", o, e)));
                }
            }
            orbyt_kernel::persist::mark_dirty();
            Out::ok(String::new())
        }
        "touch" => {
            let (_, ops) = getopts(args, &[]);
            if ops.is_empty() {
                return Some(Out::err(String::from("uso: touch ARCHIVO...")));
            }
            for o in &ops {
                let p = fs::normalize_path(ctx.cwd, o);
                if !fs::exists(&p) {
                    if let Err(e) = fs::write_file(&p, b"") {
                        return Some(Out::err(format!("touch: {}: {}", o, e)));
                    }
                }
            }
            orbyt_kernel::persist::mark_dirty();
            Out::ok(String::new())
        }
        "find" => {
            let mut root = String::from(".");
            let mut name: Option<String> = None;
            let mut iname = false;
            let mut ty: Option<char> = None;
            let mut maxd = 32usize;
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "-name" | "-iname" => {
                        iname = args[i] == "-iname";
                        name = args.get(i + 1).cloned();
                        i += 2;
                    }
                    "-type" => {
                        ty = args.get(i + 1).and_then(|s| s.chars().next());
                        i += 2;
                    }
                    "-maxdepth" => {
                        maxd = args.get(i + 1).and_then(|s| s.parse().ok()).unwrap_or(32);
                        i += 2;
                    }
                    s => {
                        if i == 0 {
                            root = String::from(s);
                        }
                        i += 1;
                    }
                }
            }
            let abs = fs::normalize_path(ctx.cwd, &root);
            if !fs::exists(&abs) {
                return Some(Out::err(format!("find: '{}' no existe", root)));
            }
            let mut all = Vec::new();
            walk(&abs, 1, maxd, &mut all);
            let mut v = vec![root.clone()];
            v.retain(|_| name.is_none() && ty != Some('f'));
            for (p, d, _) in all {
                if let Some(t) = ty {
                    if (t == 'd') != d {
                        continue;
                    }
                }
                let base = p.rsplit('/').next().unwrap_or("");
                if let Some(n) = &name {
                    let ok = if iname { glob_match(&n.to_lowercase(), &base.to_lowercase()) } else { glob_match(n, base) };
                    if !ok {
                        continue;
                    }
                }
                // show relative to the given root like GNU find
                let shown = if root.starts_with('/') { p.clone() } else { format!("{}{}", root.trim_end_matches('/'), &p[abs.trim_end_matches('/').len()..]) };
                v.push(if d { format!("{}{}{}", BLUE, shown, RESET) } else { shown });
            }
            Out::ok(join_lines(&v))
        }
        "du" => {
            let (flags, ops) = getopts(args, &[]);
            let targets = if ops.is_empty() { vec!["."] } else { ops };
            let mut v = Vec::new();
            for t in targets {
                let p = fs::normalize_path(ctx.cwd, t);
                let fmt = |n: u64| if has(&flags, 'h') { human(n) } else { format!("{}", (n + 1023) / 1024) };
                if fs::is_dir(&p) && !has(&flags, 's') {
                    if let Ok(entries) = fs::list_dir(&p) {
                        for e in entries.iter().filter(|e| e.is_dir) {
                            let cp = format!("{}/{}", p.trim_end_matches('/'), e.name);
                            v.push(format!("{}\t{}/{}", fmt(dir_size(&cp)), t.trim_end_matches('/'), e.name));
                        }
                    }
                }
                let size = if fs::is_dir(&p) { dir_size(&p) } else { fs::read_file(&p).map(|d| d.len() as u64).unwrap_or(0) };
                v.push(format!("{}\t{}", fmt(size), t));
            }
            Out::ok(join_lines(&v))
        }
        "df" => {
            let used = dir_size("/");
            let m = memory::stats();
            let total = m.heap_total_bytes as u64;
            let pct = if total > 0 { used * 100 / total } else { 0 };
            Out::ok(format!(
                "{}S.ficheros        Tamaño  Usado  Libre  Uso%  Montado en{}\norbytfs           {:>6} {:>6} {:>6} {:>4}%  /\ntmpfs (RAM)       {:>6} {:>6} {:>6} {:>4}%  /dev/shm\n",
                CYAN,
                RESET,
                human(total),
                human(used),
                human(total.saturating_sub(used)),
                pct,
                human(m.total_ram_bytes),
                human(m.heap_used_bytes as u64),
                human(m.total_ram_bytes.saturating_sub(m.heap_used_bytes as u64)),
                if m.total_ram_bytes > 0 { m.heap_used_bytes as u64 * 100 / m.total_ram_bytes } else { 0 }
            ))
        }
        "stat" => {
            let Some(f) = args.first() else { return Some(Out::err(String::from("uso: stat ARCHIVO"))) };
            let p = fs::normalize_path(ctx.cwd, f);
            if !fs::exists(&p) {
                return Some(Out::err(format!("stat: no existe '{}'", f)));
            }
            let d = fs::is_dir(&p);
            let size = if d { dir_size(&p) } else { fs::read_file(&p).map(|x| x.len() as u64).unwrap_or(0) };
            Out::ok(format!(
                "  Archivo: {}\n   Tamaño: {} ({})\n     Tipo: {}\n  Permisos: {}\n Protegido: {}\n",
                p,
                size,
                human(size),
                if d { "directorio" } else { "archivo normal" },
                if d { "drwxr-xr-x" } else { "-rw-r--r--" },
                if fs::is_system_path(&p) { "sí (/System, solo lectura)" } else { "no" }
            ))
        }
        "file" => {
            let mut v = Vec::new();
            for f in args {
                let p = fs::normalize_path(ctx.cwd, f);
                if fs::is_dir(&p) {
                    v.push(format!("{}: directorio", f));
                } else {
                    match fs::read_file(&p) {
                        Ok(d) => v.push(format!("{}: {}", f, file_kind(&d, f))),
                        Err(e) => v.push(format!("{}: {}", f, e)),
                    }
                }
            }
            Out::ok(join_lines(&v))
        }
        "basename" => {
            let Some(p) = args.first() else { return Some(Out::err(String::from("uso: basename RUTA [SUFIJO]"))) };
            let mut b = String::from(p.trim_end_matches('/').rsplit('/').next().unwrap_or(""));
            if let Some(suf) = args.get(1) {
                if b.ends_with(suf.as_str()) && b != *suf {
                    b.truncate(b.len() - suf.len());
                }
            }
            Out::ok(format!("{}\n", b))
        }
        "dirname" => {
            let Some(p) = args.first() else { return Some(Out::err(String::from("uso: dirname RUTA"))) };
            let t = p.trim_end_matches('/');
            let d = match t.rfind('/') {
                Some(0) => "/",
                Some(i) => &t[..i],
                None => ".",
            };
            Out::ok(format!("{}\n", d))
        }
        "realpath" | "readlink" => {
            let v: Vec<String> = args.iter().filter(|a| !a.starts_with('-')).map(|a| fs::normalize_path(ctx.cwd, a)).collect();
            Out::ok(join_lines(&v))
        }
        "wget" | "download" => {
            let (flags, ops) = getopts(args, &['O', 'o']);
            let Some(url) = ops.first() else { return Some(Out::err(String::from("uso: wget URL [-O archivo]"))) };
            let url = if url.contains("://") { String::from(*url) } else { format!("https://{}", url) };
            let name = val(&flags, 'O').or_else(|| val(&flags, 'o')).unwrap_or_else(|| {
                let n = url.split('?').next().unwrap_or("").trim_end_matches('/').rsplit('/').next().unwrap_or("");
                if n.is_empty() || n.contains(':') {
                    String::from("index.html")
                } else {
                    String::from(n)
                }
            });
            match net::http_get(&url, 20_000, 8 * 1024 * 1024) {
                Ok(r) => {
                    let p = fs::normalize_path(ctx.cwd, &name);
                    match fs::write_file(&p, &r.body) {
                        Ok(()) => {
                            orbyt_kernel::persist::mark_dirty();
                            Out::ok(format!("{}HTTP {}{} · {} · {} guardado en {}\n", GREEN, r.status_code, RESET, r.content_type, human(r.body.len() as u64), p))
                        }
                        Err(e) => Out::err(format!("wget: {}", e)),
                    }
                }
                Err(e) => Out::err(format!("wget: {}", e)),
            }
        }
        // ── system ──
        "whoami" => Out::ok(String::from("orbyt\n")),
        "hostname" => Out::ok(format!("{}\n", ctx.env.vars.get("HOSTNAME").cloned().unwrap_or_else(|| String::from("orbytos")))),
        "id" => Out::ok(String::from("uid=501(orbyt) gid=20(staff) grupos=20(staff),80(admin)\n")),
        "groups" => Out::ok(String::from("staff admin\n")),
        "arch" => Out::ok(String::from("x86_64\n")),
        "tty" => Out::ok(String::from("/dev/ttys000\n")),
        "nproc" => Out::ok(format!("{}\n", io::cpu_info().logical_cores.max(1))),
        "lscpu" => {
            let c = io::cpu_info();
            Out::ok(format!(
                "{}Arquitectura:{}        x86_64\n{}Fabricante:{}          {}\n{}Modelo:{}              {}\n{}CPU(s):{}              {}\n{}Instrucciones:{}       {}{}{}{}\n",
                CYAN,
                RESET,
                CYAN,
                RESET,
                c.vendor_str(),
                CYAN,
                RESET,
                c.brand_str(),
                CYAN,
                RESET,
                c.logical_cores,
                CYAN,
                RESET,
                if c.sse { "sse " } else { "" },
                if c.sse2 { "sse2 " } else { "" },
                if c.sse4_2 { "sse4.2 " } else { "" },
                if c.avx { "avx" } else { "" }
            ))
        }
        "free" => {
            let (flags, _) = getopts(args, &[]);
            let m = memory::stats();
            let f = |n: u64| if has(&flags, 'h') || has(&flags, 'm') { human(n) } else { format!("{}", n / 1024) };
            let total = m.total_ram_bytes;
            let heap_used = m.heap_used_bytes as u64;
            Out::ok(format!(
                "{}               total        usado        libre{}\nMem:     {:>12} {:>12} {:>12}\nHeap:    {:>12} {:>12} {:>12}\n",
                CYAN,
                RESET,
                f(total),
                f(heap_used),
                f(total.saturating_sub(heap_used)),
                f(m.heap_total_bytes as u64),
                f(heap_used),
                f(m.heap_free_bytes as u64)
            ))
        }
        "top" | "htop" => {
            let mut ps = task::list_processes();
            ps.sort_by(|a, b| b.cpu_ticks.cmp(&a.cpu_ticks));
            let total: u64 = ps.iter().map(|p| p.cpu_ticks).sum::<u64>().max(1);
            let m = memory::stats();
            let mut v = vec![
                format!("{}top{} - activo {} s · {} procesos · heap {} / {}", GREEN, RESET, timer::uptime_ms() / 1000, ps.len(), human(m.heap_used_bytes as u64), human(m.heap_total_bytes as u64)),
                format!("{}  PID  %CPU   MEM      ESTADO   NOMBRE{}", CYAN, RESET),
            ];
            for p in ps.iter().take(25) {
                v.push(format!("  {:>3}  {:>4.1}  {:>6}   {:<7}  {}", p.pid, p.cpu_ticks as f64 * 100.0 / total as f64, human(p.mem_kb as u64 * 1024), p.state.as_str(), p.name));
            }
            Out::ok(join_lines(&v))
        }
        "lsblk" => {
            let used = dir_size("/");
            Out::ok(format!(
                "{}NAME    TAMAÑO  TIPO  MONTAJE{}\nsda       64M   disk\n├─sda1    32M   part  /boot/efi\n└─sda2    32M   part  / (orbytfs, {} usados)\n",
                CYAN,
                RESET,
                human(used)
            ))
        }
        "lsusb" => {
            let mut v = Vec::new();
            for d in pci::devices() {
                if d.class_name().to_ascii_lowercase().contains("usb") || (d.class_code == 0x0c && d.subclass == 0x03) {
                    v.push(format!("Bus {:03} Controlador {:04x}:{:04x} {} — {}", d.bus, d.vendor_id, d.device_id, d.vendor_name(), d.class_name()));
                }
            }
            if v.is_empty() {
                v.push(String::from("No se detectaron controladores USB"));
            }
            Out::ok(join_lines(&v))
        }
        "env" | "printenv" | "set" => {
            if cmd == "printenv" {
                if let Some(k) = args.first() {
                    return Some(match ctx.env.vars.get(k.as_str()) {
                        Some(v) => Out::ok(format!("{}\n", v)),
                        None => Out { text: String::new(), status: 1 },
                    });
                }
            }
            let mut v: Vec<String> = ctx.env.vars.iter().map(|(k, x)| format!("{}{}{}={}", CYAN, k, RESET, x)).collect();
            v.push(format!("{}PWD{}={}", CYAN, RESET, ctx.cwd));
            Out::ok(join_lines(&v))
        }
        "export" => {
            for a in args {
                if let Some((k, v)) = a.split_once('=') {
                    ctx.env.vars.insert(String::from(k), String::from(v));
                }
            }
            if args.is_empty() {
                let v: Vec<String> = ctx.env.vars.iter().map(|(k, x)| format!("export {}=\"{}\"", k, x)).collect();
                Out::ok(join_lines(&v))
            } else {
                Out::ok(String::new())
            }
        }
        "unset" => {
            for a in args {
                ctx.env.vars.remove(a.as_str());
            }
            Out::ok(String::new())
        }
        "alias" => {
            if args.is_empty() {
                let v: Vec<String> = ctx.env.aliases.iter().map(|(k, x)| format!("alias {}='{}'", k, x)).collect();
                return Some(Out::ok(join_lines(&v)));
            }
            let joined = args.join(" ");
            match joined.split_once('=') {
                Some((k, v)) => {
                    ctx.env.aliases.insert(String::from(k.trim()), String::from(v.trim().trim_matches('\'').trim_matches('"')));
                    Out::ok(String::new())
                }
                None => match ctx.env.aliases.get(joined.trim()) {
                    Some(v) => Out::ok(format!("alias {}='{}'\n", joined.trim(), v)),
                    None => Out::err(format!("alias: {}: no existe", joined.trim())),
                },
            }
        }
        "unalias" => {
            for a in args {
                ctx.env.aliases.remove(a.as_str());
            }
            Out::ok(String::new())
        }
        "history" => {
            if args.first().map(|a| a == "-c").unwrap_or(false) {
                ctx.history.clear();
                return Some(Out::ok(String::new()));
            }
            let n = args.first().and_then(|a| a.parse::<usize>().ok()).unwrap_or(ctx.history.len());
            let start = ctx.history.len().saturating_sub(n);
            let v: Vec<String> = ctx.history[start..].iter().enumerate().map(|(i, h)| format!("{}{:>5}{}  {}", DIM, start + i + 1, RESET, h)).collect();
            Out::ok(join_lines(&v))
        }
        "which" | "type" | "command" => {
            let names: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
            let mut v = Vec::new();
            let mut st = 0;
            for n in names {
                if let Some(a) = ctx.env.aliases.get(n.as_str()) {
                    v.push(format!("{}: alias de '{}'", n, a));
                } else if is_command(n) {
                    v.push(format!("/System/bin/{}", n));
                } else {
                    v.push(format!("{}{}: no encontrado{}", RED, n, RESET));
                    st = 1;
                }
            }
            Out { text: join_lines(&v), status: st }
        }
        "date" => {
            let dt = rtc::read_datetime();
            const DAYS: [&str; 7] = ["domingo", "lunes", "martes", "miércoles", "jueves", "viernes", "sábado"];
            const MONTHS: [&str; 12] = ["enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre"];
            let wd = DAYS[(dt.weekday.max(1) as usize - 1).min(6)];
            let mo = MONTHS[(dt.month.max(1) as usize - 1).min(11)];
            if let Some(fmt) = args.first().and_then(|a| a.strip_prefix('+')) {
                let mut s = String::new();
                let mut it = fmt.chars();
                while let Some(c) = it.next() {
                    if c != '%' {
                        s.push(c);
                        continue;
                    }
                    match it.next() {
                        Some('Y') => s.push_str(&format!("{:04}", dt.year)),
                        Some('y') => s.push_str(&format!("{:02}", dt.year % 100)),
                        Some('m') => s.push_str(&format!("{:02}", dt.month)),
                        Some('d') => s.push_str(&format!("{:02}", dt.day)),
                        Some('e') => s.push_str(&format!("{:>2}", dt.day)),
                        Some('H') => s.push_str(&format!("{:02}", dt.hour)),
                        Some('M') => s.push_str(&format!("{:02}", dt.minute)),
                        Some('S') => s.push_str(&format!("{:02}", dt.second)),
                        Some('A') => s.push_str(wd),
                        Some('a') => s.push_str(&wd[..3]),
                        Some('B') => s.push_str(mo),
                        Some('b') => s.push_str(&mo[..3]),
                        Some('F') => s.push_str(&format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day)),
                        Some('T') => s.push_str(&format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)),
                        Some('s') => s.push_str(&format!("{}", timer::uptime_ms() / 1000)),
                        Some('n') => s.push('\n'),
                        Some('%') => s.push('%'),
                        Some(o) => {
                            s.push('%');
                            s.push(o);
                        }
                        None => s.push('%'),
                    }
                }
                Out::ok(format!("{}\n", s))
            } else {
                Out::ok(format!("{}, {} de {} de {}, {:02}:{:02}:{:02}\n", wd, dt.day, mo, dt.year, dt.hour, dt.minute, dt.second))
            }
        }
        "cal" => {
            let dt = rtc::read_datetime();
            let month = args.first().and_then(|a| a.parse::<u32>().ok()).filter(|m| (1..=12).contains(m)).unwrap_or(dt.month as u32);
            let year = args.get(1).and_then(|a| a.parse::<i32>().ok()).unwrap_or(dt.year as i32);
            Out::ok(calendar(month, year, if month == dt.month as u32 && year == dt.year as i32 { dt.day as u32 } else { 0 }))
        }
        "sleep" => {
            let s = args.first().and_then(|a| a.trim_end_matches('s').parse::<f64>().ok()).unwrap_or(1.0).clamp(0.0, 10.0);
            timer::sleep_ms((s * 1000.0) as u64);
            Out::ok(String::new())
        }
        "true" | ":" => Out::ok(String::new()),
        "false" => Out { text: String::new(), status: 1 },
        "test" | "[" => {
            let mut a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            if cmd == "[" {
                if a.last() != Some(&"]") {
                    return Some(Out::err(String::from("[: falta ']'")));
                }
                a.pop();
            }
            Out { text: String::new(), status: if eval_test(&a, ctx.cwd) { 0 } else { 1 } }
        }
        "man" | "help" => {
            if let Some(name) = args.first() {
                match COMMANDS.iter().find(|(n, _)| n == name) {
                    Some((n, d)) => Out::ok(format!("{}{}{}\n  {}\n", GREEN, n, RESET, d)),
                    None => return None, // let the terminal answer for its own commands
                }
            } else {
                return None;
            }
        }
        // ── fun ──
        "fortune" => {
            let i = (ctx.env.rand() % FORTUNES.len() as u64) as usize;
            Out::ok(format!("{}\n", FORTUNES[i]))
        }
        "cowsay" => {
            let msg = if args.is_empty() { String::from(stdin.unwrap_or("Muuu").trim()) } else { args.join(" ") };
            let msg = if msg.is_empty() { String::from("Muuu") } else { msg };
            let ch: Vec<char> = msg.chars().collect();
            let lines: Vec<String> = ch.chunks(40).map(|c| c.iter().collect()).collect();
            let w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
            let mut v = vec![format!(" {}", "_".repeat(w + 2))];
            for (i, l) in lines.iter().enumerate() {
                let (a, b) = if lines.len() == 1 {
                    ('<', '>')
                } else if i == 0 {
                    ('/', '\\')
                } else if i == lines.len() - 1 {
                    ('\\', '/')
                } else {
                    ('|', '|')
                };
                v.push(format!("{} {:<w$} {}", a, l, b, w = w));
            }
            v.push(format!(" {}", "-".repeat(w + 2)));
            for l in ["        \\   ^__^", "         \\  (oo)\\_______", "            (__)\\       )\\/\\", "                ||----w |", "                ||     ||"] {
                v.push(String::from(l));
            }
            Out::ok(join_lines(&v))
        }
        "figlet" | "banner" | "toilet" => {
            let msg = if args.is_empty() { String::from(stdin.unwrap_or("Orbyt").trim()) } else { args.join(" ") };
            let mut v = Vec::new();
            for word_line in msg.chars().collect::<Vec<_>>().chunks(12) {
                for row in 0..5 {
                    let mut s = String::new();
                    for &c in word_line {
                        s.push_str(&glyph5(c)[row].replace('#', "█"));
                        s.push(' ');
                    }
                    v.push(String::from(s.trim_end()));
                }
                v.push(String::new());
            }
            Out::ok(join_lines(&v))
        }
        "lolcat" | "rainbow" => {
            let text = if args.is_empty() { String::from(stdin.unwrap_or("")) } else { args.join(" ") + "\n" };
            let mut s = String::new();
            for (li, l) in lines_of(&strip_ansi(&text)).iter().enumerate() {
                for (ci, c) in l.chars().enumerate() {
                    let (r, g, b) = hsv((li as f64 * 0.04) + ci as f64 * 0.025);
                    s.push_str(&fg(r, g, b));
                    s.push(c);
                }
                s.push_str(RESET);
                s.push('\n');
            }
            Out::ok(s)
        }
        "colors" | "colortest" => {
            let mut v = Vec::new();
            let names = ["rojo", "naranja", "amarillo", "verde", "cian", "azul", "violeta", "rosa"];
            let mut s = String::new();
            for (i, n) in names.iter().enumerate() {
                let (r, g, b) = hsv(i as f64 / 8.0);
                s.push_str(&format!("{}███ {:<9}{}", fg(r, g, b), n, RESET));
                if i % 4 == 3 {
                    v.push(core::mem::take(&mut s));
                }
            }
            let mut grad = String::new();
            for i in 0..64 {
                let (r, g, b) = hsv(i as f64 / 64.0);
                grad.push_str(&fg(r, g, b));
                grad.push('█');
            }
            grad.push_str(RESET);
            v.push(grad);
            let mut gray = String::new();
            for i in 0..32 {
                let c = (i * 8) as u8;
                gray.push_str(&fg(c, c, c));
                gray.push_str("██");
            }
            gray.push_str(RESET);
            v.push(gray);
            Out::ok(join_lines(&v))
        }
        "matrix" => {
            let chars: Vec<char> = "ｱｲｳｴｵｶｷｸｹｺ0123456789ABCDEF@#$%&*+=<>".chars().collect();
            let mut v = Vec::new();
            for row in 0..16 {
                let mut s = String::new();
                for _ in 0..64 {
                    let r = ctx.env.rand();
                    let bright = 120 + (r % 136) as u8;
                    if r % 5 == 0 {
                        s.push(' ');
                    } else {
                        s.push_str(&fg(20, bright, 60 + (row * 4) as u8));
                        s.push(chars[(r >> 8) as usize % chars.len()]);
                    }
                }
                s.push_str(RESET);
                v.push(s);
            }
            Out::ok(join_lines(&v))
        }
        "weather" | "tiempo" => {
            let city = if args.is_empty() { String::from("Barcelona") } else { args.join("+") };
            let url = format!("https://wttr.in/{}?format=%l:+%c+%t+(sensación+%f),+viento+%w,+humedad+%h&lang=es", net::url_encode(&city).replace("%2B", "+"));
            match net::http_get(&url, 12_000, 4096) {
                Ok(r) if r.status_code == 200 => Out::ok(format!("{}\n", String::from_utf8_lossy(&r.body).trim())),
                Ok(r) => Out::err(format!("weather: HTTP {}", r.status_code)),
                Err(e) => Out::err(format!("weather: {}", e)),
            }
        }
        "sudo" | "doas" => {
            if args.is_empty() {
                return Some(Out::err(String::from("uso: sudo COMANDO")));
            }
            let mut out = run(args, stdin, ctx)?;
            out.text = format!("{}", out.text);
            out
        }
        _ => return None,
    };
    Some(out)
}

pub fn is_command(n: &str) -> bool {
    COMMANDS.iter().any(|(c, _)| *c == n)
        || matches!(
            n,
            "egrep" | "fgrep" | "hexdump" | "od" | "printenv" | "set" | "type" | "command" | "banner" | "toilet" | "rainbow" | "htop" | "uuid" | "rand" | "crc32" | "readlink"
                | "download" | "tiempo" | "doas" | "colortest" | "[" | ":" | "groups" | "tty"
        )
        || crate::apps::terminal::BUILTINS.contains(&n)
}

pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' && it.peek() == Some(&'[') {
            it.next();
            for d in it.by_ref() {
                if d.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('e') => out.push('\x1b'),
            Some('\\') => out.push('\\'),
            Some('0') => out.push('\0'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn printf(fmt: &str, args: &[String]) -> String {
    let fmt = unescape(fmt);
    let mut out = String::new();
    let mut ai = 0;
    loop {
        let mut used = false;
        let mut it = fmt.chars().peekable();
        while let Some(c) = it.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            // flags/width/precision
            let mut spec = String::new();
            while let Some(&d) = it.peek() {
                if d.is_ascii_digit() || d == '.' || d == '-' {
                    spec.push(d);
                    it.next();
                } else {
                    break;
                }
            }
            let conv = it.next().unwrap_or('%');
            if conv == '%' {
                out.push('%');
                continue;
            }
            let arg = args.get(ai).cloned().unwrap_or_default();
            ai += 1;
            used = true;
            let left = spec.starts_with('-');
            let spec2 = spec.trim_start_matches('-');
            let (w, prec) = match spec2.split_once('.') {
                Some((a, b)) => (a.parse::<usize>().unwrap_or(0), b.parse::<usize>().ok()),
                None => (spec2.parse::<usize>().unwrap_or(0), None),
            };
            let body = match conv {
                'd' | 'i' => format!("{}", calc(&arg).map(|v| v as i64).unwrap_or(0)),
                'f' => format!("{:.*}", prec.unwrap_or(6), calc(&arg).unwrap_or(0.0)),
                'x' => format!("{:x}", arg.parse::<i64>().unwrap_or(0)),
                'X' => format!("{:X}", arg.parse::<i64>().unwrap_or(0)),
                'o' => format!("{:o}", arg.parse::<i64>().unwrap_or(0)),
                'c' => arg.chars().next().map(String::from).unwrap_or_default(),
                _ => match prec {
                    Some(p) => arg.chars().take(p).collect(),
                    None => arg,
                },
            };
            let n = body.chars().count();
            if n < w {
                if left {
                    out.push_str(&body);
                    out.push_str(&" ".repeat(w - n));
                } else {
                    out.push_str(&" ".repeat(w - n));
                    out.push_str(&body);
                }
            } else {
                out.push_str(&body);
            }
        }
        if !used || ai >= args.len() {
            break;
        }
    }
    out
}

fn calendar(month: u32, year: i32, today: u32) -> String {
    const MONTHS: [&str; 12] = ["Enero", "Febrero", "Marzo", "Abril", "Mayo", "Junio", "Julio", "Agosto", "Septiembre", "Octubre", "Noviembre", "Diciembre"];
    // Zeller-like: day of week of the 1st (0 = Monday)
    let (y, m) = if month < 3 { (year - 1, month + 12) } else { (year, month) };
    let k = y.rem_euclid(100);
    let j = y.div_euclid(100);
    let h = (1 + (13 * (m as i32 + 1)) / 5 + k + k / 4 + j / 4 + 5 * j).rem_euclid(7); // 0 = Saturday
    let first_mon = (h + 5).rem_euclid(7) as u32;
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    let title = format!("{} {}", MONTHS[(month - 1) as usize], year);
    let mut v = vec![format!("{}{:^20}{}", CYAN, title, RESET), format!("{}Lu Ma Mi Ju Vi Sá Do{}", DIM, RESET)];
    let mut line = "   ".repeat(first_mon as usize);
    let mut col = first_mon;
    for d in 1..=days {
        if d == today {
            line.push_str(&format!("{}{:>2}{} ", GREEN, d, RESET));
        } else {
            line.push_str(&format!("{:>2} ", d));
        }
        col += 1;
        if col == 7 {
            v.push(String::from(line.trim_end()));
            line.clear();
            col = 0;
        }
    }
    if !line.is_empty() {
        v.push(String::from(line.trim_end()));
    }
    join_lines(&v)
}

fn eval_test(a: &[&str], cwd: &str) -> bool {
    match a {
        [] => false,
        ["!", rest @ ..] => !eval_test(rest, cwd),
        [s] => !s.is_empty(),
        ["-n", s] => !s.is_empty(),
        ["-z", s] => s.is_empty(),
        ["-e", p] => fs::exists(&fs::normalize_path(cwd, p)),
        ["-f", p] => {
            let p = fs::normalize_path(cwd, p);
            fs::exists(&p) && !fs::is_dir(&p)
        }
        ["-d", p] => fs::is_dir(&fs::normalize_path(cwd, p)),
        ["-s", p] => fs::read_file(&fs::normalize_path(cwd, p)).map(|d| !d.is_empty()).unwrap_or(false),
        [x, "=", y] | [x, "==", y] => x == y,
        [x, "!=", y] => x != y,
        [x, op, y] => {
            let (Ok(a), Ok(b)) = (x.parse::<i64>(), y.parse::<i64>()) else { return false };
            match *op {
                "-eq" => a == b,
                "-ne" => a != b,
                "-lt" => a < b,
                "-le" => a <= b,
                "-gt" => a > b,
                "-ge" => a >= b,
                _ => false,
            }
        }
        _ => false,
    }
}

fn ls(args: &[String], ctx: &mut ShCtx) -> Out {
    let (flags, ops) = getopts(args, &[]);
    let long = has(&flags, 'l');
    let all = has(&flags, 'a') || has(&flags, 'A');
    let hum = has(&flags, 'h');
    let one = has(&flags, '1');
    let by_size = has(&flags, 'S');
    let rev = has(&flags, 'r');
    let targets: Vec<&str> = if ops.is_empty() { vec!["."] } else { ops };
    let mut v = Vec::new();
    let mut st = 0;
    for (ti, t) in targets.iter().enumerate() {
        let p = fs::normalize_path(ctx.cwd, t);
        if !fs::exists(&p) {
            v.push(format!("{}ls: no existe '{}'{}", RED, t, RESET));
            st = 1;
            continue;
        }
        if !fs::is_dir(&p) {
            let size = fs::read_file(&p).map(|d| d.len()).unwrap_or(0);
            v.push(if long { format!("-rw-r--r--  orbyt  staff  {:>8}  {}", if hum { human(size as u64) } else { size.to_string() }, t) } else { String::from(*t) });
            continue;
        }
        if targets.len() > 1 {
            if ti > 0 {
                v.push(String::new());
            }
            v.push(format!("{}:", t));
        }
        let mut entries = match fs::list_dir(&p) {
            Ok(e) => e,
            Err(e) => {
                v.push(format!("{}ls: {}{}", RED, e, RESET));
                st = 1;
                continue;
            }
        };
        entries.retain(|e| all || !e.name.starts_with('.'));
        if by_size {
            entries.sort_by(|a, b| b.size.cmp(&a.size));
        } else {
            entries.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        }
        if rev {
            entries.reverse();
        }
        let color = |name: &str, dir: bool| -> String {
            let l = name.to_ascii_lowercase();
            if dir {
                format!("{}{}/{}", BLUE, name, RESET)
            } else if l.ends_with(".png") || l.ends_with(".jpg") || l.ends_with(".svg") {
                format!("{}{}{}", MAGENTA, name, RESET)
            } else if l.ends_with(".orp") || l.ends_with(".zip") {
                format!("{}{}{}", RED, name, RESET)
            } else if l.ends_with(".mp3") || l.ends_with(".wav") {
                format!("{}{}{}", CYAN, name, RESET)
            } else if l.ends_with(".orbs") || l.ends_with(".js") || l.ends_with(".sh") || l.ends_with(".py") {
                format!("{}{}{}", GREEN, name, RESET)
            } else if l.ends_with(".md") || l.ends_with(".txt") {
                format!("{}{}{}", YELLOW, name, RESET)
            } else {
                String::from(name)
            }
        };
        if long {
            let total: usize = entries.iter().map(|e| e.size).sum();
            v.push(format!("total {}", if hum { human(total as u64) } else { format!("{}", (total + 1023) / 1024) }));
            for e in &entries {
                let size = if e.is_dir { 0 } else { e.size };
                v.push(format!(
                    "{}{}  orbyt  staff  {:>8}  {}",
                    if e.is_dir { "d" } else { "-" },
                    if e.is_dir { "rwxr-xr-x" } else { "rw-r--r--" },
                    if hum { human(size as u64) } else { size.to_string() },
                    color(&e.name, e.is_dir)
                ));
            }
        } else if one || entries.len() <= 4 {
            for e in &entries {
                v.push(color(&e.name, e.is_dir));
            }
        } else {
            // columns
            let w = entries.iter().map(|e| e.name.chars().count() + if e.is_dir { 1 } else { 0 }).max().unwrap_or(8) + 2;
            let cols = (96 / w).clamp(1, 8);
            for ch in entries.chunks(cols) {
                let mut s = String::new();
                for e in ch {
                    let n = e.name.chars().count() + if e.is_dir { 1 } else { 0 };
                    s.push_str(&color(&e.name, e.is_dir));
                    s.push_str(&" ".repeat(w.saturating_sub(n)));
                }
                v.push(String::from(s.trim_end()));
            }
        }
    }
    Out { text: join_lines(&v), status: st }
}

fn sed(args: &[String], stdin: Option<&str>, ctx: &mut ShCtx) -> Out {
    let mut quiet = false;
    let mut inplace = false;
    let mut scripts: Vec<String> = Vec::new();
    let mut files: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" => quiet = true,
            "-i" => inplace = true,
            "-e" => {
                i += 1;
                if let Some(s) = args.get(i) {
                    scripts.push(s.clone());
                }
            }
            "-E" | "-r" => {}
            s => {
                if scripts.is_empty() {
                    scripts.push(String::from(s));
                } else {
                    files.push(s);
                }
            }
        }
        i += 1;
    }
    if scripts.is_empty() {
        return Out::err(String::from("uso: sed [-n] [-i] 's/patrón/reemplazo/g' [archivo]"));
    }
    // compile commands
    enum Addr {
        All,
        Line(usize),
        Last,
        Re(Regex),
    }
    enum Op {
        Sub(Regex, String, bool, bool),
        Del,
        Print,
        Quit,
    }
    let mut prog: Vec<(Addr, Op)> = Vec::new();
    for sc in scripts.iter().flat_map(|s| s.split(';').map(String::from).collect::<Vec<_>>()) {
        let sc = sc.trim();
        if sc.is_empty() {
            continue;
        }
        let c: Vec<char> = sc.chars().collect();
        let mut k = 0;
        let addr = if c[0].is_ascii_digit() {
            while k < c.len() && c[k].is_ascii_digit() {
                k += 1;
            }
            Addr::Line(c[..k].iter().collect::<String>().parse().unwrap_or(0))
        } else if c[0] == '$' {
            k = 1;
            Addr::Last
        } else if c[0] == '/' {
            let end = c[1..].iter().position(|&x| x == '/').map(|p| p + 1);
            let Some(end) = end else { return Out::err(String::from("sed: dirección /regex/ sin cerrar")) };
            let re: String = c[1..end].iter().collect();
            k = end + 1;
            match Regex::new(&re, false) {
                Ok(r) => Addr::Re(r),
                Err(e) => return Out::err(format!("sed: {}", e)),
            }
        } else {
            Addr::All
        };
        let rest: String = c[k..].iter().collect();
        let rest = rest.trim();
        let op = if let Some(body) = rest.strip_prefix('s') {
            let d = body.chars().next().unwrap_or('/');
            let parts: Vec<&str> = body[d.len_utf8()..].split(d).collect();
            if parts.len() < 2 {
                return Out::err(format!("sed: comando 's' incompleto: {}", sc));
            }
            let fl = parts.get(2).copied().unwrap_or("");
            match Regex::new(parts[0], fl.contains('i') || fl.contains('I')) {
                Ok(r) => Op::Sub(r, String::from(parts[1]), fl.contains('g'), fl.contains('p')),
                Err(e) => return Out::err(format!("sed: {}", e)),
            }
        } else if rest == "d" {
            Op::Del
        } else if rest == "p" {
            Op::Print
        } else if rest == "q" {
            Op::Quit
        } else {
            return Out::err(format!("sed: comando no soportado: {}", sc));
        };
        prog.push((addr, op));
    }
    let run_on = |text: &str| -> String {
        let ls = lines_of(text);
        let n = ls.len();
        let mut out = Vec::new();
        'lines: for (idx, l) in ls.iter().enumerate() {
            let mut cur = String::from(*l);
            let mut deleted = false;
            for (addr, op) in &prog {
                let hit = match addr {
                    Addr::All => true,
                    Addr::Line(x) => idx + 1 == *x,
                    Addr::Last => idx + 1 == n,
                    Addr::Re(r) => r.is_match(&cur),
                };
                if !hit {
                    continue;
                }
                match op {
                    Op::Sub(r, rep, g, p) => {
                        if r.is_match(&cur) {
                            cur = r.replace(&cur, rep, *g);
                            if *p {
                                out.push(cur.clone());
                            }
                        }
                    }
                    Op::Del => {
                        deleted = true;
                        break;
                    }
                    Op::Print => out.push(cur.clone()),
                    Op::Quit => {
                        if !quiet {
                            out.push(cur.clone());
                        }
                        break 'lines;
                    }
                }
            }
            if !deleted && !quiet {
                out.push(cur);
            }
        }
        join_lines(&out)
    };
    if inplace {
        for f in &files {
            let p = fs::normalize_path(ctx.cwd, f);
            match fs::read_to_string(&p) {
                Ok(t) => {
                    let r = run_on(&t);
                    if let Err(e) = fs::write_file(&p, r.as_bytes()) {
                        return Out::err(format!("sed: {}: {}", f, e));
                    }
                }
                Err(e) => return Out::err(format!("sed: {}: {}", f, e)),
            }
        }
        orbyt_kernel::persist::mark_dirty();
        return Out::ok(String::new());
    }
    match read_inputs(ctx, &files, stdin) {
        Ok(t) => Out::ok(run_on(&t)),
        Err(e) => Out::err(format!("sed: {}", e)),
    }
}

fn awk(args: &[String], stdin: Option<&str>, ctx: &mut ShCtx) -> Out {
    let (flags, ops) = getopts(args, &['F', 'v']);
    let Some(prog) = ops.first() else { return Out::err(String::from("uso: awk [-F sep] '/patrón/ {print $1, $2}' [archivo]")) };
    let sep = val(&flags, 'F').map(|s| unescape(&s));
    let files: Vec<&str> = ops[1..].to_vec();
    let text = match read_inputs(ctx, &files, stdin) {
        Ok(t) => t,
        Err(e) => return Out::err(format!("awk: {}", e)),
    };
    // Rules: [BEGIN|END|/re/|expr]? { actions }
    struct Rule {
        kind: u8, // 0 normal, 1 BEGIN, 2 END
        re: Option<Regex>,
        cond: Option<String>,
        body: String,
    }
    let mut rules = Vec::new();
    let p = prog.trim();
    let mut rest = p;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let (kind, re, cond, after) = if let Some(r) = rest.strip_prefix("BEGIN") {
            (1u8, None, None, r)
        } else if let Some(r) = rest.strip_prefix("END") {
            (2, None, None, r)
        } else if let Some(r) = rest.strip_prefix('/') {
            let Some(e) = r.find('/') else { return Out::err(String::from("awk: /regex/ sin cerrar")) };
            match Regex::new(&r[..e], false) {
                Ok(x) => (0, Some(x), None, &r[e + 1..]),
                Err(er) => return Out::err(format!("awk: {}", er)),
            }
        } else if !rest.starts_with('{') {
            let e = rest.find('{').unwrap_or(rest.len());
            (0, None, Some(String::from(rest[..e].trim())), &rest[e..])
        } else {
            (0, None, None, rest)
        };
        let after = after.trim_start();
        let (body, next) = if let Some(b) = after.strip_prefix('{') {
            let mut depth = 1;
            let mut end = b.len();
            for (i, ch) in b.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            (String::from(&b[..end]), &b[(end + 1).min(b.len())..])
        } else {
            (String::from("print"), after)
        };
        rules.push(Rule { kind, re, cond, body });
        if next.len() >= rest.len() {
            break;
        }
        rest = next;
    }
    let mut vars: BTreeMap<String, f64> = BTreeMap::new();
    let mut out = Vec::new();
    let lines = lines_of(&text);
    let total = lines.len();
    let exec = |body: &str, fields: &[&str], line: &str, nr: usize, vars: &mut BTreeMap<String, f64>, out: &mut Vec<String>| {
        for stmt in body.split(';') {
            let stmt = stmt.trim();
            if stmt.is_empty() {
                continue;
            }
            let field = |tok: &str, vars: &BTreeMap<String, f64>| -> String {
                let tok = tok.trim();
                if let Some(n) = tok.strip_prefix('$') {
                    let idx = if n == "NF" { fields.len() } else { n.parse::<usize>().unwrap_or(0) };
                    return if idx == 0 { String::from(line) } else { String::from(*fields.get(idx - 1).unwrap_or(&"")) };
                }
                if tok.starts_with('"') && tok.ends_with('"') && tok.len() >= 2 {
                    return unescape(&tok[1..tok.len() - 1]);
                }
                match tok {
                    "NR" => format!("{}", nr),
                    "NF" => format!("{}", fields.len()),
                    "length" | "length()" => format!("{}", line.chars().count()),
                    _ => {
                        if let Some(v) = vars.get(tok) {
                            return fmt_num(*v);
                        }
                        // arithmetic over fields / vars
                        let mut e = String::from(tok);
                        for (k, v) in vars.iter() {
                            e = e.replace(k.as_str(), &fmt_num(*v));
                        }
                        let mut e2 = String::new();
                        let ch: Vec<char> = e.chars().collect();
                        let mut i = 0;
                        while i < ch.len() {
                            if ch[i] == '$' {
                                let s = i + 1;
                                let mut j = s;
                                while j < ch.len() && ch[j].is_ascii_digit() {
                                    j += 1;
                                }
                                let n: usize = ch[s..j].iter().collect::<String>().parse().unwrap_or(0);
                                let f = if n == 0 { line } else { fields.get(n - 1).copied().unwrap_or("0") };
                                e2.push_str(&format!("({})", f.trim().parse::<f64>().unwrap_or(0.0)));
                                i = j;
                            } else {
                                e2.push(ch[i]);
                                i += 1;
                            }
                        }
                        calc(&e2).map(fmt_num).unwrap_or_else(|_| String::from(tok))
                    }
                }
            };
            if let Some(rest) = stmt.strip_prefix("print") {
                let rest = rest.trim();
                if rest.is_empty() {
                    out.push(String::from(line));
                    continue;
                }
                // split on commas outside quotes
                let mut items = Vec::new();
                let mut cur = String::new();
                let mut inq = false;
                for c in rest.chars() {
                    match c {
                        '"' => {
                            inq = !inq;
                            cur.push(c);
                        }
                        ',' if !inq => items.push(core::mem::take(&mut cur)),
                        _ => cur.push(c),
                    }
                }
                items.push(cur);
                let parts: Vec<String> = items
                    .iter()
                    .map(|it| {
                        // juxtaposition: "a" $1 "b"
                        let mut s = String::new();
                        let mut tok = String::new();
                        let mut inq = false;
                        for c in it.trim().chars() {
                            if c == '"' {
                                if inq {
                                    tok.push(c);
                                    s.push_str(&field(&tok, vars));
                                    tok.clear();
                                } else {
                                    if !tok.trim().is_empty() {
                                        s.push_str(&field(&tok, vars));
                                    }
                                    tok.clear();
                                    tok.push(c);
                                }
                                inq = !inq;
                            } else if c == ' ' && !inq {
                                if !tok.trim().is_empty() {
                                    s.push_str(&field(&tok, vars));
                                }
                                tok.clear();
                            } else {
                                tok.push(c);
                            }
                        }
                        if !tok.trim().is_empty() {
                            s.push_str(&field(&tok, vars));
                        }
                        s
                    })
                    .collect();
                out.push(parts.join(" "));
            } else if let Some((lhs, rhs)) = stmt.split_once("+=") {
                let v = field(rhs, vars).parse::<f64>().unwrap_or(0.0);
                *vars.entry(String::from(lhs.trim())).or_insert(0.0) += v;
            } else if let Some(name) = stmt.strip_suffix("++") {
                *vars.entry(String::from(name.trim())).or_insert(0.0) += 1.0;
            } else if let Some((lhs, rhs)) = stmt.split_once('=') {
                let v = field(rhs, vars).parse::<f64>().unwrap_or(0.0);
                vars.insert(String::from(lhs.trim()), v);
            }
        }
    };
    for r in rules.iter().filter(|r| r.kind == 1) {
        exec(&r.body, &[], "", 0, &mut vars, &mut out);
    }
    for (i, line) in lines.iter().enumerate() {
        let fields: Vec<&str> = match &sep {
            Some(s) if !s.is_empty() && s != " " => line.split(s.as_str()).collect(),
            _ => line.split_whitespace().collect(),
        };
        for r in rules.iter().filter(|r| r.kind == 0) {
            if let Some(re) = &r.re {
                if !re.is_match(line) {
                    continue;
                }
            }
            if let Some(c) = &r.cond {
                // simple conditions: $N op value, NR op value
                let ok = awk_cond(c, &fields, i + 1);
                if !ok {
                    continue;
                }
            }
            exec(&r.body, &fields, line, i + 1, &mut vars, &mut out);
        }
    }
    let _ = total;
    for r in rules.iter().filter(|r| r.kind == 2) {
        exec(&r.body, &[], "", lines.len(), &mut vars, &mut out);
    }
    Out::ok(join_lines(&out))
}

fn awk_cond(c: &str, fields: &[&str], nr: usize) -> bool {
    for op in ["==", "!=", ">=", "<=", ">", "<", "~"] {
        if let Some((l, r)) = c.split_once(op) {
            let get = |t: &str| -> String {
                let t = t.trim();
                if let Some(n) = t.strip_prefix('$') {
                    let i = n.parse::<usize>().unwrap_or(0);
                    return String::from(if i == 0 { "" } else { fields.get(i - 1).copied().unwrap_or("") });
                }
                if t == "NR" {
                    return format!("{}", nr);
                }
                if t == "NF" {
                    return format!("{}", fields.len());
                }
                String::from(t.trim_matches('"'))
            };
            let (a, b) = (get(l), get(r));
            if op == "~" {
                return Regex::new(b.trim_matches('/'), false).map(|re| re.is_match(&a)).unwrap_or(false);
            }
            return match (a.parse::<f64>(), b.parse::<f64>()) {
                (Ok(x), Ok(y)) => match op {
                    "==" => x == y,
                    "!=" => x != y,
                    ">=" => x >= y,
                    "<=" => x <= y,
                    ">" => x > y,
                    _ => x < y,
                },
                _ => match op {
                    "==" => a == b,
                    "!=" => a != b,
                    ">" => a > b,
                    "<" => a < b,
                    ">=" => a >= b,
                    _ => a <= b,
                },
            };
        }
    }
    true
}

fn diff_lines(a: &[&str], b: &[&str]) -> String {
    let n = a.len().min(2000);
    let m = b.len().min(2000);
    // LCS table
    let mut t = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if a[i] == b[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j < m && (i >= n || t[i][j + 1] >= t[i + 1][j]) {
            out.push(format!("{}+ {}{}", GREEN, b[j], RESET));
            j += 1;
        } else {
            out.push(format!("{}- {}{}", RED, a[i], RESET));
            i += 1;
        }
    }
    join_lines(&out)
}

fn json_pretty(src: &str) -> Result<String, String> {
    let c: Vec<char> = src.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    let mut indent = 0usize;
    let mut in_str = false;
    let mut depth_stack: Vec<char> = Vec::new();
    let nl = |out: &mut String, indent: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(indent));
    };
    while i < c.len() {
        let ch = c[i];
        if in_str {
            out.push(ch);
            if ch == '\\' && i + 1 < c.len() {
                out.push(c[i + 1]);
                i += 1;
            } else if ch == '"' {
                in_str = false;
                out.push_str(RESET);
            }
            i += 1;
            continue;
        }
        match ch {
            '"' => {
                // key or value?
                let mut k = i + 1;
                while k < c.len() && !(c[k] == '"' && c[k - 1] != '\\') {
                    k += 1;
                }
                let mut j = k + 1;
                while j < c.len() && c[j].is_whitespace() {
                    j += 1;
                }
                let is_key = j < c.len() && c[j] == ':';
                out.push_str(if is_key { BLUE } else { GREEN });
                out.push('"');
                in_str = true;
            }
            '{' | '[' => {
                out.push(ch);
                depth_stack.push(ch);
                // empty container
                let mut j = i + 1;
                while j < c.len() && c[j].is_whitespace() {
                    j += 1;
                }
                if j < c.len() && (c[j] == '}' || c[j] == ']') {
                    out.push(c[j]);
                    depth_stack.pop();
                    i = j + 1;
                    continue;
                }
                indent += 1;
                nl(&mut out, indent);
            }
            '}' | ']' => {
                if depth_stack.pop().is_none() {
                    return Err(format!("'{}' inesperado en la posición {}", ch, i));
                }
                indent = indent.saturating_sub(1);
                nl(&mut out, indent);
                out.push(ch);
            }
            ',' => {
                out.push(',');
                nl(&mut out, indent);
            }
            ':' => out.push_str(": "),
            c2 if c2.is_whitespace() => {}
            _ => {
                let start = i;
                while i < c.len() && !matches!(c[i], ',' | '}' | ']' | ':') && !c[i].is_whitespace() {
                    i += 1;
                }
                let tok: String = c[start..i].iter().collect();
                let col = if tok == "true" || tok == "false" || tok == "null" { MAGENTA } else { YELLOW };
                out.push_str(col);
                out.push_str(&tok);
                out.push_str(RESET);
                continue;
            }
        }
        i += 1;
    }
    if !depth_stack.is_empty() {
        return Err(String::from("faltan llaves o corchetes de cierre"));
    }
    out.push('\n');
    Ok(out)
}

/// Tab completion: returns the completed input and a list of candidates when ambiguous.
pub fn complete(input: &str, cursor_chars: usize, cwd: &str, env: &ShellEnv) -> (String, usize, Vec<String>) {
    let chars: Vec<char> = input.chars().collect();
    let cur = cursor_chars.min(chars.len());
    let mut start = cur;
    while start > 0 && !matches!(chars[start - 1], ' ' | '|' | ';' | '&' | '>' | '<') {
        start -= 1;
    }
    let word: String = chars[start..cur].iter().collect();
    let before: String = chars[..start].iter().collect();
    let first_word = before.trim().is_empty() || before.trim_end().ends_with(['|', ';', '&']);
    let mut cands: Vec<String> = Vec::new();
    if first_word && !word.contains('/') {
        for (c, _) in COMMANDS {
            if c.starts_with(word.as_str()) {
                cands.push(String::from(*c));
            }
        }
        for c in crate::apps::terminal::BUILTINS {
            if c.starts_with(word.as_str()) && !cands.iter().any(|x| x == c) {
                cands.push(String::from(*c));
            }
        }
        for a in env.aliases.keys() {
            if a.starts_with(word.as_str()) && !cands.contains(a) {
                cands.push(a.clone());
            }
        }
        cands.sort();
        cands.dedup();
    } else {
        let expanded = if let Some(r) = word.strip_prefix('~') { format!("{}{}", env.vars.get("HOME").cloned().unwrap_or_default(), r) } else { word.clone() };
        let (dir, pre) = match expanded.rfind('/') {
            Some(p) => (String::from(&expanded[..p + 1]), String::from(&expanded[p + 1..])),
            None => (String::new(), expanded.clone()),
        };
        let abs = fs::normalize_path(cwd, if dir.is_empty() { "." } else { &dir });
        if let Ok(entries) = fs::list_dir(&abs) {
            for e in entries {
                if e.name.starts_with(pre.as_str()) && (pre.starts_with('.') || !e.name.starts_with('.')) {
                    let shown_dir = if word.starts_with('~') { format!("~{}", &dir[env.vars.get("HOME").map(|h| h.len()).unwrap_or(0)..]) } else { dir.clone() };
                    cands.push(format!("{}{}{}", shown_dir, e.name, if e.is_dir { "/" } else { "" }));
                }
            }
        }
        cands.sort();
    }
    if cands.is_empty() {
        return (String::from(input), cur, cands);
    }
    // longest common prefix
    let mut lcp: Vec<char> = cands[0].chars().collect();
    for c in &cands[1..] {
        let cc: Vec<char> = c.chars().collect();
        let n = lcp.iter().zip(cc.iter()).take_while(|(a, b)| a == b).count();
        lcp.truncate(n);
    }
    let mut repl: String = lcp.iter().collect();
    if cands.len() == 1 && !repl.ends_with('/') {
        repl.push(' ');
    }
    if repl.chars().count() < word.chars().count() {
        return (String::from(input), cur, cands);
    }
    let after: String = chars[cur..].iter().collect();
    let new_cursor = before.chars().count() + repl.chars().count();
    let out = format!("{}{}{}", before, repl, after);
    (out, new_cursor, if cands.len() > 1 { cands } else { Vec::new() })
}
