//! Fuzzy matching for names: connections in the switcher, tables and columns in completion,
//! statements in the history search. A subsequence match scored like fzf, with bonuses for
//! matches at identifier segments (after `.` and `_`), word starts and camelCase humps, for
//! consecutive runs and for the last dotted part (`table` in `schema.table`), and penalties for
//! gaps.

const MATCH: i32 = 16;
const GAP_START: i32 = -3;
const GAP_EXT: i32 = -1;
const BONUS_SEGMENT: i32 = 10;
const BONUS_WORD: i32 = 8;
const BONUS_CAMEL: i32 = 7;
const BONUS_CONSECUTIVE: i32 = 5;
/// For matches in the part after the last `.`: the table rather than its schema.
const BONUS_LAST_PART: i32 = 3;
/// Past this many DP cells the candidate is scored greedily instead (no indices are lost).
const MAX_CELLS: usize = 64 * 1024;
const NONE: i32 = i32::MIN / 2;

/// A compiled query with scratch buffers that are reused for every candidate.
pub struct Matcher {
    query: Vec<char>,
    case_sensitive: bool,
    chars: Vec<char>,
    bonus: Vec<i32>,
    table: Vec<i32>,
    /// Per cell: the boundary bonus a consecutive run started with, or -1 if reached via a gap.
    run: Vec<i32>,
}

/// Scores `candidate` against `query`, returning the matched char indices too.
#[cfg(test)]
pub fn score(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    Matcher::new(query).indices(candidate)
}

/// Where the first character of `s` that folds to `c` (a query character, folded) ends, as a
/// query without capitals compares text. In ASCII text, as SQL mostly is, an ASCII character is
/// found by a byte search for it and for its capital; other text is folded a character at a
/// time.
fn find_folded(s: &str, ascii: bool, c: char) -> Option<usize> {
    if ascii {
        if !c.is_ascii() {
            // Nothing in ASCII folds to it.
            return None;
        }
        let (lower, upper) = (c as u8, c.to_ascii_uppercase() as u8);
        let k = if lower == upper { memchr::memchr(lower, s.as_bytes()) } else { memchr::memchr2(lower, upper, s.as_bytes()) };
        return k.map(|k| k + 1);
    }
    s.char_indices().find(|&(_, x)| fold(x, false) == c).map(|(k, x)| k + x.len_utf8())
}

fn fold(c: char, case_sensitive: bool) -> char {
    if case_sensitive {
        c
    } else if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

fn bonus_for(prev: Option<char>, c: char) -> i32 {
    match prev {
        None | Some('.' | '_') => BONUS_SEGMENT,
        Some(p) if !p.is_alphanumeric() => {
            if c.is_alphanumeric() {
                BONUS_WORD
            } else {
                0
            }
        }
        Some(p) if (p.is_lowercase() && c.is_uppercase()) || (!p.is_ascii_digit() && c.is_ascii_digit()) => BONUS_CAMEL,
        _ => 0,
    }
}

impl Matcher {
    /// Smart case: the query is case-sensitive only if it contains an uppercase letter.
    pub fn new(query: &str) -> Matcher {
        let case_sensitive = query.chars().any(char::is_uppercase);
        let query = query.chars().filter(|c| !c.is_whitespace()).map(|c| fold(c, case_sensitive)).collect();
        Matcher { query, case_sensitive, chars: Vec::new(), bonus: Vec::new(), table: Vec::new(), run: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.query.is_empty()
    }

    /// Whether the query has a capital, and so compares characters as they are; one without
    /// compares a text as [`fold_text`] folds it.
    pub fn is_case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    /// Whether `parts`, read one after another, hold the query's characters in order, however
    /// far apart: what a match needs, without its score. A query without a capital folds the
    /// parts as it reads them, so a long text needs no folded copy. Each character is looked
    /// for from where the one before it was, with a byte search in ASCII text, so a text costs
    /// at most one fast pass: 64 MB of statements take a few milliseconds.
    pub fn in_order(&self, parts: &[&str]) -> bool {
        let (mut parts, mut at) = (parts.iter(), 0);
        let Some(mut part) = parts.next() else { return self.query.is_empty() };
        let mut ascii = self.case_sensitive || part.is_ascii();
        for &c in &self.query {
            loop {
                let rest = &part[at..];
                let end = if self.case_sensitive { rest.find(c).map(|k| k + c.len_utf8()) } else { find_folded(rest, ascii, c) };
                if let Some(end) = end {
                    at += end;
                    break;
                }
                let Some(next) = parts.next() else { return false };
                (part, at) = (next, 0);
                ascii = self.case_sensitive || part.is_ascii();
            }
        }
        true
    }

    /// Whether the query is made of the starts of words of `candidate`, one after another:
    /// "nt" and "new t" take "New tab", "ab" does not. Stricter than a match, for texts that
    /// are sentences: any few letters are somewhere in a sentence in order.
    pub fn by_starts(&self, candidate: &str) -> bool {
        let n = self.query.len();
        // Of the query's first `i` characters: whether they were taken somewhere before this
        // character, and whether the last of them was the character just before it.
        let mut taken = vec![false; n + 1];
        let mut ending = vec![false; n + 1];
        taken[0] = true;
        let mut in_word = false;
        for c in candidate.chars() {
            let starts = c.is_alphanumeric() && !in_word;
            in_word = c.is_alphanumeric();
            let c = fold(c, self.case_sensitive);
            for i in (1..=n).rev() {
                ending[i] = self.query[i - 1] == c && (ending[i - 1] || (starts && taken[i - 1]));
                taken[i] |= ending[i];
            }
        }
        taken[n]
    }

    /// Score only; allocation-free once the buffers have grown.
    pub fn score(&mut self, candidate: &str) -> Option<i32> {
        self.run(candidate, None)
    }

    pub fn indices(&mut self, candidate: &str) -> Option<(i32, Vec<usize>)> {
        let mut out = Vec::with_capacity(self.query.len());
        let s = self.run(candidate, Some(&mut out))?;
        Some((s, out))
    }

    fn run(&mut self, candidate: &str, indices: Option<&mut Vec<usize>>) -> Option<i32> {
        if self.query.is_empty() {
            return Some(0);
        }
        // Cheap rejection before filling any buffer.
        let mut q = self.query.iter();
        let mut want = q.next();
        for c in candidate.chars() {
            if want == Some(&fold(c, self.case_sensitive)) {
                want = q.next();
            }
        }
        if want.is_some() {
            return None;
        }

        self.chars.clear();
        self.chars.extend(candidate.chars());
        let n = self.chars.len();
        let trimmed = self.chars.iter().rposition(|&c| c != '.').map_or(0, |i| i + 1);
        let last_start = self.chars[..trimmed].iter().rposition(|&c| c == '.').map_or(0, |i| i + 1);
        self.bonus.clear();
        for j in 0..n {
            let prev = j.checked_sub(1).map(|p| self.chars[p]);
            let last = if j >= last_start && j < trimmed { BONUS_LAST_PART } else { 0 };
            self.bonus.push(bonus_for(prev, self.chars[j]) + last);
        }
        for c in &mut self.chars {
            *c = fold(*c, self.case_sensitive);
        }

        let m = self.query.len();
        if n * m > MAX_CELLS {
            return Some(self.greedy(indices));
        }
        self.table.clear();
        self.table.resize(n * m, NONE);
        self.run.clear();
        self.run.resize(n * m, -1);
        for i in 0..m {
            // Best "previous row match + gap penalty" seen so far, carried along the row.
            let mut gap = NONE;
            for j in 0..n {
                if i > 0 && j >= 2 {
                    gap = (gap + GAP_EXT).max(self.table[(i - 1) * n + j - 2] + GAP_START);
                }
                if self.chars[j] != self.query[i] {
                    continue;
                }
                let b = self.bonus[j];
                let (cell, run) = if i == 0 {
                    (MATCH + 2 * b, -1)
                } else {
                    let via_gap = gap + MATCH + b;
                    let prev = if j >= 1 { self.table[(i - 1) * n + j - 1] } else { NONE };
                    // A run keeps the bonus of the boundary it started on, like fzf.
                    let start = if j >= 1 { self.run[(i - 1) * n + j - 1].max(self.bonus[j - 1]) } else { 0 };
                    let via_run = prev + MATCH + b.max(start).max(BONUS_CONSECUTIVE);
                    if prev > NONE / 2 && via_run >= via_gap { (via_run, b.max(start)) } else { (via_gap, -1) }
                };
                self.table[i * n + j] = if cell < NONE / 2 { NONE } else { cell };
                self.run[i * n + j] = run;
            }
        }
        let row = &self.table[(m - 1) * n..];
        let (end, &best) = row.iter().enumerate().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(&a.0)))?;
        if best <= NONE / 2 {
            return None;
        }
        if let Some(out) = indices {
            self.backtrack(end, out);
        }
        Some(best)
    }

    /// Recovers the positions behind the best cell by re-deriving each transition.
    fn backtrack(&self, end: usize, out: &mut Vec<usize>) {
        let (n, m) = (self.chars.len(), self.query.len());
        out.resize(m, 0);
        let mut j = end;
        for i in (0..m).rev() {
            out[i] = j;
            if i == 0 {
                break;
            }
            if self.run[i * n + j] >= 0 {
                j -= 1;
                continue;
            }
            let cur = self.table[i * n + j];
            let b = self.bonus[j];
            let prev = |k: usize| self.table[(i - 1) * n + k];
            let gap_from = |k: usize| prev(k) + GAP_START + GAP_EXT * (j - k - 2) as i32 + MATCH + b;
            let found = (0..j.saturating_sub(1)).rev().find(|&k| prev(k) > NONE / 2 && gap_from(k) == cur);
            j = found.unwrap_or(0);
        }
    }

    /// Leftmost match for very long candidates.
    fn greedy(&self, indices: Option<&mut Vec<usize>>) -> i32 {
        let mut score = 0;
        let mut last: Option<usize> = None;
        let mut out = indices;
        let mut j = 0;
        for &q in &self.query {
            while self.chars[j] != q {
                j += 1;
            }
            score += MATCH + self.bonus[j];
            match last {
                Some(l) if l + 1 == j => score += BONUS_CONSECUTIVE,
                Some(l) => score += GAP_START + GAP_EXT * (j - l - 2) as i32,
                None => {}
            }
            if let Some(o) = out.as_deref_mut() {
                o.push(j);
            }
            last = Some(j);
            j += 1;
        }
        score
    }
}

/// Ranks `items` for `query` and returns the best `limit` as `(index, score)`, best first.
/// Ties go to the shorter candidate, then the earlier one: callers that list recent items first
/// get recency as the last tie-break for free.
pub fn rank<'a>(query: &str, items: impl IntoIterator<Item = &'a str>, limit: usize) -> Vec<(usize, i32)> {
    let mut m = Matcher::new(query);
    let mut out: Vec<(usize, i32, usize)> = Vec::new();
    for (i, cand) in items.into_iter().enumerate() {
        let Some(s) = m.score(cand) else { continue };
        out.push((i, s, cand.len()));
    }
    let cmp = |a: &(usize, i32, usize), b: &(usize, i32, usize)| b.1.cmp(&a.1).then(a.2.cmp(&b.2)).then(a.0.cmp(&b.0));
    if out.len() > limit && limit > 0 {
        out.select_nth_unstable_by(limit - 1, cmp);
    }
    out.truncate(limit);
    out.sort_unstable_by(cmp);
    out.into_iter().map(|(i, s, _)| (i, s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best<'a>(query: &str, cands: &[&'a str]) -> Vec<&'a str> {
        rank(query, cands.iter().copied(), cands.len()).into_iter().map(|(i, _)| cands[i]).collect()
    }

    #[test]
    fn subsequence_required() {
        assert!(score("abc", "a.b_c").is_some());
        assert!(score("abd", "a.b.c").is_none());
        assert_eq!(score("", "x"), Some((0, vec![])));
    }

    /// A query without capitals matches text as the matcher folds it, ASCII or not, the
    /// characters in order across the parts; a query with a capital compares text as it is.
    #[test]
    fn in_order_over_parts() {
        let m = Matcher::new("needle crm");
        assert!(m.in_order(&["SELECT a FROM Needle", "CRM"]));
        assert!(m.in_order(&["SELECT a FROM NEEDLE c", "Rm"]));
        assert!(m.in_order(&["needle c", "rm"]));
        assert!(m.in_order(&["SELECT 'Ärger' FROM NeEdLe", "Crm"]), "non-ASCII text folds too");
        assert!(!m.in_order(&["crm needle"]), "out of order");
        assert!(!m.in_order(&["needle"]));
        assert!(Matcher::new("ärger").in_order(&["SELECT ÄRGER"]));
        assert!(!Matcher::new("ärger").in_order(&["SELECT ARGER"]), "nothing in ASCII folds to ä");
        assert!(Matcher::new("_x").in_order(&["a_X"]));
        let m = Matcher::new("FROM n");
        assert!(m.in_order(&["SELECT FROM needle"]) && !m.in_order(&["select from needle"]));
        assert!(Matcher::new("").in_order(&[]) && !Matcher::new("x").in_order(&[]));
    }

    /// By the starts of words: the query's letters begin words one after another, or go on in the
    /// word they are in.
    #[test]
    fn by_the_starts_of_words() {
        let takes = |q: &str, text: &str| Matcher::new(q).by_starts(text);
        for q in ["n", "new", "nt", "newt", "new t", "tab", "neta"] {
            assert!(takes(q, "New tab"), "{q}");
        }
        for q in ["ew", "ab", "nb", "tn", "tabs", "nw"] {
            assert!(!takes(q, "New tab"), "{q}");
        }
        assert!(takes("sub", "a sub-tab's subject"), "after any sign, and again after a word that only begins so");
        assert!(takes("äp", "Ärger packen") && takes("", "x"));
    }

    #[test]
    fn indices_point_at_chars() {
        let (_, idx) = score("ord", "dbo.Ärger_orders").unwrap();
        assert_eq!(idx, vec![10, 11, 12]);
        let (_, idx) = score("ci", "sales.customer_id").unwrap();
        assert_eq!(idx, vec![6, 15]);
    }

    #[test]
    fn smart_case() {
        assert!(score("orders", "dbo.Orders").is_some());
        assert!(score("Orders", "dbo.orders").is_none());
        assert!(score("Orders", "dbo.Orders").is_some());
    }

    /// Segments after `.` and `_` count as starts, and the table beats its schema.
    #[test]
    fn prefers_segments_and_the_last_part() {
        let r = best("ord", &["ordering.audit_log", "sales.orders"]);
        assert_eq!(r[0], "sales.orders");
        let r = best("oi", &["sales.notification", "sales.order_items"]);
        assert_eq!(r[0], "sales.order_items");
        let r = best("ci", &["sales.specific", "sales.customer_id"]);
        assert_eq!(r[0], "sales.customer_id");
        let r = best("erp", &["shop-pg temp", "ACME ERP prod"]);
        assert_eq!(r[0], "ACME ERP prod");
    }

    #[test]
    fn prefers_consecutive_and_short() {
        let r = best("user", &["u.s.e.r", "app.users"]);
        assert_eq!(r[0], "app.users");
        let r = best("orders", &["dbo.orders_archive_2019", "dbo.orders"]);
        assert_eq!(r[0], "dbo.orders");
    }

    /// Equal scores keep the order given, which callers use for recency.
    #[test]
    fn ties_keep_the_given_order() {
        let r = rank("prod", ["b prod", "a prod"], 2);
        assert_eq!(r.iter().map(|r| r.0).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn long_candidates_fall_back_to_greedy() {
        let long = format!("{}.needle", "x".repeat(10_000));
        let (_, idx) = score("needle", &long).unwrap();
        assert_eq!(idx.len(), 6);
        assert_eq!(idx[0], 10_001);
    }

    #[test]
    fn rank_limits() {
        let cands: Vec<String> = (0..1000).map(|i| format!("schema{i}.table_{i}")).collect();
        let r = rank("tab9", cands.iter().map(String::as_str), 10);
        assert_eq!(r.len(), 10);
        assert!(r.windows(2).all(|w| w[0].1 >= w[1].1));

        let names: Vec<String> = (0..1000).map(|i| format!("client_{i}.sales_orders_{i}.customer_shipping_address_{i}")).collect();
        let start = std::time::Instant::now();
        for q in ["c", "cl", "cli", "clis", "clisor", "clisorcus"] {
            rank(q, names.iter().map(String::as_str), 50);
        }
        // Wall time with plenty of room for a busy machine: this guards against a blow-up,
        // not a few percent.
        let took = start.elapsed();
        let budget = std::time::Duration::from_millis(if cfg!(debug_assertions) { 1500 } else { 200 });
        assert!(took < budget, "6 keystrokes took {took:?}");
    }
}
