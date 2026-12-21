//! `exec` with `interruptible: true`: insert a call to `__mcp_tick()` at the
//! top of every loop body, so a long loop yields now and then. That keeps
//! Studio responsive and lets a timed-out call be cancelled, even when the
//! user's code never yields by itself.
//!
//! A small Luau lexer skips strings (all kinds, interpolated included) and
//! comments; `while`/`for` headers are matched to their `do`, `repeat` gets the
//! call right after it. Plain `do ... end` blocks are left alone.

fn ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Length of a long bracket opener `[==[` at i, returning its level.
fn long_open(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if b.get(i) != Some(&b'[') {
        return None;
    }
    let mut j = i + 1;
    while b.get(j) == Some(&b'=') {
        j += 1;
    }
    (b.get(j) == Some(&b'[')).then(|| (j - i - 1, j + 1 - i))
}

fn skip_long(b: &[u8], mut i: usize, level: usize) -> usize {
    let close: Vec<u8> = std::iter::once(b']').chain(std::iter::repeat(b'=').take(level)).chain(std::iter::once(b']')).collect();
    while i < b.len() {
        if b[i..].starts_with(&close) {
            return i + close.len();
        }
        i += 1;
    }
    b.len()
}

fn skip_quoted(b: &[u8], mut i: usize, q: u8) -> usize {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            c if c == q => return i + 1,
            b'\n' if q != b'`' => return i + 1, // unfinished string: stop at the line end
            _ => i += 1,
        }
    }
    b.len()
}

pub fn instrument(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len() + 64);
    let mut last = 0;
    let mut pending_headers = 0usize; // `while`/`for` seen, their `do` not yet
    let mut i = 0;
    let mut prev_dot = false; // `a.while` is not a keyword
    while i < b.len() {
        let c = b[i];
        if c == b'-' && b.get(i + 1) == Some(&b'-') {
            if let Some((lvl, open)) = long_open(b, i + 2) {
                i = skip_long(b, i + 2 + open, lvl);
            } else {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            continue;
        }
        if c == b'"' || c == b'\'' || c == b'`' {
            i = skip_quoted(b, i, c);
            prev_dot = false;
            continue;
        }
        if let Some((lvl, open)) = long_open(b, i) {
            i = skip_long(b, i + open, lvl);
            continue;
        }
        if ident_char(c) && (i == 0 || !ident_char(b[i - 1])) {
            let start = i;
            while i < b.len() && ident_char(b[i]) {
                i += 1;
            }
            let word = &src[start..i];
            if !prev_dot && !c.is_ascii_digit() {
                match word {
                    "while" | "for" => pending_headers += 1,
                    "do" if pending_headers > 0 => {
                        pending_headers -= 1;
                        out.push_str(&src[last..i]);
                        out.push_str(" __mcp_tick();");
                        last = i;
                    }
                    "repeat" => {
                        out.push_str(&src[last..i]);
                        out.push_str(" __mcp_tick();");
                        last = i;
                    }
                    _ => {}
                }
            }
            prev_dot = false;
            continue;
        }
        if !c.is_ascii_whitespace() {
            prev_dot = c == b'.' || c == b':';
        }
        i += 1;
    }
    out.push_str(&src[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::instrument;

    #[test]
    fn loops_get_ticks() {
        assert_eq!(instrument("while true do x() end"), "while true do __mcp_tick(); x() end");
        assert_eq!(instrument("for i = 1, 10 do end"), "for i = 1, 10 do __mcp_tick(); end");
        assert_eq!(instrument("repeat x() until y"), "repeat __mcp_tick(); x() until y");
        assert_eq!(instrument("do local a = 1 end"), "do local a = 1 end");
        assert_eq!(instrument("for _, v in pairs(t) do for k in v do end end"),
            "for _, v in pairs(t) do __mcp_tick(); for k in v do __mcp_tick(); end end");
    }

    #[test]
    fn strings_and_comments_are_left_alone() {
        let s = "print('while x do') -- for i do\n--[[ while ]] local t = [[for do]] print(`while {a} do`)";
        assert_eq!(instrument(s), s);
        assert_eq!(instrument("t.while_ = 1 obj.do_ = 2"), "t.while_ = 1 obj.do_ = 2");
    }
}
