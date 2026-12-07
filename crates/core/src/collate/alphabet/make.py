#!/usr/bin/env python3
"""Writes uca.rs, uca400.rs, uca520.rs, windows.rs and general.rs, the letter orders of Local's
text rules, and marks.rs, the order of the accents, from letters.tsv, expansions.tsv and
marks.tsv.

letters.tsv holds each letter's rank under each server collation, expansions.tsv the pair of
letters each collation takes some letters for, marks.tsv the order of the accents (make.sh asks
the servers). A table lists the
letters that are not where their code point puts them once Local has folded them, each with the
letter it sorts after (or with) and its place among the letters there:

- The letters considered are those Local's text rules leave as they are when they set case and
  accents aside: lower case or caseless, without a canonical decomposition (Local strips the
  accents of those), and not one of the Latin letters Local reads as its basic letter (`ø`,
  `ł`, `ð`, `ı`, `ſ`, ...). For Unicode's algorithm, also not one with a compatibility
  decomposition or a Hebrew final letter: Local reads those as their letters there.
- The server's order of these letters at its first level (the `_ai_ci` collation: equal ranks
  are one letter there) is split into anchors, which keep their code point, and the rest. The
  anchors are the increasing run of code points of the most weight, where the basic alphabets
  weigh most, so `a` to `z`, `α` to `ω`, `а` to `я` and the rest of each script's alphabet stay
  as they are and the other letters are placed among them.
- Each other letter gets the anchor before it, and 0 when the server takes it for that letter,
  else its place among the letters between that anchor and the next (1, 2, ...).

A second table lists the letters the server takes for two letters at its first level (`æ` is
`ae`, SQL Server's `þ` is `th`), which have no place of their own in the first: each with its
two letters; the two the accent-sensitive collation of the family takes it for, if it does (SQL
Server's `ǆ` is `dž` there and its `æ` still `ae`; Unicode's `æ` is no `ae` with any accents and
sorts after them); and whether the case-sensitive collation still tells it from those (`ȸ` from
`db`). The letters considered are those of the first table, and `ß`, which Local reads as `ss`
itself but whose accents and case the table tells.

marks.rs lists the accents (the combining marks Local takes for accents) with their weight in the
order of each family's accent-sensitive collation (marks.tsv: the rank of `a` with the mark, less
that of `a` alone, so 0 where the collation ignores the mark): `é` before `è` on both servers,
where by code point the grave accent comes first.
"""

import os
import sys
import unicodedata

HERE = os.path.dirname(os.path.abspath(__file__))

# `LATIN_EXTENDED_A` of collate.rs: the letters of U+0100 to U+017F Local reads as a basic
# letter, `-` where it keeps the letter.
EXT_A = "AaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIi--JjKk-LlLlLlLlLlNnNnNn---OoOoOo--RrRrRrSsSsSsSsTtTt--UuUuUuUuUuUuWwYyYZzZzZzs"
HEBREW_FINALS = (0x5DA, 0x5DD, 0x5DF, 0x5E3, 0x5E5)
# `is_arabic_with_hamza` of collate.rs: Arabic's letters with hamza or madda, which Local keeps
# whole although they decompose.
ARABIC_WITH_HAMZA = (0x622, 0x623, 0x624, 0x625, 0x626, 0x6C0, 0x6C2, 0x6D3)

# The basic alphabets, and how much keeping each of their letters in place weighs: ASCII's
# always win.
BASIC = [(0x61, 0x7A, 10000), (0x3B1, 0x3C9, 100), (0x430, 0x44F, 100), (0x561, 0x586, 100), (0x5D0, 0x5EA, 100), (0x621, 0x64A, 100), (0x10D0, 0x10F0, 100)]

# (file, collation whose first level it copies, the accent- and the case-sensitive collation of
# its family, whether Local reads compatibility forms there)
TABLES = [
    ("uca.rs", "utf8mb4_0900_ai_ci", "utf8mb4_0900_as_ci", "utf8mb4_0900_as_cs", True, "MySQL 8.4's utf8mb4_0900_ai_ci, Unicode's collation algorithm"),
    ("windows.rs", "Latin1_General_100_CI_AI", "Latin1_General_100_CI_AS", "Latin1_General_100_CS_AS", False, "SQL Server 2022's Latin1_General_100_CI_AI"),
    ("general.rs", "utf8mb4_general_ci", None, None, False, "MySQL 8.4's utf8mb4_general_ci"),
    # The older versions of the algorithm, which have no collation that keeps accents apart.
    ("uca400.rs", "utf8mb4_unicode_ci", None, None, True, "MySQL 8.4's utf8mb4_unicode_ci, Unicode's collation algorithm 4.0.0"),
    ("uca520.rs", "utf8mb4_unicode_520_ci", None, None, True, "MySQL 8.4's utf8mb4_unicode_520_ci, Unicode's collation algorithm 5.2.0"),
]

# (the name in marks.rs, the accent-sensitive collation whose order of the accents it copies)
MARK_TABLES = [("UCA", "utf8mb4_0900_as_ci"), ("WINDOWS", "Latin1_General_100_CI_AS")]


def kept(cp, compatible):
    """Whether Local's text rules leave the letter `cp` as it is once case and accents are set aside."""
    ch = chr(cp)
    decomposition = unicodedata.decomposition(ch)
    if ch.lower() != ch or (decomposition and not decomposition.startswith("<") and cp not in ARABIC_WITH_HAMZA):
        return False
    if compatible and (decomposition.startswith("<") or cp in HEBREW_FINALS):
        return False
    if ch in "ðøßς" or (0x100 <= cp <= 0x17F and EXT_A[cp - 0x100] != "-"):
        return False
    return True


def read(name, value):
    """{collation: {code point: its cell, read by `value`}} of the file `name`."""
    lines = open(os.path.join(HERE, name), encoding="utf-8").read().split("\n")
    header = lines[0].split("\t")
    rows = [line.split("\t") for line in lines[1:] if line]
    return {name: {int(row[0]): value(row[i]) for row in rows} for i, name in enumerate(header) if i > 0}


def pair(cell):
    """The two letters of an expansions.tsv cell (`97+101`), or None for `-`."""
    return None if cell == "-" else tuple(int(cp) for cp in cell.split("+"))


def letter(cp):
    """The letter Local reads `cp` as once it sets accents aside, for the letters of a pair: the
    first of its canonical decomposition (`ǯ` is `ʒ`)."""
    return ord(unicodedata.normalize("NFD", chr(cp))[0])


def expansions(pairs, accent_pairs, case_pairs, compatible, ranks):
    """{letter: (its two letters, the two it is once accents count or None, whether case tells
    it from those)} of the letters Local keeps that a collation takes for two. Left out is one
    the server sorts after a letter that sorts after its first (SQL Server's `ٵ` is `اٴ` but
    sorts after `آ`): it is not compared as those two there."""
    out = {}
    taken = {cp for cp, two in pairs.items() if two is not None}
    for cp, two in pairs.items():
        if two is None or not (kept(cp, compatible) or cp == 0xDF):
            continue
        letters = tuple(letter(c) for c in two)
        assert all(kept(c, compatible) for c in letters), f"{chr(cp)}: {letters}"
        first, own = ranks[letters[0]], ranks[cp]
        if any(first < rank < own for c, rank in ranks.items() if c not in taken and kept(c, compatible)):
            continue
        accented = accent_pairs.get(cp) if accent_pairs else None
        if accented is not None and tuple(letter(c) for c in accented) != letters:
            accented = None
        apart = accented is not None and case_pairs.get(cp) != accented
        out[cp] = (letters, accented, apart)
    return out


def groups(ranks, compatible, expanded):
    """The kept letters by the server's rank, but those it takes for two: a list of groups of
    equal letters, in order. A capital stands for its small letter where that is not among the
    letters asked (`Ⱥ` for `ⱥ`, Georgian's Asomtavruli for its Nuskhuri): the collations ignore
    case."""
    by_rank = {}
    for cp, rank in sorted(ranks.items()):
        lower = chr(cp).lower()
        if len(lower) == 1 and ord(lower) != cp and ord(lower) not in ranks:
            cp = ord(lower)
        if kept(cp, compatible) and cp not in expanded:
            by_rank.setdefault(rank, []).append(cp)
    return [sorted(by_rank[r]) for r in sorted(by_rank)]


def weight(cp):
    return next((w for lo, hi, w in BASIC if lo <= cp <= hi), 1)


def anchors(gs):
    """One letter of as many groups as can be, of increasing code points in the groups' order, of
    the most weight: {group: letter}."""
    items = [(gi, cp) for gi, g in enumerate(gs) for cp in g]
    best, prev = [], []
    for i, (gi, cp) in enumerate(items):
        b, p = 0, None
        for j in range(i):
            gj, cj = items[j]
            if gj < gi and cj < cp and best[j] > b:
                b, p = best[j], j
        best.append(b + weight(cp))
        prev.append(p)
    i = max(range(len(items)), key=lambda k: best[k])
    chosen = []
    while i is not None:
        chosen.append(items[i])
        i = prev[i]
    return dict(chosen)


def table(ranks, compatible, expanded):
    gs = groups(ranks, compatible, expanded)
    chosen = anchors(gs)
    entries = {}
    anchor, place = 0, 0
    for gi, g in enumerate(gs):
        if gi in chosen:
            anchor, place = chosen[gi], 0
            entries.update({cp: (anchor, 0) for cp in g if cp != anchor})
        else:
            place += 1
            entries.update({cp: (anchor, place) for cp in g})
    assert max(p for _, p in entries.values()) < 256, "a place must fit a byte"
    assert not any(cp < 0x80 for cp in entries), "ASCII keeps its order (Local's fast path)"
    return entries


def show(cp):
    ch = chr(cp)
    return ch if unicodedata.category(ch)[0] == "L" else f"U+{cp:04X}"


def char(cp):
    return f"'\\u{{{cp:x}}}'"


def lines(items):
    """Each line as rustfmt writes it: the comments in one column."""
    width = max((len(item) for item, _ in items), default=0)
    return [f"    {item.ljust(width)} // {comment}" for item, comment in items]


def save(name, out):
    # An empty table on one line, as rustfmt writes it.
    text = "\n".join(out).replace("= &[\n];", "= &[];")
    open(os.path.join(HERE, name), "w", encoding="utf-8").write(text + "\n")


def write(name, collation, accents, case, compatible, source, ranks, pairs):
    expanded = expansions(pairs.get(collation, {}), pairs.get(accents), pairs.get(case), compatible, ranks[collation])
    entries = table(ranks[collation], compatible, expanded)
    out = [
        f"// Made by make.py from letters.tsv and expansions.tsv ({source}); do not edit.",
        "// Each letter, the letter it sorts after (or with, at 0), and its place among those there.",
        "pub(super) const LETTERS: &[(char, char, u8)] = &[",
    ]
    out += lines([(f"({char(cp)}, {char(anchor)}, {place}),", f"{show(cp)} {'is' if place == 0 else 'after'} {show(anchor)}") for cp, (anchor, place) in sorted(entries.items())])
    out += [
        "];",
        "",
        "// Each letter taken for two, its two letters, the two it is once accents count (None: it sorts",
        "// after them with any accents), and whether case still tells it from those.",
        "pub(super) const EXPANSIONS: &[super::Expansion] = &[",
    ]
    items = []
    for cp, (letters, accented, apart) in sorted(expanded.items()):
        shape = "None" if accented is None else f"Some([{char(accented[0])}, {char(accented[1])}])"
        comment = f"{show(cp)} is {''.join(map(show, letters))}"
        if accented is None and accents is not None:
            comment += ", after it with accents"
        elif accented is not None and accented != letters:
            comment += f", {''.join(map(chr, accented))} with accents"
        if apart:
            comment += ", apart by case"
        items.append((f"({char(cp)}, [{char(letters[0])}, {char(letters[1])}], {shape}, {'true' if apart else 'false'}),", comment))
    out += lines(items)
    out.append("];")
    save(name, out)
    print(f"{name}: {len(entries)} letters and {len(expanded)} expansions from {collation}")


def write_marks(marks):
    out = ["// Made by make.py from marks.tsv; do not edit."]
    for name, collation in MARK_TABLES:
        alone = marks[collation][0]
        weights = {cp: rank - alone for cp, rank in marks[collation].items() if cp}
        assert all(0 <= w < 256 for w in weights.values()), "a weight must fit a byte"
        out += [
            "",
            f"// Each accent and its weight after its letter in {collation}'s order (0: it ignores it).",
            f"pub(super) const {name}: &[(char, u8)] = &[",
        ]
        out += lines([(f"({char(cp)}, {w}),", f"U+{cp:04X}") for cp, w in sorted(weights.items())])
        out.append("];")
        print(f"marks.rs: {len(weights)} accents from {collation}")
    save("marks.rs", out)


if __name__ == "__main__":
    ranks = read("letters.tsv", int)
    pairs = read("expansions.tsv", pair)
    for name, collation, accents, case, compatible, source in TABLES:
        write(name, collation, accents, case, compatible, source, ranks, pairs)
    write_marks(read("marks.tsv", int))
    sys.exit(0)
