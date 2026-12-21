//! Lua 5.1 / Luau string patterns, ported from lstrlib.c, so headless `grep`
//! matches exactly what `string.find` does in Studio. Byte-based, like Lua.

const ESC: u8 = b'%';
const MAX_CAPTURES: usize = 32;
const MAX_DEPTH: usize = 200;
const CAP_UNFINISHED: isize = -1;
const CAP_POSITION: isize = -2;

struct M<'a> {
    src: &'a [u8],
    pat: &'a [u8],
    level: usize,
    cap: [(usize, isize); MAX_CAPTURES],
    depth: usize,
}

type R<T> = Result<T, String>;

fn class_match(c: u8, cl: u8) -> bool {
    let res = match cl.to_ascii_lowercase() {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        b's' => c.is_ascii_whitespace() || c == 0x0b,
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        _ => return cl == c,
    };
    if cl.is_ascii_uppercase() { !res } else { res }
}

impl<'a> M<'a> {
    fn p(&self, i: usize) -> u8 {
        self.pat.get(i).copied().unwrap_or(0)
    }

    fn class_end(&self, mut p: usize) -> R<usize> {
        let c = self.p(p);
        p += 1;
        if c == ESC {
            if p >= self.pat.len() {
                return Err("malformed pattern (ends with '%')".into());
            }
            return Ok(p + 1);
        }
        if c == b'[' {
            if self.p(p) == b'^' {
                p += 1;
            }
            loop {
                if p >= self.pat.len() {
                    return Err("malformed pattern (missing ']')".into());
                }
                let cc = self.pat[p];
                p += 1;
                if cc == ESC && p < self.pat.len() {
                    p += 1;
                }
                if self.p(p) == b']' {
                    break;
                }
            }
            return Ok(p + 1);
        }
        Ok(p)
    }

    /// p at '[', ec at the closing ']'
    fn bracket(&self, c: u8, mut p: usize, ec: usize) -> bool {
        let mut sig = true;
        if self.p(p + 1) == b'^' {
            sig = false;
            p += 1;
        }
        p += 1;
        while p < ec {
            if self.pat[p] == ESC {
                p += 1;
                if class_match(c, self.p(p)) {
                    return sig;
                }
            } else if self.p(p + 1) == b'-' && p + 2 < ec {
                if self.pat[p] <= c && c <= self.pat[p + 2] {
                    return sig;
                }
                p += 2;
            } else if self.pat[p] == c {
                return sig;
            }
            p += 1;
        }
        !sig
    }

    fn single(&self, s: usize, p: usize, ep: usize) -> bool {
        if s >= self.src.len() {
            return false;
        }
        let c = self.src[s];
        match self.pat[p] {
            b'.' => true,
            ESC => class_match(c, self.p(p + 1)),
            b'[' => self.bracket(c, p, ep - 1),
            pc => pc == c,
        }
    }

    fn do_match(&mut self, s: usize, p: usize) -> R<Option<usize>> {
        if self.depth == 0 {
            return Err("pattern too complex".into());
        }
        self.depth -= 1;
        let r = self.match_inner(s, p);
        self.depth += 1;
        r
    }

    fn match_inner(&mut self, mut s: usize, mut p: usize) -> R<Option<usize>> {
        loop {
            if p >= self.pat.len() {
                return Ok(Some(s));
            }
            match self.pat[p] {
                b'(' => {
                    return if self.p(p + 1) == b')' {
                        self.start_capture(s, p + 2, CAP_POSITION)
                    } else {
                        self.start_capture(s, p + 1, CAP_UNFINISHED)
                    };
                }
                b')' => return self.end_capture(s, p + 1),
                b'$' if p + 1 == self.pat.len() => {
                    return Ok(if s == self.src.len() { Some(s) } else { None });
                }
                ESC if self.p(p + 1) == b'b' => {
                    match self.balance(s, p + 2)? {
                        Some(ns) => {
                            s = ns;
                            p += 4;
                            continue;
                        }
                        None => return Ok(None),
                    }
                }
                ESC if self.p(p + 1) == b'f' => {
                    p += 2;
                    if self.p(p) != b'[' {
                        return Err("missing '[' after '%f' in pattern".into());
                    }
                    let ep = self.class_end(p)?;
                    let prev = if s == 0 { 0 } else { self.src[s - 1] };
                    let cur = self.src.get(s).copied().unwrap_or(0);
                    if !self.bracket(prev, p, ep - 1) && self.bracket(cur, p, ep - 1) {
                        p = ep;
                        continue;
                    }
                    return Ok(None);
                }
                ESC if self.p(p + 1).is_ascii_digit() => {
                    match self.match_capture(s, self.p(p + 1))? {
                        Some(ns) => {
                            s = ns;
                            p += 2;
                            continue;
                        }
                        None => return Ok(None),
                    }
                }
                _ => {
                    let ep = self.class_end(p)?;
                    let epc = self.p(ep);
                    if !self.single(s, p, ep) {
                        if epc == b'*' || epc == b'?' || epc == b'-' {
                            p = ep + 1;
                            continue;
                        }
                        return Ok(None);
                    }
                    match epc {
                        b'?' => {
                            if let Some(r) = self.do_match(s + 1, ep + 1)? {
                                return Ok(Some(r));
                            }
                            p = ep + 1;
                            continue;
                        }
                        b'+' => return self.max_expand(s + 1, p, ep),
                        b'*' => return self.max_expand(s, p, ep),
                        b'-' => return self.min_expand(s, p, ep),
                        _ => {
                            s += 1;
                            p = ep;
                            continue;
                        }
                    }
                }
            }
        }
    }

    fn max_expand(&mut self, s: usize, p: usize, ep: usize) -> R<Option<usize>> {
        let mut i = 0;
        while self.single(s + i, p, ep) {
            i += 1;
        }
        loop {
            if let Some(r) = self.do_match(s + i, ep + 1)? {
                return Ok(Some(r));
            }
            if i == 0 {
                return Ok(None);
            }
            i -= 1;
        }
    }

    fn min_expand(&mut self, mut s: usize, p: usize, ep: usize) -> R<Option<usize>> {
        loop {
            if let Some(r) = self.do_match(s, ep + 1)? {
                return Ok(Some(r));
            }
            if self.single(s, p, ep) {
                s += 1;
            } else {
                return Ok(None);
            }
        }
    }

    fn start_capture(&mut self, s: usize, p: usize, what: isize) -> R<Option<usize>> {
        if self.level >= MAX_CAPTURES {
            return Err("too many captures".into());
        }
        self.cap[self.level] = (s, what);
        self.level += 1;
        let r = self.do_match(s, p)?;
        if r.is_none() {
            self.level -= 1;
        }
        Ok(r)
    }

    fn end_capture(&mut self, s: usize, p: usize) -> R<Option<usize>> {
        let l = (0..self.level)
            .rev()
            .find(|i| self.cap[*i].1 == CAP_UNFINISHED)
            .ok_or("invalid pattern capture")?;
        self.cap[l].1 = (s - self.cap[l].0) as isize;
        let r = self.do_match(s, p)?;
        if r.is_none() {
            self.cap[l].1 = CAP_UNFINISHED;
        }
        Ok(r)
    }

    fn match_capture(&self, s: usize, d: u8) -> R<Option<usize>> {
        let l = (d - b'1') as usize;
        if d < b'1' || l >= self.level || self.cap[l].1 == CAP_UNFINISHED {
            return Err(format!("invalid capture index %{}", d as char));
        }
        let (init, len) = self.cap[l];
        let len = len.max(0) as usize;
        if self.src.len() - s >= len && self.src[init..init + len] == self.src[s..s + len] {
            Ok(Some(s + len))
        } else {
            Ok(None)
        }
    }

    fn balance(&self, s: usize, p: usize) -> R<Option<usize>> {
        if p + 1 >= self.pat.len() {
            return Err("missing arguments to '%b'".into());
        }
        if s >= self.src.len() || self.src[s] != self.pat[p] {
            return Ok(None);
        }
        let (b, e) = (self.pat[p], self.pat[p + 1]);
        let mut cont = 1;
        let mut i = s + 1;
        while i < self.src.len() {
            let c = self.src[i];
            if c == e {
                cont -= 1;
                if cont == 0 {
                    return Ok(Some(i + 1));
                }
            } else if c == b {
                cont += 1;
            }
            i += 1;
        }
        Ok(None)
    }
}

/// `string.find(s, pat)`: byte range of the first match.
pub fn find(s: &str, pat: &str) -> R<Option<(usize, usize)>> {
    let (src, mut pb) = (s.as_bytes(), pat.as_bytes());
    let anchor = pb.first() == Some(&b'^');
    if anchor {
        pb = &pb[1..];
    }
    let mut m = M { src, pat: pb, level: 0, cap: [(0, 0); MAX_CAPTURES], depth: MAX_DEPTH };
    let mut s1 = 0;
    loop {
        m.level = 0;
        if let Some(e) = m.do_match(s1, 0)? {
            return Ok(Some((s1, e)));
        }
        s1 += 1;
        if anchor || s1 > src.len() {
            return Ok(None);
        }
    }
}

/// Lower-case a pattern for case-insensitive search without breaking `%A`-style classes.
pub fn lower_pattern(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let mut esc = false;
    for c in p.chars() {
        if esc {
            out.push(c);
            esc = false;
        } else if c == '%' {
            out.push(c);
            esc = true;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::find;

    fn f(s: &str, p: &str) -> Option<(usize, usize)> {
        find(s, p).unwrap()
    }

    #[test]
    fn like_lua() {
        assert_eq!(f("hello world", "o w"), Some((4, 7)));
        assert_eq!(f("local DAMAGE = 25", "%u+"), Some((6, 12)));
        assert_eq!(f("x = 10.5", "%d+%.%d+"), Some((4, 8)));
        assert_eq!(f("abc", "^b"), None);
        assert_eq!(f("abc", "c$"), Some((2, 3)));
        assert_eq!(f("f(a(b)c)d", "%b()"), Some((1, 8)));
        assert_eq!(f("THE (quick) fox", "%f[%a]%a+"), Some((0, 3)));
        assert_eq!(f("key = value", "(%w+)%s*=%s*(%w+)"), Some((0, 11)));
        assert_eq!(f("abab", "(ab)%1"), Some((0, 4)));
        assert_eq!(f("aaab", "a-b"), Some((0, 4)));
        assert_eq!(f("[x]", "[]]"), Some((2, 3)));
        assert_eq!(f("a-b", "[%-]"), Some((1, 2)));
        assert_eq!(f("word", "[^%s]+"), Some((0, 4)));
        assert_eq!(f("", "a*"), Some((0, 0)));
        assert!(find("x", "[a").is_err());
        assert!(find("x", "%").is_err());
    }
}
