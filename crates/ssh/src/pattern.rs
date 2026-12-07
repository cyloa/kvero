//! OpenSSH host patterns: `*` and `?` wildcards, `!` negation. ssh_config's `Host` lines
//! compare them exactly, as `ssh` does; known_hosts compares them without regard to case.
//! `Include` paths are globs as glob(3) reads them ([`glob`]), sets among them.

/// Whether two characters are the same, ignoring case when `fold_case` is set.
fn same(a: char, b: char, fold_case: bool) -> bool {
    a == b || (fold_case && a.to_lowercase().eq(b.to_lowercase()))
}

/// Whether `text` matches the wildcard `pattern` (`*` any run, `?` any one character),
/// character for character.
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    wildcard_case(pattern, text, false)
}

/// Like [`wildcard`]; with `fold_case` letters match whatever their case.
fn wildcard_case(pattern: &str, text: &str, fold_case: bool) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    // Where the last `*` was and which text position it is currently taken to cover up to.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] != '*' && (p[pi] == '?' || same(p[pi], t[ti], fold_case)) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Whether `host` matches a list of patterns as OpenSSH reads them in `Host` lines and
/// known_hosts: a negated pattern that matches rules the host out, else any positive match
/// rules it in. `fold_case` is for known_hosts, whose names `ssh` compares in lower case;
/// `Host` lines match the name as typed.
pub(crate) fn match_list<'a>(patterns: impl IntoIterator<Item = &'a str>, host: &str, fold_case: bool) -> bool {
    let mut matched = false;
    for p in patterns {
        if let Some(neg) = p.strip_prefix('!') {
            if wildcard_case(neg, host, fold_case) {
                return false;
            }
        } else if wildcard_case(p, host, fold_case) {
            matched = true;
        }
    }
    matched
}

pub(crate) fn has_wildcard(s: &str) -> bool {
    s.contains(['*', '?', '!'])
}

/// Whether one component of an `Include` path needs the folder read: it has a glob(3)
/// wildcard, a `[` set or a `\` escape.
pub(crate) fn has_glob_magic(component: &str) -> bool {
    component.contains(['*', '?', '[', '\\'])
}

/// Whether the file name `name` matches one path component `pattern` of an `Include`, as
/// glob(3) matches it, which `ssh` uses there: `*`, `?`, sets (`[ab]`, `[a-z]`, `[!a]`, and
/// `[^a]` as glibc reads it; a `]` right after the opening `[` or `!` is a member) and `\`
/// before a character for the character itself. A `[` without its `]` stands for itself. A
/// name that starts with `.` is matched only when the pattern starts with a `.` too, so `*`
/// leaves dot files out, as glob(3) does. `Host` patterns know no sets ([`wildcard`]).
pub(crate) fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = name.chars().collect();
    if t.first() == Some(&'.') && !(p.first() == Some(&'.') || p.starts_with(&['\\', '.'])) {
        return false;
    }
    let (mut pi, mut ti) = (0, 0);
    // Where the last `*` was and which name position it is currently taken to cover up to.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if p.get(pi) == Some(&'*') {
            star = Some((pi, ti));
            pi += 1;
            continue;
        }
        if let Some(next) = glob_one(&p, pi, t[ti]) {
            pi = next;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Where the pattern goes on when its one-character part at `at` (not a `*`) matches `c`;
/// `None` when it does not match or the pattern has ended.
fn glob_one(p: &[char], at: usize, c: char) -> Option<usize> {
    match *p.get(at)? {
        '?' => Some(at + 1),
        '\\' if at + 1 < p.len() => (p[at + 1] == c).then_some(at + 2),
        '[' => match glob_set(p, at, c) {
            Some((true, next)) => Some(next),
            Some((false, _)) => None,
            None => (c == '[').then_some(at + 1),
        },
        other => (other == c).then_some(at + 1),
    }
}

/// The set that opens at `p[at]` (a `[`): whether `c` is in it, and where the pattern goes
/// on after its `]`. `None` when the set has no `]`.
fn glob_set(p: &[char], at: usize, c: char) -> Option<(bool, usize)> {
    let mut i = at + 1;
    let negate = matches!(p.get(i), Some('!' | '^'));
    if negate {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    loop {
        let mut lo = *p.get(i)?;
        if lo == ']' && !first {
            return Some((found != negate, i + 1));
        }
        first = false;
        if lo == '\\' {
            i += 1;
            lo = *p.get(i)?;
        }
        i += 1;
        // A range, unless the `-` is the last member before the `]`.
        if p.get(i) == Some(&'-') && p.get(i + 1).is_some_and(|&n| n != ']') {
            let mut hi = p[i + 1];
            i += 2;
            if hi == '\\' {
                hi = *p.get(i)?;
                i += 1;
            }
            found |= lo <= c && c <= hi;
        } else {
            found |= lo == c;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(wildcard("*", "anything"));
        assert!(wildcard("*.example.com", "db.example.com"));
        assert!(!wildcard("*.example.com", "example.com"));
        assert!(wildcard("db?", "db1"));
        assert!(!wildcard("db?", "db12"));
        assert!(wildcard("a*b*c", "aXXbYYc"));
        assert!(!wildcard("a*b*c", "aXXbYY"));
        assert!(wildcard("10.0.*.1", "10.0.4.1"));
    }

    #[test]
    fn negation_wins() {
        assert!(match_list(["*.acme", "!bastion.acme"], "db.acme", false));
        assert!(!match_list(["*.acme", "!bastion.acme"], "bastion.acme", false));
        assert!(!match_list(["!x"], "y", false));
    }

    /// `Host DB` does not match `db`, nor `Host *.Example.com` `db.example.com`, as `ssh -G`
    /// shows; known_hosts patterns match whatever the case.
    #[test]
    fn host_patterns_are_case_sensitive_known_hosts_are_not() {
        assert!(!match_list(["DB"], "db", false));
        assert!(!match_list(["db"], "DB", false));
        assert!(match_list(["DB"], "DB", false));
        assert!(!wildcard("*.Example.com", "db.example.com"));
        assert!(match_list(["*", "!DB"], "db", false));
        assert!(match_list(["DB"], "db", true));
        assert!(match_list(["*.Example.com"], "db.example.com", true));
        assert!(!match_list(["*", "!DB.acme"], "db.acme", true));
    }

    /// `Host` patterns know no sets: `[ab]` stands for itself, as in `ssh`'s `match_pattern`.
    #[test]
    fn host_patterns_have_no_sets() {
        assert!(wildcard("db[1]", "db[1]"));
        assert!(!wildcard("db[12]", "db1"));
    }

    /// B98: `Include` components as glob(3) reads them: sets, ranges, negation, a leading
    /// `]` as a member, escapes, a `[` without its `]`, and dot files only for a pattern
    /// that starts with `.`.
    #[test]
    fn include_globs_as_glob_reads_them() {
        assert!(glob("set-[ab]", "set-b"));
        assert!(!glob("set-[ab]", "set-c"));
        assert!(glob("[a-c]x", "bx"));
        assert!(!glob("[a-c]x", "dx"));
        assert!(glob("[!a]x", "bx") && glob("[^a]x", "bx"));
        assert!(!glob("[!a]x", "ax"));
        assert!(glob("[]a]", "]") && glob("[!]]", "a") && !glob("[!]]", "]"));
        assert!(glob("[a-]", "-") && glob("x[*]", "x*") && !glob("x[*]", "xy"));
        assert!(glob("x\\*", "x*") && !glob("x\\*", "xy"));
        assert!(glob("a[b", "a[b") && !glob("a[b", "ab"));
        assert!(glob("*.conf", "a.conf") && glob("a*b*c", "aXbYc") && !glob("a*b*c", "aXbY"));
        assert!(!glob("*", ".hidden") && !glob("?hidden", ".hidden") && !glob("[.]hidden", ".hidden"));
        assert!(glob(".*", ".hidden") && glob(".h*", ".hidden") && glob("\\.h*", ".hidden"));
        assert!(glob("*", "a.b") && glob("a*", "a.b"));
    }
}
