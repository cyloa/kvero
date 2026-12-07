//! What a server's collation ignores when it compares text, and in which order it puts the
//! letters: the rules a driver reads from a column's collation and Local compares the pinned
//! column by ([`crate::collate`]).

/// What a server's collation ignores when it compares text: SQL Server's `_CI`/`_AI` and its
/// padding with spaces, MySQL's `_ci`/`_ai` and `PAD SPACE`, PostgreSQL's `citext` and
/// `char(n)`, SQLite's `NOCASE` and `RTRIM`. Local compares a pinned column by the same rules
/// ([`crate::collate`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TextRules {
    pub case: bool,
    pub accents: bool,
    pub trailing_spaces: bool,
    /// With `case`: only the case of the ASCII letters is ignored, and the texts are otherwise
    /// compared byte for byte, as SQLite's `NOCASE` does (`ä` and `Ä` differ, `ä` sorts after
    /// `z`). `accents` does not apply then: SQLite has no collation that ignores them.
    pub ascii: bool,
    /// With `case` (and not `ascii`): which other forms of a letter are taken for the letter.
    pub forms: Forms,
    /// With `case` or `accents`: the order of the letters once case and accents are set aside.
    pub alphabet: Alphabet,
}

impl TextRules {
    /// Byte for byte, as PostgreSQL's `text` with a deterministic collation and SQLite compare.
    pub const EXACT: TextRules =
        TextRules { case: false, accents: false, trailing_spaces: false, ascii: false, forms: Forms::Final, alphabet: Alphabet::CodePoint };
}

/// Which forms of a letter a case-insensitive collation takes for the letter itself. Unicode's
/// collation algorithm tells a letter from its other forms where it tells case, at the third
/// level, so a collation that ignores case mostly ignores them too; how far, the servers differ
/// (checked letter by letter on MySQL 8.4, MariaDB 11, SQL Server 2022 and PostgreSQL 17).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Forms {
    /// None: PostgreSQL's `citext` compares by `lower`, which keeps Greek's final `ς` apart from
    /// `σ`.
    Lower,
    /// Greek's final `ς` is `σ`, as every case-insensitive collation of MySQL, MariaDB (also
    /// `utf8mb4_general_ci`) and SQL Server has it.
    #[default]
    Final,
    /// Also every form Unicode gives a compatibility decomposition: Hebrew's final letters, the
    /// Arabic presentation forms, fullwidth letters, ligatures (`ﬁ` is `fi`), superscripts. That
    /// is MySQL's and MariaDB's collations of Unicode's algorithm (`utf8mb4_0900_ai_ci`,
    /// `utf8mb4_unicode_ci`, `utf8mb4_uca1400_ai_ci`, …).
    Compatible,
}

/// Where a collation that ignores case or accents puts the letters that are not in a script's
/// basic alphabet and are no basic letter with an accent: Ukrainian `і`, `ŋ`, `æ`, `þ`, the IPA
/// letters, Cyrillic's letters for other languages, Arabic's for Persian and Urdu. The basic
/// alphabets (`a` to `z`, `α` to `ω`, `а` to `я`, Hebrew's, Arabic's, Armenian's, Georgian's)
/// are in code point order already; these are not, and the servers part on them (checked letter
/// by letter on MySQL 8.4, MariaDB 11 and SQL Server 2022, `crate::collate`'s `alphabet`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Alphabet {
    /// By code point, once folded: PostgreSQL's `C` collation and `citext`, SQLite.
    #[default]
    CodePoint,
    /// As Unicode's collation algorithm (MySQL's `utf8mb4_0900_ai_ci` and the other collations
    /// of the algorithm, MariaDB's `uca1400`): `і` right after `и`, `ŋ` after `n`, `þ` after `z`.
    Unicode,
    /// As version 4.0.0 of the algorithm, MySQL's and MariaDB's `utf8mb4_unicode_ci` (and
    /// `utf8_unicode_ci` and the language collations built on it): it lacks letters newer than
    /// that, which it sorts last, and takes `œ` for `oe` but `æ` for a letter of its own.
    Unicode400,
    /// As version 5.2.0, `utf8mb4_unicode_520_ci`: as [`Alphabet::Unicode`] but for the letters
    /// newer than that.
    Unicode520,
    /// As SQL Server's Windows collations (`Latin1_General_100_CI_AI` and the rest): mostly as
    /// Unicode's algorithm, but most IPA letters are their basic letter, and `þ` sorts after `t`.
    Windows,
    /// As MySQL's and MariaDB's `utf8mb4_general_ci` (and `utf8mb3_general_ci`), which weigh a
    /// letter by its capital's code point, so Cyrillic's `ђ` to `џ` (capitals U+0402 to U+040F)
    /// come before `а`.
    General,
}
