//! T-SQL's statements, which need no separator between them: the words that start one, where a
//! statement ends without a `;`, and which statements an `IF`, a `WHILE` or a block holds. They
//! are the [`Script`]'s statements in SQL Server, so Ctrl+Enter, Protect, the client's check
//! and the app all cut by this one rule. Protect also asks it whether something other than a
//! query starts inside a statement, so the two cannot drift apart again (they had: Protect
//! missed `RECEIVE` and `SEND`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use super::Dialect;
use super::code::{Code, CodeBuf, Name};
use super::head::Head;
use super::keywords::is_reserved;
use super::lexer::{Token, TokenKind};
use super::script::{Bounds, PieceKind, Script};

/// Statement words that T-SQL reserves, other than the ones of [`TSQL_STATEMENT_STARTS`]:
/// wherever one appears, a statement starts (`SELECT 1 KILL 52` is two of them), and no name is
/// written as one without quotes. A test checks that each is among T-SQL's reserved words.
const MSSQL_STATEMENT_WORDS: &[&str] = &[
    // `ADD SIGNATURE`, `ADD COUNTER SIGNATURE`, `ADD SENSITIVITY CLASSIFICATION`.
    "ADD", "BACKUP", "BEGIN", "BREAK", "BULK", "CHECKPOINT", "CLOSE", "COMMIT", "CONTINUE", "DBCC", "DEALLOCATE", "DECLARE", "DENY", "FETCH", "GOTO", "IF",
    "KILL", "OPEN", "PRINT", "RAISERROR", "READTEXT", "RECONFIGURE", "RESTORE", "RETURN", "REVERT", "ROLLBACK", "SAVE", "SET", "SETUSER", "SHUTDOWN",
    "UPDATETEXT", "USE", "WAITFOR", "WHILE", "WRITETEXT",
];

/// Words that start a T-SQL statement, so in an `IF` or `WHILE` they end the condition and
/// begin the statement it runs, and after the end of a statement they begin the next one. The
/// conditions themselves are expressions, whose words (`NOT`, `EXISTS`, `AND`, `IN`, `IS`,
/// `NULL`, `LIKE`, `BETWEEN`) are not among them. With [`MSSQL_STATEMENT_WORDS`].
///
/// SQL Server takes some of these as names without quotes (`SELECT 1 load`, `FROM a throw`):
/// `DISABLE`, `DUMP`, `ENABLE`, `GET`, `LOAD`, `MOVE`, `RECEIVE`, `SEND` and `THROW`, which
/// start a statement only in the form of theirs ([`STATEMENT_WORD_CONTEXT`]). `DUMP` and `LOAD`
/// are old names of `BACKUP` and `RESTORE`, which SQL Server 2017 to 2025 refuse as statements.
const TSQL_STATEMENT_STARTS: &[&str] = &[
    "ALTER", "CREATE", "DELETE", "DISABLE", "DROP", "DUMP", "ENABLE", "EXEC", "EXECUTE", "GET", "GRANT", "INSERT", "LOAD", "MERGE", "MOVE", "RECEIVE",
    "REVOKE", "SELECT", "SEND", "THROW", "TRUNCATE", "UPDATE", "WITH",
];

/// The words [`is_reserved`] counts for T-SQL that SQL Server takes as names without quotes all
/// the same, wherever a name stands: those that only other dialects reserve (`OFFSET`,
/// `LIMIT`), and some of T-SQL's own list, which the server never enforced. The same from SQL
/// Server 2017 to 2025, which `tests/tsql_ranges.rs` asks.
const TSQL_NAMES: &[&str] = &["CAST", "DISK", "DUMP", "FALSE", "LIMIT", "LOAD", "NATURAL", "OFFSET", "OUTPUT", "PRECISION", "SECURITYAUDIT", "TRUE", "USING"];

/// Words after which a T-SQL statement cannot end, because something must follow them: the
/// statement words that take an operand, and the clause and expression words. A statement word
/// right after one of them belongs to the statement (`GRANT SELECT`, `UNION SELECT`, `THEN
/// UPDATE`, `CURSOR FOR SELECT`, `ON DELETE SET NULL`). A word that may end a statement must not
/// be here (`ON` of `SET NOCOUNT ON`, `ENABLE` of `ALTER LOGIN … ENABLE`): two statements would
/// then run as one. So neither may a word that SQL Server takes as a name without quotes, since
/// a statement may end with any name (`SELECT 1 AS first SELECT 2`, `DELETE FROM next DELETE FROM
/// a`): `APPLY`, `DUMP`, `FIRST`, `LOAD`, `NEXT`, `OFFSET`, `TIES` and `USING` are such words,
/// and the places where they are keywords are told by what stands around them
/// ([`MAY_END_AFTER`], [`ControlFlow::may_end`], [`ControlFlow::starts_query`]). A test checks
/// that each word here is one the server refuses as a name.
const TSQL_NOT_LAST: &[&str] = &[
    "ADD", "ALTER", "AND", "ANY", "AS", "BACKUP", "BEGIN", "BETWEEN", "BULK", "BY", "CASE", "CLOSE", "CREATE", "DBCC", "DEALLOCATE", "DECLARE", "DELETE",
    "DENY", "DISTINCT", "DROP", "ESCAPE", "EXCEPT", "EXEC", "EXECUTE", "EXISTS", "FETCH", "FOR", "FROM", "GOTO", "GRANT", "HAVING", "IF", "IN", "INSERT",
    "INTERSECT", "INTO", "IS", "JOIN", "KILL", "LIKE", "MERGE", "NOT", "OPEN", "OR", "OVER", "PRINT", "RAISERROR", "READTEXT", "RESTORE", "REVOKE", "SAVE",
    "SELECT", "SET", "SOME", "THEN", "TO", "TOP", "TRUNCATE", "UNION", "UPDATE", "UPDATETEXT", "USE", "VALUES", "WAITFOR", "WHEN", "WHERE", "WHILE", "WITH",
    "WRITETEXT",
];

/// The words after which a name and a parenthesis are a function call, as SQL Server reads
/// them (`SELECT ISNULL((SELECT …), 0)`, `CROSS APPLY dbo.f((SELECT 1))`): where an operand or a
/// table function stands. After the others a name ends what came before: an alias (`SELECT 1
/// AS x ((SELECT 2))`), a cursor (`FETCH NEXT FROM c ((SELECT 1))`), a target (`INTO #t`), a
/// procedure (`EXEC dbo.p (SELECT 1)`), and SQL Server starts a statement at the parenthesis.
/// `FROM` is not here for that reason: it takes a table function only in the statements of
/// [`TABLE_SOURCES`]. Checked with SQL Server 2022. With an operator, a `,`, a `(`, the `ON` of a
/// join and the count of a `TOP`.
const CALL_AFTER: &[&str] = &[
    "ALL", "AND", "APPLY", "BETWEEN", "BY", "CASE", "DISTINCT", "ELSE", "ESCAPE", "HAVING", "IF", "JOIN", "LIKE", "NOT", "OR", "PRINT", "RETURN", "SELECT",
    "THEN", "WHEN", "WHERE", "WHILE",
];

/// The statements whose `FROM` (`USING` in a `MERGE`) takes a table source, where a name and a
/// parenthesis are a table function's call (`SELECT * FROM dbo.f((SELECT 1))`, `UPDATE a SET n
/// = 1 FROM dbo.f((SELECT 1)) x`), by the statement's verb. After the `FROM` of the others a name
/// takes no argument list, and SQL Server starts a statement at the parenthesis: a cursor's
/// (`FETCH NEXT FROM c ((SELECT 1))`), a principal's (`REVOKE SELECT ON a FROM public ((SELECT
/// 1))`), a queue's (`RECEIVE * FROM q`). Checked with SQL Server 2022.
const TABLE_SOURCES: &[(&str, &str)] = &[("SELECT", "FROM"), ("INSERT", "FROM"), ("UPDATE", "FROM"), ("DELETE", "FROM"), ("MERGE", "USING")];

/// The statements in which an expression stands outside parentheses, by their verb: only in
/// them can a name and a parenthesis be a function's call. In the others what stands after an
/// `=` or a `,` is a name or a constant, never an expression: a procedure and its arguments
/// (`EXEC @rc = dbo.p`, `EXEC dbo.p @a = x`), an option's value (`ALTER LOGIN l WITH
/// DEFAULT_DATABASE = master`), a list of objects or principals (`DROP TABLE a, b`, `GRANT
/// SELECT ON a TO u, v`), so SQL Server starts a statement at a `(SELECT` after it. An `IF` or
/// `WHILE` condition is an expression too. Checked with SQL Server 2022.
const EXPRESSION_VERBS: &[&str] = &["DECLARE", "DELETE", "IF", "INSERT", "MERGE", "PRINT", "RECEIVE", "RETURN", "SELECT", "SET", "UPDATE", "WHILE", "WITH"];

/// The words T-SQL reserves that are functions, which a parenthesis follows as their call: the
/// other reserved words are no function's name (`SELECT NULL (SELECT 1)` is two statements).
const RESERVED_FUNCTIONS: &[&str] = &[
    "COALESCE", "CONTAINS", "CONTAINSTABLE", "CONVERT", "FREETEXT", "FREETEXTTABLE", "LEFT", "NULLIF", "OPENDATASOURCE", "OPENQUERY", "OPENROWSET", "OPENXML",
    "RIGHT", "TRY_CONVERT",
];

/// The kinds of thing an `ALTER` changes whose kind takes more than one word, or is followed by
/// no name (`false`), as far as a statement word can stand for what it does to them (`ALTER
/// SERVER ROLE r DROP MEMBER m`, `ALTER MASTER KEY DROP ENCRYPTION …`). The other kinds take one
/// word and a name (`ALTER TABLE t DROP COLUMN c`), or do nothing by a statement word (`ALTER
/// RESOURCE POOL p WITH (…)`), so where their name ends does not matter.
const ALTER_KINDS: &[(&[&str], bool)] = &[
    (&["AVAILABILITY", "GROUP"], true),
    (&["BROKER", "PRIORITY"], true),
    (&["COLUMN", "ENCRYPTION", "KEY"], true),
    (&["DATABASE", "AUDIT", "SPECIFICATION"], true),
    (&["DATABASE", "SCOPED", "CONFIGURATION"], false),
    (&["EVENT", "SESSION"], true),
    (&["EXTERNAL", "DATA", "SOURCE"], true),
    (&["EXTERNAL", "LANGUAGE"], true),
    (&["EXTERNAL", "LIBRARY"], true),
    (&["EXTERNAL", "MODEL"], true),
    (&["FULLTEXT", "INDEX"], false),
    (&["FULLTEXT", "STOPLIST"], true),
    (&["MASTER", "KEY"], false),
    (&["SEARCH", "PROPERTY", "LIST"], true),
    (&["SECURITY", "POLICY"], true),
    (&["SERVER", "AUDIT", "SPECIFICATION"], true),
    (&["SERVER", "CONFIGURATION"], false),
    (&["SERVER", "ROLE"], true),
    (&["SYMMETRIC", "KEY"], true),
];

/// What may stand between the name in an `ALTER` and what it does, each with whether a name
/// comes after it: the table of an index, where an event session runs, the audit of a
/// specification, and so on. After the column of an `ALTER COLUMN` comes what it does to that
/// (`ALTER TABLE t ALTER COLUMN c DROP ROWGUIDCOL`).
const ALTER_BEFORE_ACTION: &[(&[&str], bool)] = &[
    (&["ALTER", "COLUMN"], true),
    (&["FOR", "CONVERSATION"], false),
    (&["FOR", "SECONDARY"], false),
    (&["FOR", "SERVER", "AUDIT"], true),
    (&["ON"], true),
    (&["WITH", "CHECK"], false),
    (&["WITH", "NOCHECK"], false),
];

/// Where a word has to stand to start a statement ([`STATEMENT_WORD_CONTEXT`]).
#[derive(Clone, Copy)]
enum Context {
    /// Only when one of these words follows it.
    Before(&'static [&'static str]),
    /// Not when one of these words follows it.
    NotBefore(&'static [&'static str]),
    /// Not when a parenthesis follows it.
    NotBeforeParen,
    /// Not right after these words, all of them in this order.
    NotAfter(&'static [&'static str]),
    /// Not in a list in parentheses.
    NotInList,
    /// Only with the arguments of a `THROW`, which are numbers, strings and variables.
    ThrowArguments,
    /// Only with what a `RECEIVE` starts with that no name is followed by.
    ReceiveColumns,
    /// Only with the conversation of a `SEND`.
    SendConversation,
    /// Not as the `FETCH` of a query ([`ControlFlow::fetch_of_query`]).
    NotFetchOfQuery,
    /// Not as the action of an `ALTER PARTITION FUNCTION f ()`.
    NotPartitionMerge,
    /// Not as the operation of a security policy ([`ControlFlow::policy_operation`]).
    NotPolicyOperation,
    /// Where a common table expression starts (`WITH x AS (`, `WITH x (a, b) AS (`, `WITH
    /// XMLNAMESPACES (`), not as the `WITH` of a table hint or of options.
    Cte,
    /// Not as the `IF EXISTS` of a `DROP`, which a name follows, where a condition has a
    /// parenthesis.
    NotDropExists,
}

/// The words that start a statement only in some places, and where; one with several entries
/// starts one where all of them hold. All other words of [`MSSQL_STATEMENT_WORDS`] and
/// [`TSQL_STATEMENT_STARTS`] start one wherever they stand. The words that are names elsewhere
/// ([`TSQL_STATEMENT_STARTS`]) count only with what follows them as a statement and follows no
/// name, and `END` is the end of a block but in `END CONVERSATION`. Where a word next to one
/// decides, and SQL Server takes that word as a name too (`governor`, `rows`, `range`), it alone
/// says nothing: `SELECT 1 AS governor RECONFIGURE` and `SELECT 1 rows FETCH NEXT FROM c` are two
/// statements.
///
/// `ENABLE TRIGGER`, `GET CONVERSATION`, `MOVE CONVERSATION`, `RECEIVE`, `SEND` and `THROW` start a
/// statement for SQL Server only where nothing else can stand: after a `;`, in a block, behind a
/// condition. Elsewhere it takes the word as a name, or refuses the whole batch (`SELECT 1 THROW
/// 50001, 'x', 1`), which these cut all the same, so that the statement meant shows. Checked
/// with SQL Server 2017 to 2025.
const STATEMENT_WORD_CONTEXT: &[(&str, Context)] = &[
    // `ADD SIGNATURE TO p`, `ADD COUNTER SIGNATURE`, `ADD SENSITIVITY CLASSIFICATION`, not the
    // `ADD` of a `CREATE` or an `ALTER`.
    ("ADD", Context::Before(&["SIGNATURE", "COUNTER", "SENSITIVITY"])),
    // `GRANT ADMINISTER BULK OPERATIONS`.
    ("BULK", Context::NotBefore(&["OPERATIONS"])),
    ("DELETE", Context::NotPolicyOperation),
    // `ALTER ASSEMBLY a … DROP FILE ALL`.
    ("DROP", Context::NotBefore(&["FILE"])),
    ("DUMP", Context::Before(&["DATABASE", "TRAN", "TRANSACTION"])),
    ("END", Context::Before(&["CONVERSATION"])),
    ("ENABLE", Context::Before(&["TRIGGER"])),
    ("DISABLE", Context::Before(&["TRIGGER"])),
    // The `OFFSET … ROWS FETCH` of a query.
    ("FETCH", Context::NotFetchOfQuery),
    ("GET", Context::Before(&["CONVERSATION"])),
    ("IF", Context::NotDropExists),
    ("INSERT", Context::NotPolicyOperation),
    ("LOAD", Context::Before(&["DATABASE", "TRAN", "TRANSACTION"])),
    // `a INNER MERGE JOIN b`, `OPTION (MERGE JOIN)`, `OPTION (MERGE UNION)`.
    ("MERGE", Context::NotBefore(&["JOIN", "UNION"])),
    // `ALTER PARTITION FUNCTION f () MERGE RANGE (1)`, not `MERGE range USING …`.
    ("MERGE", Context::NotPartitionMerge),
    ("MOVE", Context::Before(&["CONVERSATION"])),
    ("RECEIVE", Context::ReceiveColumns),
    ("RECONFIGURE", Context::NotAfter(&["ALTER", "RESOURCE", "GOVERNOR"])),
    // `EXECUTE AS USER = 'x' WITH NO REVERT`.
    ("REVERT", Context::NotAfter(&["WITH", "NO"])),
    ("SEND", Context::SendConversation),
    ("THROW", Context::ThrowArguments),
    // `UPDATE(col)` in a trigger's condition is a function.
    ("UPDATE", Context::NotBeforeParen),
    ("UPDATE", Context::NotPolicyOperation),
    // `OPTION (USE HINT ('…'))`, `OPTION (RECOMPILE, USE PLAN N'…')`.
    ("USE", Context::NotInList),
    ("WITH", Context::Cte),
];

/// The words that end a statement, or not, by the word before them: right after one of the
/// words given, a word of [`TSQL_NOT_LAST`] can end a statement and another word cannot. `THEN
/// DELETE` of a `MERGE`, `FOR UPDATE` of a cursor, `DEFAULT VALUES` and the `WITH VALUES` of a
/// new column can end one; `UNION ALL` and `SELECT ALL` cannot, where `CONSTRAINT ALL` can, nor
/// can `CROSS APPLY` and `WITH TIES`, where a name can (`SELECT 1 AS apply`). No name is written
/// as one of the words before them.
const MAY_END_AFTER: &[(&str, &[&str])] = &[
    ("ALL", &["UNION", "SELECT"]),
    ("APPLY", &["CROSS", "OUTER"]),
    ("DELETE", &["THEN"]),
    ("TIES", &["WITH"]),
    ("UPDATE", &["FOR"]),
    ("VALUES", &["DEFAULT", "WITH"]),
];

/// What a statement goes on with once after its verb where a statement word would otherwise
/// start the next statement: the verb and the words. An `INSERT` takes its query (`INSERT …
/// SELECT`, `INSERT … EXEC`) and an `UPDATE` its `SET`. For an `ALTER` see
/// [`ControlFlow::alters`].
const GOES_ON: &[(&str, &[&str])] = &[("INSERT", &["SELECT", "EXEC", "EXECUTE"]), ("UPDATE", &["SET"])];

/// Whether a T-SQL statement other than a query (`SELECT`, or `WITH` of a common table
/// expression) starts at any token of `toks`, a statement's tokens without whitespace and
/// comments, or may ([`ControlFlow::starts_other_statement`]): Protect's question, answered by
/// the rule [`ControlFlow`] cuts by.
pub(super) fn holds_other_statement(src: &str, toks: &[Token]) -> bool {
    let buf = CodeBuf::new(src, toks);
    let flow = Flow::new(buf.code());
    let rule = ControlFlow::new(buf.code(), &flow, 0, None);
    (0..toks.len()).any(|k| rule.starts_other_statement(k))
}

/// What the T-SQL rule ([`ControlFlow`]) reads of a whole script, worked out once when the
/// [`Script`] is cut, as the parentheses are paired once ([`Script::paired`]): where the `;`
/// are, and which `END` closes each block. Finding a block's end is then a lookup, not a walk
/// to its `END`, which a block nested in another would take again for every level around it.
///
/// It also keeps the ends of the `IF` and `WHILE` statements that [`Stmt::held`] found, with
/// what each answer read ([`Found`]). An `IF` nested without `BEGIN` ends where the statement
/// it runs ends, so finding its end reads every level inside it; asking each level in turn
/// what it holds would read the levels below it again, quadratic in the depth. With these, a
/// level below takes over the ends its parent found.
///
/// [`Stmt::held`]: super::Stmt::held
#[derive(Default)]
pub(super) struct Flow {
    /// Where the `;` are among the code tokens, in order: a join's `ON` looks back no further
    /// than the last one ([`ControlFlow::join_condition`]).
    delimiters: Vec<usize>,
    /// Each block's `BEGIN`, and each `CASE`, with the `END` that closes it, by the index of
    /// the opening token, in order. One that never closes is not here.
    blocks: Vec<(usize, usize)>,
    /// The ends found so far of the `IF` and `WHILE` statements, by the index of their first
    /// token. Only a cache: losing it costs time, never an answer.
    ends: Mutex<HashMap<usize, Found>>,
}

impl Flow {
    /// The tables of `code`, a script's code tokens (or a statement's, for a rule over those
    /// alone) with their parentheses paired. A `CASE … END` nests like a block, as
    /// [`ControlFlow::block`] reads it, so a `CASE` takes the `END` after it before its block
    /// does, whatever follows it: `CASE … END conversation` names a column.
    pub(super) fn new(code: Code) -> Flow {
        let none = Flow::default();
        let rule = ControlFlow::new(code, &none, 0, None);
        let (mut delimiters, mut blocks, mut open) = (Vec::new(), Vec::new(), Vec::new());
        for (k, t) in code.toks.iter().enumerate() {
            if t.kind == TokenKind::Delimiter {
                delimiters.push(k);
            } else if t.is_word(code.src, &["BEGIN", "CASE", "END"]) {
                if rule.opens_block(k) || rule.word(k, &["CASE"]) {
                    open.push(k);
                } else if (rule.closes_block(k) || (rule.word(k, &["END"]) && open.last().is_some_and(|&o| rule.word(o, &["CASE"]))))
                    && let Some(o) = open.pop()
                {
                    blocks.push((o, k));
                }
            }
        }
        // They came as they closed, inner ones first; [`ControlFlow::block`] looks them up by
        // where they open.
        blocks.sort_unstable();
        Flow { delimiters, blocks, ends: Mutex::default() }
    }

    /// The ends found so far, taken out for a rule to read and add to ([`held`]).
    fn take_ends(&self) -> HashMap<usize, Found> {
        std::mem::take(&mut *self.ends.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Puts back the ends [`Flow::take_ends`] took, with the ones found since.
    fn keep_ends(&self, ends: HashMap<usize, Found>) {
        *self.ends.lock().unwrap_or_else(PoisonError::into_inner) = ends;
    }
}

/// A copy starts without the ends found so far, which are only a cache.
impl Clone for Flow {
    fn clone(&self) -> Flow {
        Flow { delimiters: self.delimiters.clone(), blocks: self.blocks.clone(), ends: Mutex::default() }
    }
}

impl fmt::Debug for Flow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Flow").field("delimiters", &self.delimiters).field("blocks", &self.blocks).finish_non_exhaustive()
    }
}

/// The end of an `IF` or `WHILE` statement as [`ControlFlow::statement`] found it in a run of
/// a script's code tokens, and what it read to find it, all as indices into the script's code
/// tokens. The rule over a run inside that one finds the same end when the run holds every
/// token it read ([`ControlFlow::recall`]).
#[derive(Clone, Copy, Debug)]
struct Found {
    /// Its last token.
    end: usize,
    /// The tokens it read.
    seen: Seen,
    /// The first and last token of the run it was found in.
    run: (usize, usize),
}

/// The first and the last of the tokens of its run that an answer of [`ControlFlow`] read,
/// as indices into the script's code tokens. Reading past the run's end reads nothing there,
/// as it does in any run inside it.
#[derive(Clone, Copy, Debug)]
struct Seen {
    first: usize,
    last: usize,
}

impl Seen {
    /// Nothing read yet.
    const NONE: Seen = Seen { first: usize::MAX, last: 0 };

    /// What this and `other` read together.
    fn and(self, other: Seen) -> Seen {
        Seen { first: self.first.min(other.first), last: self.last.max(other.last) }
    }
}

/// The T-SQL statements of `script`, in order ([`Script::statements`]): in each `GO` batch, the
/// statements outside any other (an `IF` with what it runs is one), found by the rule
/// Ctrl+Enter cuts by ([`ControlFlow`]), each with the comments on the lines before it and
/// without the `;` after it. A batch that creates or alters a procedure, function, trigger or
/// view is one statement up to its `GO`, since T-SQL ends the routine's body only there. T-SQL
/// needs no `;` between statements, so one piece may hold several (`SELECT 1 SELECT 2`): the
/// result sets of a batch are told apart by these, not by its pieces.
pub(super) fn statements(script: &Script) -> Vec<Bounds> {
    let pieces = script.pieces();
    let separators = (0..pieces.len()).filter(|&i| matches!(pieces[i].kind, PieceKind::BatchSeparator { .. }));
    let mut start = 0;
    let mut out = Vec::new();
    for end in separators.chain([pieces.len()]) {
        out.extend(batch_statements(script, start..end));
        start = end + 1;
    }
    out
}

/// The statements of the `GO` batch made of `pieces[batch]`, found from its tokens
/// ([`ControlFlow`]), or the batch as one when it defines a routine or view: `CREATE`, `ALTER`
/// or `CREATE OR ALTER` of a `PROCEDURE` (`PROC`), `FUNCTION`, `TRIGGER` or `VIEW`. A piece
/// alone is not a statement: the `;` inside a block end the statements of the block, not the
/// `IF` around it, and T-SQL needs no `;` between statements, so one piece may hold several.
/// The comments on the lines before a statement go with it; one after a statement on its line
/// stays outside both.
fn batch_statements(script: &Script, batch: Range<usize>) -> Vec<Bounds> {
    let (text, pieces) = (script.src(), script.pieces());
    if batch.is_empty() {
        return Vec::new();
    }
    let (from, to) = (pieces[batch.start].range.start, pieces[batch.end - 1].range.end);
    let within = |all: &[Token]| all.partition_point(|t| t.start < from)..all.partition_point(|t| t.end <= to);
    let code = within(script.code());
    let toks: Vec<Token> = script.tokens()[within(script.tokens())].iter().filter(|t| t.kind != TokenKind::Whitespace).copied().collect();
    let mut units = ControlFlow::new(script.paired().slice(code.clone()), script.flow(), code.start, None).units();
    if let Some(first) = units.first()
        && Head::parse(Dialect::Mssql, text, &script.code()[code.start + first.code.start..code.start + first.code.end])
            .object_is(&["PROCEDURE", "PROC", "FUNCTION", "TRIGGER", "VIEW"])
    {
        return script.joined(batch).into_iter().collect();
    }
    // Where the last statement ended, or the batch starts.
    let mut before = from;
    let mut next = 0;
    for u in &mut units {
        while next < toks.len() && toks[next].start < u.sql.start {
            let t = &toks[next];
            // No code comes before the comment on its line: a line break does, after the last
            // statement or the batch's start, or the batch starts the text.
            let own_line = before == 0 || text.as_bytes()[before - 1..t.start].contains(&b'\n');
            if t.kind.is_comment() && own_line {
                u.sql.start = u.sql.start.min(t.start);
            }
            next += 1;
        }
        while next < toks.len() && toks[next].start < u.reach {
            next += 1;
        }
        before = u.reach;
    }
    let at = code.start;
    units.into_iter().map(|u| Bounds { start: u.sql.start, end: u.sql.end, reach: u.reach, code_start: at + u.code.start, code_end: at + u.code.end }).collect()
}

/// The statements that the T-SQL statement made of the script's code tokens `code` holds, as
/// ranges of indices into those tokens ([`ControlFlow::held`]). The ends of the `IF` and
/// `WHILE` statements found on the way stay with the script ([`Flow`]), so that asking the
/// statements held in turn, level by level, reads each level about once.
pub(super) fn held(script: &Script, code: Range<usize>) -> Vec<Range<usize>> {
    let flow = script.flow();
    let ends = RefCell::new(flow.take_ends());
    let held = ControlFlow::new(script.paired().slice(code.clone()), flow, code.start, Some(&ends)).held(0);
    flow.keep_ends(ends.into_inner());
    held
}

/// One statement outside any other, as [`ControlFlow::units`] finds it.
struct Unit {
    /// From its first token to its last, without the `;` after it.
    sql: Range<usize>,
    /// Where it ends with that `;`.
    reach: usize,
    /// Its tokens, as indices into the tokens it was found in, without that `;`.
    code: Range<usize>,
}

/// The parentheses and `CASE … END` open in a statement, counted from its start. Inside a
/// parenthesis a `CASE` opens nothing of its own. A `;` outside parentheses ends the statement
/// also in a `CASE`, as it ends the [`Script`]'s piece: no valid T-SQL has one there, and a
/// statement must never hold a piece that would be a statement of its own.
#[derive(Default)]
struct Depth {
    parens: u32,
    cases: u32,
}

/// Where a token of a statement stands, as [`ControlFlow::step`] reads it.
enum At {
    /// A parenthesis at the top level that starts a query of its own (`SELECT 1 (SELECT 2)`).
    Query,
    /// Inside a parenthesis or a `CASE`, or one's opening or closing.
    Inside,
    /// At the top level of the statement.
    Top,
}

/// The statements of a T-SQL batch, found from its tokens without parsing them. Control-of-flow
/// statements hold others: an `IF` or `WHILE` takes one statement, or a `BEGIN … END` block, as
/// its body, and an `IF` its `ELSE`. `BEGIN TRAN`, `BEGIN DISTRIBUTED TRANSACTION`, `BEGIN
/// DIALOG` and `BEGIN CONVERSATION TIMER` are plain statements, as is `END CONVERSATION`;
/// `CASE … END` nests like a block; `IF EXISTS` of a `DROP` opens nothing.
///
/// A plain statement ends at its `;`, or where a statement word comes after a token that can end
/// it (`UPDATE a SET n = 1 SELECT …`), unless the statement goes on with it (`INSERT … SELECT`,
/// `UPDATE … SET`, `ALTER TABLE … ADD`), or a query in parentheses starts after such a token
/// (`SELECT 1 (SELECT 2)`, which SQL Server reads as two statements) where it is no function's
/// argument, no join's condition, no column after a `TOP`, and not the query of an `INSERT` or
/// of a common table expression. In doubt it ends:
/// Ctrl+Enter must never send more than one statement.
///
/// The rule reads a run of tokens, a batch or a statement, and nothing around it: what it
/// finds in a statement alone may differ from what it found in the batch (a statement's last
/// `END` is a block's there, where the batch had `END CONVERSATION`). Every token it reads goes
/// through [`ControlFlow::tok`] and the methods after it, which note the stretch read
/// ([`Seen`]), so that the end of an `IF` or `WHILE` found in one run is taken over in a run
/// inside it only where that run holds all it read: there it reads the same tokens, so it
/// finds the same end.
struct ControlFlow<'a> {
    src: &'a str,
    /// The tokens that are neither whitespace nor comments, terminators included. Read through
    /// [`ControlFlow::tok`], which notes what was read.
    toks: &'a [Token],
    /// The same, with their parentheses paired. Read through the methods that note it.
    code: Code<'a>,
    /// Where `toks` start among the tokens [`Flow`] was made from.
    at: usize,
    /// The tables of the whole text: where the `;` are and where each block ends.
    flow: &'a Flow,
    /// The ends found of the `IF` and `WHILE` statements, to take over and add to; None where
    /// the rule's answers are not kept (a batch, a statement Protect checks).
    ends: Option<&'a RefCell<HashMap<usize, Found>>>,
    /// What the answer being worked out read so far ([`ControlFlow::read`]).
    seen: Cell<Seen>,
}

impl<'a> ControlFlow<'a> {
    /// The rule over `code`, a batch's or a statement's tokens with their parentheses paired,
    /// which start at index `at` of the tokens `flow` was made from.
    fn new(code: Code<'a>, flow: &'a Flow, at: usize, ends: Option<&'a RefCell<HashMap<usize, Found>>>) -> ControlFlow<'a> {
        ControlFlow { src: code.src, toks: code.toks, code, at, flow, ends, seen: Cell::new(Seen::NONE) }
    }

    /// Notes that the answer being worked out read token `k`. Past the end there is nothing to
    /// note: a run inside this one has nothing there either. Nor where no answer is kept.
    fn read(&self, k: usize) {
        if k < self.toks.len() && self.ends.is_some() {
            self.seen.set(self.seen.get().and(Seen { first: self.at + k, last: self.at + k }));
        }
    }

    /// Token `k`, if there is one, read ([`ControlFlow::read`]).
    fn tok(&self, k: usize) -> Option<&'a Token> {
        self.read(k);
        self.toks.get(k)
    }

    fn has(&self, k: usize) -> bool {
        self.tok(k).is_some()
    }

    fn kind(&self, k: usize) -> Option<TokenKind> {
        self.tok(k).map(|t| t.kind)
    }

    fn op(&self, k: usize, op: &str) -> bool {
        self.tok(k).is_some_and(|t| t.is_op(self.src, op))
    }

    /// [`Code::ops`], read.
    fn ops(&self, k: usize, ops: &str) -> bool {
        self.read(k);
        self.read((k + ops.chars().count()).saturating_sub(1));
        self.code.ops(k, ops)
    }

    /// [`Code::past`], read up to the token before the answer: the group's `)`, or the run's
    /// last token for a group still open in it, which holds the rest of the run.
    fn past(&self, k: usize) -> usize {
        self.read(k);
        let past = self.code.past(k);
        self.read(past - 1);
        past
    }

    /// [`Code::open_of`], read. A group that opened before the run opened before any run
    /// inside it too.
    fn open_of(&self, k: usize) -> Option<usize> {
        self.read(k);
        let o = self.code.open_of(k)?;
        self.read(o);
        Some(o)
    }

    /// [`Code::name_before`], read, with the two tokens before the name that tell it ends
    /// there.
    fn name_before(&self, end: usize) -> Option<Name> {
        if let Some(last) = end.checked_sub(1) {
            self.read(last);
        }
        let name = self.code.name_before(end)?;
        self.read(name.first.saturating_sub(2));
        Some(name)
    }

    /// Whether a T-SQL statement other than a query (`SELECT`, or `WITH` of a common table
    /// expression) starts at token `k`, or may. A statement word that T-SQL reserves counts
    /// anywhere, since no name is written as one without quotes. One it does not reserve
    /// (`RECEIVE`, `THROW`, `SEND ON`, `ENABLE TRIGGER`) counts where a statement can start,
    /// after a token that can end one, so a column named `receive` stays a column. What the
    /// rule misses is no valid T-SQL, and SQL Server runs nothing of a batch it cannot parse.
    fn starts_other_statement(&self, k: usize) -> bool {
        if self.word(k, &["SELECT", "WITH"]) || !self.statement_word(k) {
            return false;
        }
        k == 0 || self.reserved(k) || self.may_end(k - 1)
    }

    /// Whether token `k` is a word that SQL Server takes as no name without quotes.
    fn reserved(&self, k: usize) -> bool {
        self.tok(k).is_some_and(|t| t.kind == TokenKind::Word && is_reserved(Dialect::Mssql, t.text(self.src)) && !t.is_word(self.src, TSQL_NAMES))
    }

    /// Whether token `k` is a word that starts a statement in some place and is no name in any:
    /// one that stands in no expression, no list of columns and no list of tables, so a look
    /// back over those ends at it.
    fn reserved_start(&self, k: usize) -> bool {
        (self.word(k, MSSQL_STATEMENT_WORDS) || self.word(k, TSQL_STATEMENT_STARTS)) && self.reserved(k)
    }

    fn word(&self, k: usize, words: &[&str]) -> bool {
        self.tok(k).is_some_and(|t| t.is_word(self.src, words))
    }

    fn delimiter(&self, k: usize) -> bool {
        self.kind(k) == Some(TokenKind::Delimiter)
    }

    fn opens_block(&self, k: usize) -> bool {
        self.word(k, &["BEGIN"]) && !self.word(k + 1, &["TRAN", "TRANSACTION", "DISTRIBUTED", "DIALOG", "CONVERSATION"])
    }

    /// The `END` of a block, not the statement `END CONVERSATION`.
    fn closes_block(&self, k: usize) -> bool {
        self.word(k, &["END"]) && !self.statement_word(k)
    }

    /// `DROP TABLE IF EXISTS t` has a name after `EXISTS`, a condition has a parenthesis.
    fn if_exists_of_drop(&self, k: usize) -> bool {
        self.word(k, &["IF"]) && self.word(k + 1, &["EXISTS"]) && self.tok(k + 2).is_some_and(|t| t.kind != TokenKind::OpenParen)
    }

    /// `IF`, `WHILE` or a block's `BEGIN`: a statement that holds others.
    fn control(&self, k: usize) -> bool {
        self.opens_block(k) || self.word(k, &["WHILE"]) || (self.word(k, &["IF"]) && !self.if_exists_of_drop(k))
    }

    /// A label (`retry:`), which is a statement of its own. `::` is no label's colon.
    fn label(&self, k: usize) -> bool {
        self.kind(k) == Some(TokenKind::Word) && self.op(k + 1, ":") && !self.ops(k + 1, "::") && !(k > 0 && self.op(k - 1, ":"))
    }

    /// `WITH` at token `k` starts a common table expression ([`Context::Cte`]).
    fn starts_cte(&self, k: usize) -> bool {
        if self.word(k + 1, &["XMLNAMESPACES"]) {
            return true;
        }
        if !self.tok(k + 1).is_some_and(|t| matches!(t.kind, TokenKind::Word | TokenKind::QuotedIdent)) {
            return false;
        }
        // Past the columns, if they are named (`WITH c (n) AS (…)`).
        let j = if self.kind(k + 2) == Some(TokenKind::OpenParen) { self.past(k + 2) } else { k + 2 };
        self.word(j, &["AS"]) && self.tok(j + 1).is_some_and(|t| t.kind == TokenKind::OpenParen)
    }

    /// Whether token `k` is a word that starts a T-SQL statement where it stands
    /// ([`STATEMENT_WORD_CONTEXT`]).
    fn statement_word(&self, k: usize) -> bool {
        let word = self.word(k, &["END"]) || self.word(k, MSSQL_STATEMENT_WORDS) || self.word(k, TSQL_STATEMENT_STARTS);
        word && STATEMENT_WORD_CONTEXT.iter().all(|&(w, context)| !self.word(k, &[w]) || self.stands(k, context))
    }

    /// Whether token `k` stands where `context` asks it to.
    fn stands(&self, k: usize, context: Context) -> bool {
        match context {
            Context::Before(words) => self.word(k + 1, words),
            Context::NotBefore(words) => !self.word(k + 1, words),
            Context::NotBeforeParen => self.kind(k + 1) != Some(TokenKind::OpenParen),
            Context::NotInList => !(k > 0 && matches!(self.kind(k - 1), Some(TokenKind::OpenParen | TokenKind::Comma))),
            Context::ThrowArguments => matches!(self.kind(k + 1), Some(TokenKind::Number | TokenKind::Variable)),
            Context::ReceiveColumns => self.op(k + 1, "*") || self.word(k + 1, &["TOP"]) || self.kind(k + 1) == Some(TokenKind::Variable),
            // `JOIN b send ON conversation.id = 1` goes on with another token.
            Context::SendConversation => {
                self.word(k + 1, &["ON"]) && self.word(k + 2, &["CONVERSATION"]) && matches!(self.kind(k + 3), Some(TokenKind::Variable | TokenKind::OpenParen))
            }
            Context::NotAfter(words) => !self.follows(k, words),
            Context::NotFetchOfQuery => !self.fetch_of_query(k),
            // The function's name and its empty parentheses stand between.
            Context::NotPartitionMerge => {
                !(k >= 3
                    && self.kind(k - 1) == Some(TokenKind::CloseParen)
                    && self.kind(k - 2) == Some(TokenKind::OpenParen)
                    && self.follows(k - 3, &["ALTER", "PARTITION", "FUNCTION"]))
            }
            Context::NotPolicyOperation => !self.policy_operation(k),
            Context::Cte => self.starts_cte(k),
            Context::NotDropExists => !self.if_exists_of_drop(k),
        }
    }

    /// Whether the tokens right before token `k` are `words`, all of them in this order.
    fn follows(&self, k: usize, words: &[&str]) -> bool {
        k >= words.len() && words.iter().rev().enumerate().all(|(n, w)| self.word(k - 1 - n, &[w]))
    }

    /// Whether token `k` is the `INSERT`, `UPDATE` or `DELETE` that the predicate of a security
    /// policy blocks (`ADD BLOCK PREDICATE dbo.f(c) ON dbo.t AFTER INSERT`), which may end the
    /// statement. The table before it tells it from `SELECT 1 after INSERT INTO t`: no other
    /// `ON` of a table has an `AFTER` behind it but a trigger's, whose batch is one statement.
    fn policy_operation(&self, k: usize) -> bool {
        k > 1
            && self.word(k, &["INSERT", "UPDATE", "DELETE"])
            && self.word(k - 1, &["AFTER", "BEFORE"])
            && self.name_before(k - 1).is_some_and(|table| table.first > 0 && self.word(table.first - 1, &["ON"]))
    }

    /// Whether token `k` is the last word of an `ALTER` that ends with a word no other statement
    /// ends with: `ALTER AVAILABILITY GROUP ag JOIN` and `ALTER SERVER AUDIT a REMOVE WHERE`.
    fn ends_alter(&self, k: usize) -> bool {
        (k > 1 && self.word(k, &["JOIN"]) && self.follows(k - 1, &["ALTER", "AVAILABILITY", "GROUP"]))
            || (k > 2 && self.word(k, &["WHERE"]) && self.word(k - 1, &["REMOVE"]) && self.follows(k - 2, &["ALTER", "SERVER", "AUDIT"]))
    }

    /// Whether the statement whose verb is token `verb` goes on with the statement word at token
    /// `j`, which would otherwise start the next one. `taken`: it has what it takes once.
    fn goes_on(&self, verb: usize, j: usize, taken: bool) -> bool {
        if self.word(verb, &["ALTER"]) {
            return self.alters(verb, j);
        }
        // What a schema is made with is part of it (`CREATE SCHEMA s CREATE TABLE t (n int) GRANT
        // SELECT ON t TO u`), and SQL Server lets nothing else follow it without a `;`.
        if self.word(verb, &["CREATE"]) {
            return self.word(verb + 1, &["SCHEMA"]) && self.word(j, &["CREATE", "DENY", "GRANT", "REVOKE"]);
        }
        // `UPDATE STATISTICS t` has no `SET`.
        !taken && !self.word(verb + 1, &["STATISTICS"]) && GOES_ON.iter().any(|&(v, words)| self.word(verb, &[v]) && self.word(j, words))
    }

    /// Whether the statement word at token `j` is what the `ALTER` at token `verb` does (`ALTER
    /// TABLE t DROP COLUMN c`), so that the statement goes on with it: whether it stands right
    /// after the name of what is altered, and what may come between ([`ALTER_BEFORE_ACTION`]).
    /// An `ALTER` says there what it does, and could not end before it. A statement word after
    /// that starts the next statement: `ALTER LOGIN l WITH DEFAULT_DATABASE = master DROP TABLE
    /// t`. Checked with SQL Server 2017 to 2025, for each kind of thing they alter.
    fn alters(&self, verb: usize, j: usize) -> bool {
        // Past the words at token `k` and the name after them, if one comes.
        let past = |k: usize, &(words, name): &(&[&str], bool)| {
            let all = words.iter().enumerate().all(|(n, w)| self.word(k + n, &[w]));
            all.then(|| if name { self.past_name(k + words.len()) } else { k + words.len() })
        };
        let kind = ALTER_KINDS.iter().find_map(|kind| past(verb + 1, kind));
        let mut at = kind.unwrap_or_else(|| self.past_name(verb + 2));
        while at < j {
            match ALTER_BEFORE_ACTION.iter().find_map(|between| past(at, between)) {
                Some(next) => at = next,
                None => return false,
            }
        }
        at == j
    }

    /// The token after the name that starts at token `k`, qualified or not (`t`, `dbo.[t]`), or
    /// with parts left out (`db..t`, `.t`).
    fn past_name(&self, k: usize) -> usize {
        let mut end = k;
        loop {
            while self.kind(end) == Some(TokenKind::Dot) {
                end += 1;
            }
            end += 1;
            if self.kind(end) != Some(TokenKind::Dot) {
                return end;
            }
        }
    }

    /// Whether token `k` is the `FETCH` of a query's `OFFSET 5 ROWS FETCH NEXT 5 ROWS ONLY`, not
    /// one that fetches from a cursor: whether the `ROWS` before it ends the count of an
    /// `OFFSET` behind an `ORDER BY`. SQL Server reads every `FETCH` after such a count as the
    /// query's, and every one after a name `rows` as a cursor's (`SELECT 1 AS rows FETCH NEXT
    /// FROM c`). What follows the word does not tell, as a cursor may be named `next` (`SELECT 1
    /// rows FETCH next (SELECT 2)`).
    ///
    /// The count is any expression, so nothing is asked of what stands in it but that no other
    /// statement starts there. The `OFFSET` comes after an operand, where an `ORDER BY` takes no
    /// name: at the start of one it is a name itself (`ORDER BY n, offset - rows`). Checked with
    /// SQL Server 2017 to 2025.
    fn fetch_of_query(&self, k: usize) -> bool {
        let Some(rows) = k.checked_sub(1).filter(|&r| self.word(k, &["FETCH"]) && self.word(r, &["ROW", "ROWS"])) else { return false };
        // `FIRST` and `NEXT` are names there. `may_end` would ask of them whether they follow
        // such a `FETCH`, one before the other as far back as the text has them, of a `*` what
        // stands before it, and of an `ON` whether a join has it, which looks back as this does.
        let operand = |i: usize| !self.op(i, "*") && !self.word(i, &["ON"]) && (self.word(i, &["FIRST", "NEXT"]) || self.may_end(i));
        let mut offset = false;
        for j in self.code.slice(..rows).back() {
            if self.delimiter(j) || self.reserved_start(j) {
                return false;
            }
            if self.word(j, &["ORDER"]) {
                return offset;
            }
            offset = offset || (j > 0 && j + 1 < rows && self.word(j, &["OFFSET"]) && operand(j - 1));
        }
        // It looked back to the start of the level, which is not before the run's.
        self.read(0);
        false
    }

    /// Whether the parenthesis at token `k`, behind the `ORDER BY` of a query, starts the count
    /// of its `OFFSET` or `FETCH`, or opens the arguments of a function that starts it (`OFFSET
    /// (SELECT 1) ROWS`, `OFFSET ISNULL((SELECT 1), 0) ROWS`).
    fn starts_count(&self, k: usize) -> bool {
        let after = |i: usize| i > 0 && (self.word(i - 1, &["OFFSET"]) || (self.word(i - 1, &["FIRST", "NEXT"]) && !self.may_end(i - 1)));
        after(k) || (k > 0 && self.function_name(k - 1) && self.name_before(k).is_some_and(|f| after(f.first)))
    }

    /// Whether token `i` can be a function's name: a quoted name, or a word that is not reserved
    /// but for [`RESERVED_FUNCTIONS`].
    fn function_name(&self, i: usize) -> bool {
        match self.tok(i) {
            Some(t) if t.kind == TokenKind::QuotedIdent => true,
            Some(t) if t.kind == TokenKind::Word => !self.reserved(i) || self.word(i, RESERVED_FUNCTIONS),
            _ => false,
        }
    }

    /// Whether token `k` starts the statement that an `IF` or `WHILE` condition guards. No name
    /// stands alone there, so a `THROW` or a `RECEIVE` is one whatever follows it.
    fn starts_statement(&self, k: usize) -> bool {
        !self.closes_block(k) && (self.control(k) || self.statement_word(k) || self.word(k, &["RECEIVE", "THROW"]))
    }

    /// Whether the parenthesis at token `k` starts a statement of its own: a query in
    /// parentheses (`(SELECT …)`) after a token that can end a statement. SQL Server reads
    /// `SELECT 1 (SELECT 2)` as two statements. After an operator's `ALL` it is the subquery of a
    /// comparison (`> ALL (SELECT …)`), after the `USING` of a `MERGE` its source, and after a
    /// function's name its argument (`ISNULL((SELECT …), 0)`). `verb`: the verb of the statement
    /// it stands in, if known. The count of an `OFFSET (SELECT …) ROWS` reads as one here too:
    /// [`ControlFlow::simple`] knows of the `ORDER BY` before it ([`ControlFlow::starts_count`]).
    fn starts_query(&self, k: usize, verb: Option<usize>) -> bool {
        let mut j = k;
        while self.kind(j) == Some(TokenKind::OpenParen) {
            j += 1;
        }
        j > k
            && self.word(j, &["SELECT"])
            && k > 0
            && self.may_end(k - 1)
            && !(k > 1 && self.word(k - 1, &["ALL"]) && self.kind(k - 2) == Some(TokenKind::Operator))
            && !self.table_source(k - 1, verb)
            && !self.call(k, verb)
    }

    /// Whether the parenthesis at token `k` opens the arguments of a function: it follows a
    /// name, qualified or not, that stands where an operand or a table function does
    /// ([`CALL_AFTER`], [`TABLE_SOURCES`] for the statement whose verb is token `verb`), in a
    /// statement where expressions stand ([`ControlFlow::takes_expressions`]). A reserved word
    /// is a function's name only in [`RESERVED_FUNCTIONS`], and a quoted one that is not
    /// qualified only a table function's: a scalar function of the database needs its schema, and
    /// one of the server's own no quotes (`SELECT [n] (SELECT 2)` is two statements). After a `,`
    /// it may be either, but no argument is a query without parentheses of its own.
    fn call(&self, k: usize, verb: Option<usize>) -> bool {
        if !self.takes_expressions(k, verb) {
            return false;
        }
        // `dbo.f`, `[db].[dbo].[f]`: what stands before the name's first part counts.
        let Some(called) = self.name_before(k).filter(|_| self.function_name(k - 1)) else { return false };
        let Some(before) = called.first.checked_sub(1) else { return false };
        if called.first == k - 1 && self.kind(k - 1) == Some(TokenKind::QuotedIdent) {
            let listed = self.kind(before) == Some(TokenKind::Comma) && self.kind(k + 1) == Some(TokenKind::OpenParen);
            return listed || self.word(before, &["APPLY", "JOIN"]) || self.table_source(before, verb);
        }
        match self.kind(before) {
            Some(TokenKind::Operator) => !self.op(before, "}"),
            Some(TokenKind::Comma | TokenKind::OpenParen) => true,
            Some(TokenKind::Word) => self.word(before, CALL_AFTER) || self.join_condition(before) || self.table_source(before, verb),
            Some(TokenKind::Number | TokenKind::CloseParen) => self.top_count(before),
            _ => false,
        }
    }

    /// Whether an expression can stand at token `k` of the statement whose verb is token `verb`
    /// ([`EXPRESSION_VERBS`]); with no verb, `k` is in an `IF` or `WHILE` condition, which is
    /// one. An `INSERT … EXEC` takes a procedure's arguments after its `EXEC`, as an `EXEC`
    /// does. A statement that starts with an unknown word takes none: in doubt the statement
    /// ends, which runs less, never more.
    fn takes_expressions(&self, k: usize, verb: Option<usize>) -> bool {
        let Some(mut verb) = verb else { return true };
        while self.kind(verb) == Some(TokenKind::OpenParen) {
            verb += 1;
        }
        // `UPDATE STATISTICS t WITH FULLSCAN, NORECOMPUTE` takes options.
        if !self.word(verb, EXPRESSION_VERBS) || self.word(verb + 1, &["STATISTICS"]) {
            return false;
        }
        if !self.word(verb, &["INSERT"]) {
            return true;
        }
        // The `EXEC` of an `INSERT`, outside parentheses (`INSERT INTO a (n) EXEC dbo.p`): the
        // tokens between are read, and their groups pair among themselves.
        let from = (verb + 1).min(k);
        if from < k {
            self.read(from);
            self.read(k - 1);
        }
        let between = self.code.slice(from..k);
        !between.depths().any(|(j, depth)| depth == 0 && between.word(j, &["EXEC", "EXECUTE"]))
    }

    /// Whether token `k` is the `FROM` or `USING` where the statement whose verb is token `verb`
    /// takes a table source ([`TABLE_SOURCES`]). A statement may start with the parentheses of
    /// its query (`(SELECT …) UNION SELECT … FROM`).
    fn table_source(&self, k: usize, verb: Option<usize>) -> bool {
        let Some(mut verb) = verb else { return false };
        while self.kind(verb) == Some(TokenKind::OpenParen) {
            verb += 1;
        }
        TABLE_SOURCES.iter().any(|&(v, word)| self.word(verb, &[v]) && self.word(k, &[word]))
    }

    /// Whether token `k` is the `ON` of a join or of a `MERGE … USING`, whose condition must
    /// follow (`JOIN b ON (SELECT …) = 1`), not the `ON` that ends `SET NOCOUNT ON`. It looks
    /// back at the same depth for the `JOIN` or `USING`, and gives up at a statement word or a
    /// `;`: an `ON` that ends a statement is an option's value after `SET` or `WITH` (`CREATE
    /// DATABASE d WITH DB_CHAINING ON`), so the `JOIN` of an earlier statement never counts.
    fn join_condition(&self, k: usize) -> bool {
        if !self.word(k, &["ON"]) {
            return false;
        }
        // Nothing at or before the last `;` counts, at whatever depth it stands: the look back
        // ends at the `(` of a group around the `ON`, and at the `)` of one that holds that `;`.
        let delimiters = &self.flow.delimiters;
        let before = delimiters.partition_point(|&d| d < self.at + k).checked_sub(1).map(|n| delimiters[n]);
        let after = before.filter(|&d| d >= self.at).map_or(0, |d| d - self.at + 1);
        let level = self.code.slice(after..k);
        let found = level.back().map(|j| after + j).find_map(|j| {
            if self.word(j, &["JOIN", "USING"]) {
                Some(true)
            } else if self.word(j, &["WITH"]) && self.tok(j + 1).is_some_and(|t| t.kind == TokenKind::OpenParen) {
                // A table hint (`JOIN b WITH (NOLOCK) ON`) starts nothing.
                None
            } else if self.reserved_start(j) {
                Some(false)
            } else {
                None
            }
        });
        // The words it stopped at are read; without one, so is all the level back to its `;`,
        // or to the start of the run.
        if found.is_none() {
            self.read(after.saturating_sub(1));
        }
        found.unwrap_or(false)
    }

    /// Whether token `k` is the count of a `TOP`: the number of `TOP 5` or the closing
    /// parenthesis of `TOP (5)`, after which the query's columns or the target must follow
    /// (`SELECT TOP (5) (SELECT 1) AS n FROM a` is one statement).
    fn top_count(&self, k: usize) -> bool {
        match self.kind(k) {
            Some(TokenKind::Number) => k > 0 && self.word(k - 1, &["TOP"]),
            Some(TokenKind::CloseParen) => self.open_of(k).is_some_and(|o| o > 0 && self.word(o - 1, &["TOP"])),
            _ => false,
        }
    }

    /// Whether a statement can end with token `k`: a name, a literal, a variable, a closing
    /// parenthesis, the `*` of all columns, the `}` of an ODBC escape, or a word not in
    /// [`TSQL_NOT_LAST`], unless the word before it says otherwise ([`MAY_END_AFTER`]). The `ON`
    /// of a join, the count of a `TOP` with its `PERCENT` (which ends a `WITH SAMPLE 10
    /// PERCENT`), and the `FIRST` or `NEXT` of a query's `FETCH` cannot.
    fn may_end(&self, k: usize) -> bool {
        let Some(t) = self.tok(k) else { return false };
        match t.kind {
            TokenKind::Word if self.join_condition(k) => false,
            TokenKind::Word if self.policy_operation(k) || self.ends_alter(k) => true,
            TokenKind::Word if self.word(k, &["PERCENT"]) => !(k > 0 && self.top_count(k - 1)),
            TokenKind::Word if self.word(k, &["FIRST", "NEXT"]) => !(k > 0 && self.fetch_of_query(k - 1)),
            TokenKind::Word => {
                let after = MAY_END_AFTER.iter().any(|(w, before)| t.is_word(self.src, &[w]) && k > 0 && self.word(k - 1, before));
                !t.is_word(self.src, TSQL_NOT_LAST) != after
            }
            TokenKind::Number | TokenKind::CloseParen if self.top_count(k) => false,
            TokenKind::QuotedIdent | TokenKind::String | TokenKind::Number | TokenKind::Variable | TokenKind::CloseParen => true,
            // `SELECT t.*`: a `*` after an operand multiplies it, and another must follow.
            TokenKind::Operator if self.op(k, "*") => !(k > 0 && !self.op(k - 1, "*") && self.may_end(k - 1)),
            // The end of an ODBC escape (`{fn NOW()}`).
            TokenKind::Operator => self.op(k, "}"),
            _ => false,
        }
    }

    /// Takes in token `j` of a statement whose parentheses and `CASE`s `depth` counts: the one
    /// depth rule that [`ControlFlow::statement`] and [`ControlFlow::simple`] both read. `verb`:
    /// the statement's verb, where it is known (not in an `IF`'s condition).
    fn step(&self, j: usize, depth: &mut Depth, verb: Option<usize>) -> At {
        match self.kind(j) {
            Some(TokenKind::OpenParen) if depth.parens == 0 && depth.cases == 0 && self.starts_query(j, verb) => At::Query,
            Some(TokenKind::OpenParen) => {
                depth.parens += 1;
                At::Inside
            }
            Some(TokenKind::CloseParen) => {
                depth.parens = depth.parens.saturating_sub(1);
                At::Inside
            }
            _ if depth.parens > 0 => At::Inside,
            Some(TokenKind::Delimiter) => At::Top,
            _ if self.word(j, &["CASE"]) => {
                depth.cases += 1;
                At::Inside
            }
            _ if depth.cases > 0 && self.word(j, &["END"]) => {
                depth.cases -= 1;
                At::Inside
            }
            _ if depth.cases > 0 => At::Inside,
            _ => At::Top,
        }
    }

    /// The first token after `k` that is not a `;`.
    fn past_delimiters(&self, mut k: usize) -> usize {
        while self.delimiter(k) {
            k += 1;
        }
        k
    }

    /// The statements outside any other, each with the `;` that follows it.
    fn units(&self) -> Vec<Unit> {
        let mut out = Vec::new();
        let mut k = 0;
        while k < self.toks.len() {
            if self.delimiter(k) {
                k += 1;
                continue;
            }
            let mut last = self.statement(k);
            let (end, code) = (self.toks[last].end, k..last + 1);
            if self.delimiter(last + 1) {
                last += 1;
            }
            out.push(Unit { sql: self.toks[k].start..end, reach: self.toks[last].end, code });
            k = last + 1;
        }
        out
    }

    /// The statements that the statement starting at token `k` holds, as ranges of token
    /// indices: the statement an `IF` or `WHILE` runs and the one after an `IF`'s `ELSE`, or
    /// the statements of a block, of both blocks of a `TRY … CATCH`. A plain statement holds
    /// none.
    fn held(&self, k: usize) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        if self.opens_block(k) {
            let end = self.block(k);
            self.block_statements(k, end, &mut out);
            let next = self.past_delimiters(end + 1);
            if self.word(end, &["TRY"]) && self.word(next, &["BEGIN"]) && self.word(next + 1, &["CATCH"]) {
                self.block_statements(next, self.block(next), &mut out);
            }
        } else if self.word(k, &["IF", "WHILE"]) && !self.if_exists_of_drop(k) {
            let (body, end) = match self.condition(k) {
                Ok(body) => (Some(body), self.statement(body)),
                Err(end) => (None, end),
            };
            out.extend(body.map(|b| b..end + 1));
            let next = self.past_delimiters(end + 1);
            if self.word(k, &["IF"]) && self.word(next, &["ELSE"]) && self.has(next + 1) {
                out.push(next + 1..self.statement(next + 1) + 1);
            }
        }
        out
    }

    /// The statements of the block whose `BEGIN` is token `k` and whose last token is `last`
    /// ([`ControlFlow::block`]), into `out`: those between its `BEGIN` (with `TRY` or `CATCH`)
    /// and its `END`, which a block still being typed does not have yet.
    fn block_statements(&self, k: usize, last: usize, out: &mut Vec<Range<usize>>) {
        let from = if self.word(k + 1, &["TRY", "CATCH"]) { k + 2 } else { k + 1 };
        let to = if self.closes_block(last) {
            last
        } else if last > k && self.closes_block(last - 1) && self.word(last, &["TRY", "CATCH"]) {
            last - 1
        } else {
            last + 1
        };
        let mut j = from;
        while j < to {
            if self.delimiter(j) {
                j += 1;
                continue;
            }
            let end = self.statement(j).min(to - 1);
            out.push(j..end + 1);
            j = end + 1;
        }
    }

    /// The index of the last token of the statement that starts at token `k`. One still being
    /// typed reaches to the end of the run.
    ///
    /// An `IF` or `WHILE` runs one statement, which may be another `IF` or `WHILE`, as deep as
    /// the text nests them. So this goes down through them in a loop, keeping the ones it is
    /// inside on a stack of its own, and calls nothing that comes back to it: a thread's stack
    /// ends long before a pasted text's nesting does. Where the innermost statement ends, the
    /// `IF` or `WHILE` around it ends too, unless an `IF` has an `ELSE` after it: then it ends
    /// where the statement after the `ELSE` ends, which it goes down through in turn. The end
    /// of each `IF` and `WHILE` is kept, for a run inside this one to take over
    /// ([`ControlFlow::recall`]).
    fn statement(&self, k: usize) -> usize {
        /// An `IF` or `WHILE` whose end is still to be found.
        struct Open {
            /// Its first token.
            at: usize,
            /// It took the `ELSE` after its statement, and ends where the one after it ends.
            after_else: bool,
            /// What was read before it ([`ControlFlow::seen`]), to add what it read to.
            before: Seen,
        }
        let mut open: Vec<Open> = Vec::new();
        let mut k = k;
        'down: loop {
            // Down through what each `IF` and `WHILE` runs to a statement whose end is known.
            let end = loop {
                if let Some(end) = self.recall(k) {
                    break end;
                }
                let before = self.seen.replace(Seen::NONE);
                let end = if self.opens_block(k) {
                    self.block_and_catch(k)
                } else if !self.word(k, &["IF", "WHILE"]) || self.if_exists_of_drop(k) {
                    self.simple(k)
                } else {
                    open.push(Open { at: k, after_else: false, before });
                    match self.condition(k) {
                        Ok(body) => {
                            k = body;
                            continue;
                        }
                        // A condition that comes to no statement ends the `IF` or `WHILE`,
                        // unless an `ELSE` follows.
                        Err(end) => break end,
                    }
                };
                self.seen.set(before.and(self.seen.get()));
                break end;
            };
            // Up through the open ones, each ending where what it runs ends.
            while let Some(o) = open.last_mut() {
                // An `IF` takes the `ELSE` after its statement, also past a `;`.
                if !o.after_else {
                    let next = self.past_delimiters(end + 1);
                    if self.word(o.at, &["IF"]) && self.word(next, &["ELSE"]) && self.has(next + 1) {
                        o.after_else = true;
                        k = next + 1;
                        continue 'down;
                    }
                }
                let before = o.before;
                self.remember(o.at, end);
                self.seen.set(before.and(self.seen.get()));
                open.pop();
            }
            return end;
        }
    }

    /// The end of the `IF` or `WHILE` at token `k` as a run around this one found it, when this
    /// run holds that run's answer: when it lies inside that run and holds every token the
    /// answer read. It then reads the same tokens, the same way, so it would find the same end;
    /// what that answer read counts as read here too.
    fn recall(&self, k: usize) -> Option<usize> {
        // Only those are kept.
        if !self.toks.get(k).is_some_and(|t| t.is_word(self.src, &["IF", "WHILE"])) {
            return None;
        }
        let ends = self.ends?.borrow();
        let found = ends.get(&(self.at + k))?;
        let (first, last) = (self.at, self.at + self.toks.len() - 1);
        let holds = found.run.0 <= first && last <= found.run.1 && first <= found.seen.first && found.seen.last <= last;
        if !holds {
            return None;
        }
        self.seen.set(self.seen.get().and(found.seen));
        Some(found.end - self.at)
    }

    /// Keeps `end` as the end of the `IF` or `WHILE` at token `k`, with what was read to find
    /// it ([`ControlFlow::seen`], since it started).
    fn remember(&self, k: usize, end: usize) {
        let Some(ends) = self.ends else { return };
        self.read(end);
        let found = Found { end: self.at + end, seen: self.seen.get(), run: (self.at, self.at + self.toks.len() - 1) };
        ends.borrow_mut().insert(self.at + k, found);
    }

    /// Where the statement that the `IF` or `WHILE` at token `k` runs starts, when its
    /// condition comes to one; otherwise the index of the condition's last token.
    fn condition(&self, k: usize) -> Result<usize, usize> {
        // The condition runs up to the statement it guards.
        let mut depth = Depth::default();
        let mut j = k + 1;
        while j < self.toks.len() {
            match self.step(j, &mut depth, None) {
                At::Query => return Ok(j),
                At::Inside => {}
                At::Top if self.starts_statement(j) => return Ok(j),
                // Not a form known here: up to what ends a statement.
                At::Top if self.delimiter(j) || self.word(j, &["ELSE"]) || self.closes_block(j) => break,
                At::Top => {}
            }
            j += 1;
        }
        Err(j.saturating_sub(1).max(k))
    }

    /// The last token of the block whose `BEGIN` is token `k`, and of the `BEGIN CATCH … END
    /// CATCH` after it when it is a `BEGIN TRY … END TRY`: the two are one statement.
    fn block_and_catch(&self, k: usize) -> usize {
        let end = self.block(k);
        let next = self.past_delimiters(end + 1);
        if self.word(end, &["TRY"]) && self.word(next, &["BEGIN"]) && self.word(next + 1, &["CATCH"]) { self.block(next) } else { end }
    }

    /// The last token of the block whose `BEGIN` is token `k`, with the `TRY` or `CATCH` of its
    /// `END`: the `END` that brings the count of blocks and `CASE`s opened from `k` on back to
    /// none, which [`Flow`] paired once for the whole text. In a run that ends before that
    /// `END`, the block holds the rest of the run. Counting in the run alone gives the same:
    /// only the run's last token can read otherwise there (an `END` whose `CONVERSATION` lies
    /// past the run closes a block in it), and the block ends at that last token either way.
    fn block(&self, k: usize) -> usize {
        let last = self.toks.len() - 1;
        let blocks = &self.flow.blocks;
        let at = self.at + k;
        self.read(k);
        match blocks.get(blocks.partition_point(|&(open, _)| open < at)) {
            Some(&(open, end)) if open == at && end - self.at <= last => {
                let end = end - self.at;
                self.read(end);
                if self.word(end + 1, &["TRY", "CATCH"]) { end + 1 } else { end }
            }
            _ => {
                self.read(last);
                last
            }
        }
    }

    /// The last token of a statement that holds no other, starting at token `k`: up to its
    /// `;`, an `ELSE` or `END` of the statement around it, a control-of-flow statement, or the
    /// next statement (see [`ControlFlow`]).
    fn simple(&self, k: usize) -> usize {
        if self.label(k) {
            return k + 1;
        }
        // Where the statement's verb is, as far as it decides what may go on: after a common
        // table expression, the statement that uses it.
        let mut verb = k;
        let mut cte = self.word(k, &["WITH"]);
        // What the verb takes once: the query of an `INSERT`, the `SET` of an `UPDATE`.
        let mut taken = false;
        // `REFERENCES` came, so `ON DELETE` and `ON UPDATE` are the actions of a foreign key.
        let mut references = false;
        // `ORDER` came, after whose expressions no name stands: an `OFFSET` is the query's.
        let mut ordered = false;
        // A statement may start with the parenthesis of a query.
        let mut depth = Depth { parens: u32::from(self.kind(k) == Some(TokenKind::OpenParen)), cases: 0 };
        for j in k + 1..self.toks.len() {
            match self.step(j, &mut depth, Some(verb)) {
                // The count of an `OFFSET (SELECT …) ROWS`.
                At::Query if ordered && self.starts_count(j) => depth.parens += 1,
                // The query in parentheses that uses a common table expression (`WITH c AS (…)
                // (SELECT …)`), or that an `INSERT` takes (`INSERT INTO a (n) (SELECT …)`).
                At::Query if cte || (self.word(verb, &["INSERT"]) && !taken) => {
                    depth.parens += 1;
                    cte = false;
                    taken = true;
                }
                At::Query => return j - 1,
                At::Inside => {}
                At::Top if self.delimiter(j) || self.word(j, &["ELSE"]) || self.closes_block(j) || self.control(j) => return j - 1,
                At::Top if self.word(j, &["REFERENCES"]) => references = true,
                At::Top if self.word(j, &["ORDER"]) => ordered = true,
                // `INSERT … VALUES` and `INSERT … DEFAULT VALUES` take no query after them.
                At::Top if self.word(verb, &["INSERT"]) && self.word(j, &["VALUES", "DEFAULT"]) => taken = true,
                At::Top if cte && self.statement_word(j) => {
                    verb = j;
                    cte = false;
                }
                // What follows a cursor's `FOR SELECT` is that query's: its `FROM` takes a table
                // source as a query's does.
                At::Top if self.word(verb, &["DECLARE"]) && self.word(j - 1, &["FOR"]) && self.word(j, &["SELECT"]) => verb = j,
                At::Top if self.label(j) && self.may_end(j - 1) => return j - 1,
                At::Top if self.statement_word(j) && self.may_end(j - 1) => {
                    if !(self.goes_on(verb, j, taken) || (references && self.word(j - 1, &["ON"]) && self.word(j, &["DELETE", "UPDATE"]))) {
                        return j - 1;
                    }
                    taken = true;
                }
                At::Top => {}
            }
        }
        self.toks.len() - 1
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::sql::keywords::MSSQL_RESERVED;
    use crate::sql::{Stmt, tokenize};

    /// Each word that counts anywhere in a statement is one T-SQL reserves, so it is never a
    /// name written without quotes.
    #[test]
    fn statement_words_are_reserved() {
        for w in MSSQL_STATEMENT_WORDS {
            assert!(is_reserved(Dialect::Mssql, w) && !TSQL_NAMES.contains(w), "{w}");
        }
    }

    /// No word that cannot end a statement is one that SQL Server takes as a name without
    /// quotes, which can. This only holds the lists here against each other: that the words
    /// T-SQL reserves are no names but for [`TSQL_NAMES`] is what the server says, which
    /// `tests/tsql_ranges.rs` asks for every word of both. The words that tell a keyword from a
    /// name ([`MAY_END_AFTER`]) are no names either.
    #[test]
    fn words_that_cannot_end_a_statement_are_no_names() {
        for w in TSQL_NOT_LAST.iter().chain(MAY_END_AFTER.iter().flat_map(|(_, before)| *before)) {
            assert!(MSSQL_RESERVED.contains(w) && !TSQL_NAMES.contains(w), "{w}");
        }
        // Each word that only counts as a statement's in some places is one that starts one.
        for (w, _) in STATEMENT_WORD_CONTEXT {
            assert!(*w == "END" || MSSQL_STATEMENT_WORDS.contains(w) || TSQL_STATEMENT_STARTS.contains(w), "{w}");
        }
    }

    /// The statements of each text are exactly those between its `|`.
    fn cuts(texts: &[&str]) {
        for marked in texts {
            let want: Vec<&str> = marked.split('|').map(str::trim).collect();
            assert_eq!(sqls(&want.join(" ")), want, "{marked}");
        }
    }

    /// A word that is a keyword somewhere and a name elsewhere hides no statement after it,
    /// whatever it names, with a comment before or after it too. SQL Server 2022 reads such
    /// texts the same way (`tests/tsql_ranges.rs` has some of each kind).
    #[test]
    fn names_that_are_keywords_elsewhere_end_a_statement() {
        for w in ["apply", "first", "next", "offset", "ties", "using", "rows", "range", "governor", "conversation"] {
            for a in [
                "SELECT 1 AS @", "SELECT 1 @", "SELECT 1 AS [@]", "SELECT a.@", "SELECT 1, n AS /* c */ @", "SELECT * FROM @", "SELECT * FROM a AS @",
                "SELECT * FROM a @", "SELECT n FROM a ORDER BY @", "DELETE FROM @", "DROP TABLE a, dbo.@", "GRANT SELECT ON a TO @", "FETCH NEXT FROM @",
                "FETCH @", "EXEC @", "GOTO @",
            ] {
                let a = a.replace('@', w);
                for b in ["SELECT 2", "DELETE FROM t", "FETCH NEXT FROM c", "RECONFIGURE", "MERGE range USING t ON 1 = 1 WHEN MATCHED THEN DELETE"] {
                    assert_eq!(sqls(&format!("{a} {b}")), [a.as_str(), b]);
                    assert_eq!(sqls(&format!("{a}\n-- note\n{b}")), [a.clone(), format!("-- note\n{b}")]);
                }
            }
            for a in ["SELECT 1 AS @", "SELECT 1 @", "SELECT 1 /* c */ @", "DROP TABLE a, @", "FETCH @", "EXEC @"] {
                let a = a.replace('@', w);
                assert_eq!(sqls(&format!("{a} (SELECT 2)")), [a.as_str(), "(SELECT 2)"]);
            }
        }
        cuts(&[
            "SELECT 1 AS dump | SELECT 2",
            "SELECT 1 AS load | (SELECT 2)",
            // What only looks like the count of an `OFFSET`, and the cursor's `FETCH` after it.
            "SELECT offset - 1 rows | FETCH next | (SELECT 2)",
            "SELECT 2 * offset - 1 rows | FETCH next | SELECT 2",
            "SELECT TOP 5 offset - 1 rows | FETCH next",
            "SELECT dbo.offset (1) rows | FETCH next",
            "SELECT 1 offset | (SELECT 2 AS rows) ORDER BY rows | FETCH next",
            "SELECT * FROM a offset CROSS JOIN (SELECT 1 AS n) rows | FETCH next",
            "SELECT n FROM a ORDER BY n OFFSET 1 ROWS | UPDATE t SET n = 1 FROM t rows | FETCH NEXT FROM c",
            "GRANT SELECT ON offset TO rows | FETCH NEXT FROM c",
            // The words before the action of an `ALTER`, and what follows it.
            "ALTER RESOURCE GOVERNOR WITH (CLASSIFIER_FUNCTION = NULL) | RECONFIGURE",
            "ALTER RESOURCE GOVERNOR RECONFIGURE | DROP TABLE t",
            "ALTER PARTITION FUNCTION pf () MERGE RANGE (1) | ALTER TABLE t ADD n int",
            "UPDATE STATISTICS a WITH SAMPLE 10 PERCENT | SELECT 2",
            "BEGIN SELECT CASE WHEN 1 = 1 THEN 1 END conversation END | DELETE FROM t",
        ]);
    }

    /// The same words as keywords: what they belong to stays one statement.
    #[test]
    fn keywords_that_are_names_elsewhere_keep_a_statement_whole() {
        cuts(&[
            "SELECT n FROM a ORDER BY n OFFSET 0 ROWS FETCH NEXT 5 ROWS ONLY",
            "SELECT n FROM a ORDER BY next OFFSET (@p - 1) * 5 ROWS FETCH NEXT @p + 1 ROWS ONLY",
            "SELECT n FROM a ORDER BY offset OFFSET (SELECT 1) ROW FETCH FIRST (SELECT 1) ROW ONLY",
            "SELECT n FROM a ORDER BY load DESC OFFSET (SELECT 1) * 2 + 1 ROWS /* c */ FETCH /* c */ NEXT (SELECT 1) ROWS ONLY",
            "SELECT n FROM a ORDER BY n OFFSET CASE WHEN @p > 1 THEN dbo.f(@p) ELSE 0 END ROWS FETCH NEXT CAST((SELECT 1) AS int) ROWS ONLY",
            "INSERT INTO b SELECT n FROM a ORDER BY n OFFSET ISNULL((SELECT 1), 0) ROWS FETCH NEXT dbo.f((SELECT 1)) ROWS ONLY",
            // Still being typed.
            "SELECT n FROM a ORDER BY n OFFSET 5 ROWS FETCH",
            "SELECT n FROM a ORDER BY n OFFSET 5 ROWS FETCH NEXT",
            "SELECT * FROM a CROSS APPLY (SELECT 1 AS x) b OUTER /* c */ APPLY ((SELECT 1 AS x) UNION (SELECT 2)) c",
            "SELECT * FROM a CROSS APPLY apply((SELECT 1)) x",
            "SELECT TOP 5 WITH TIES (SELECT 1) AS n FROM a ORDER BY n",
            "SELECT TOP (5) PERCENT (SELECT 1) AS n FROM a",
            "MERGE t USING (SELECT 1 AS id) AS s ON t.id = s.id WHEN MATCHED THEN DELETE",
            "MERGE range USING ((SELECT 1 AS id) UNION ALL (SELECT 2)) AS s ON range.id = s.id WHEN MATCHED THEN DELETE",
            "WITH c AS (SELECT 1 AS id) MERGE t USING (SELECT id FROM c) AS s ON t.id = s.id WHEN MATCHED THEN DELETE",
            "FETCH NEXT FROM c INTO @x",
            "FETCH FIRST FROM next",
            "ALTER RESOURCE GOVERNOR RECONFIGURE",
            "ALTER PARTITION FUNCTION pf () MERGE RANGE (10)",
            "ALTER PARTITION SCHEME ps NEXT USED fg",
            "SELECT CAST((SELECT 1) AS int)",
        ]);
        // Protect sees no other statement in them, inside parentheses either.
        for sql in [
            "SELECT * FROM (SELECT n FROM a ORDER BY n OFFSET @p * 2 ROWS FETCH NEXT 1 ROWS ONLY) x",
            "SELECT n FROM a ORDER BY rows OFFSET (SELECT 1) ROWS FETCH FIRST 1 ROW ONLY",
        ] {
            assert!(crate::sql::is_plain_read(Dialect::Mssql, sql), "{sql}");
        }
        for sql in ["SELECT 1 AS governor RECONFIGURE", "SELECT 1 rows FETCH NEXT FROM c", "SELECT 1 AS first RECEIVE * FROM q"] {
            assert!(!crate::sql::is_plain_read(Dialect::Mssql, sql), "{sql}");
        }
    }

    /// The texts whose statements SQL Server was asked for (`tests/tsql_ranges.rs`).
    mod known {
        include!("../../tests/tsql_known/mod.rs");
    }

    /// Fails with every text whose answer is not the one wanted, not only the first. What is
    /// known of them is told apart in the tests below, one property each, so that a wrong one
    /// shows as itself: a text may have the right number of statements and still be cut in the
    /// wrong place, or call a read a write.
    fn all_as_wanted(wrong: Vec<String>) {
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn known_texts_are_cut_where_the_server_cuts_them() {
        let wrong = known::known().into_iter().filter_map(|k| {
            let text = k.text(" ");
            let got = sqls(&text);
            (got != k.statements).then(|| format!("{}\n    {}", k.text(" | "), got.join(" | ")))
        });
        all_as_wanted(wrong.collect());
    }

    /// The statements are joined by one blank, so every position is in one, at its start or at
    /// its end.
    #[test]
    fn known_texts_have_one_statement_at_every_position() {
        let mut wrong = Vec::new();
        for k in known::known() {
            let text = k.text(" ");
            let mut start = 0;
            for s in &k.statements {
                let end = start + s.len();
                if let Some(caret) = (start..=end).find(|&c| crate::sql::statement_at(Dialect::Mssql, &text, c) != Some(start..end)) {
                    let got = crate::sql::statement_at(Dialect::Mssql, &text, caret).map_or("", |r| &text[r]);
                    wrong.push(format!("{}\n    at {caret}: {got}", k.text(" | ")));
                }
                start = end + 1;
            }
        }
        all_as_wanted(wrong);
    }

    #[test]
    fn known_texts_have_that_many_statements() {
        let wrong = known::known().into_iter().filter_map(|k| {
            let got = crate::query::outline(crate::driver::Engine::Mssql, &k.text(" ")).count;
            (got != k.runs()).then(|| format!("{}\n    {got}, not {}", k.text(" | "), k.runs()))
        });
        all_as_wanted(wrong.collect());
    }

    #[test]
    fn known_texts_have_that_many_writes() {
        let wrong = known::known().into_iter().filter_map(|k| {
            let got = crate::query::outline(crate::driver::Engine::Mssql, &k.text(" ")).writes;
            (got != k.writes).then(|| format!("{}\n    {got}, not {}", k.text(" | "), k.writes))
        });
        all_as_wanted(wrong.collect());
    }

    #[test]
    fn known_texts_are_plain_reads_or_not() {
        let wrong = known::known().into_iter().filter_map(|k| {
            let got = crate::sql::is_plain_read(Dialect::Mssql, &k.text(" "));
            (got != (k.writes == 0)).then(|| format!("{}\n    {got}", k.text(" | ")))
        });
        all_as_wanted(wrong.collect());
    }

    /// `THROW` and `RECEIVE` start a statement where nothing else can stand, whatever follows
    /// them: at the start, after a `;`, in a block and behind a condition.
    #[test]
    fn words_that_are_names_start_statements_too() {
        for sql in ["THROW", "THROW 50001, 'x', 1", "RECEIVE n FROM q", "RECEIVE TOP (1) @x = n FROM q", "SEND ON CONVERSATION @h (N'x')"] {
            assert_eq!(sqls(&format!("SELECT 1; {sql}; SELECT 2")), ["SELECT 1", sql, "SELECT 2"]);
            for around in ["IF @x = 1 #", "IF @x = 1 SELECT 1 ELSE #", "IF @x = 1 # ELSE SELECT 1", "BEGIN SELECT 1; # END", "WHILE @x = 1 #"] {
                let text = around.replace('#', sql);
                let script = Script::new(Dialect::Mssql, &text);
                let held = script.statements().next().map(|s| s.held()).unwrap_or_default();
                assert!(held.iter().any(|h| &text[h.range()] == sql), "{text}");
                assert_eq!(script.statements().count(), 1, "{text}");
                assert!(!crate::sql::is_plain_read(Dialect::Mssql, &text), "{text}");
            }
        }
        // No server that Kvero knows parses these any more, but none is a read either.
        for sql in ["DUMP DATABASE d TO DISK = 'x'", "LOAD DATABASE d FROM DISK = 'x'", "DUMP TRANSACTION d WITH NO_LOG"] {
            assert_eq!(sqls(&format!("SELECT 1 {sql}")), ["SELECT 1", sql]);
            assert!(!crate::sql::is_plain_read(Dialect::Mssql, sql), "{sql}");
            assert!(!crate::sql::is_plain_read(Dialect::Mssql, &format!("SELECT 1 {sql}")), "{sql}");
        }
    }

    /// The ODBC escape that runs a procedure is no read, and `call` is a name elsewhere. The
    /// server test cannot ask for it: sqlcmd turns it into an `EXEC` on its own.
    #[test]
    fn an_odbc_call_is_no_read() {
        for sql in ["SELECT 1 {call p}", "SELECT 1 { CALL p(1) }", "SELECT {fn NOW()} {call p} SELECT 2", "SELECT 1 {? = call p}", "{call p}"] {
            assert!(!crate::sql::is_plain_read(Dialect::Mssql, sql), "{sql}");
            assert_eq!(crate::query::outline(crate::driver::Engine::Mssql, sql).writes, 1, "{sql}");
        }
        // Azure Synapse's `COPY` is told by its `INTO`.
        assert!(!crate::sql::is_plain_read(Dialect::Mssql, "SELECT 1 COPY INTO t FROM 'x'"));
        for sql in ["SELECT {fn NOW()} call", "SELECT call FROM a WHERE n = call", "SELECT {d '2020-01-01'} AS call"] {
            assert!(crate::sql::is_plain_read(Dialect::Mssql, sql), "{sql}");
        }
    }

    /// Telling a query's `FETCH` from a cursor's looks back over one count, not over the ones
    /// before it, and asks nothing that comes back to it: a text of nothing but such counts is
    /// read in a moment, on a small stack.
    #[test]
    fn many_counts_in_a_row() {
        let started = Instant::now();
        let texts = [
            "OFFSET 1 ROWS FETCH NEXT ",
            "FETCH next offset 1 rows ",
            "ORDER BY 1 OFFSET (SELECT 1) ROWS FETCH FIRST (SELECT 1) ",
            "ORDER BY 1 OFFSET 2 * CASE WHEN 1 = 1 THEN 1 END ROWS FETCH NEXT 1 ",
            ", 2 * * offset rows ",
            "JOIN b ON offset rows ",
            "ALTER TABLE t WITH CHECK ADD c int ",
        ];
        let cut = move || {
            for piece in texts {
                let text = format!("SELECT 1 {}", piece.repeat(LEVELS / 16));
                assert!(Script::new(Dialect::Mssql, &text).statements().count() > 0);
                crate::sql::is_plain_read(Dialect::Mssql, &text);
            }
        };
        std::thread::Builder::new().stack_size(256 << 10).spawn(cut).expect("a thread").join().expect("no overflow, no panic");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    /// What Protect counts as a statement other than a query, with the words T-SQL does not
    /// reserve, which are names elsewhere.
    #[test]
    fn statements_other_than_queries() {
        fn starts(sql: &str) -> Vec<&str> {
            let toks: Vec<Token> = tokenize(Dialect::Mssql, sql).into_iter().filter(|t| !t.kind.is_trivia()).collect();
            let buf = CodeBuf::new(sql, &toks);
            let flow = Flow::new(buf.code());
            let rule = ControlFlow::new(buf.code(), &flow, 0, None);
            (0..toks.len()).filter(|&k| rule.starts_other_statement(k)).map(|k| toks[k].text(sql)).collect()
        }
        assert_eq!(starts("SELECT 1 RECEIVE * FROM q"), ["RECEIVE"]);
        assert_eq!(starts("SELECT 1 SEND ON CONVERSATION @h (N'x')"), ["SEND"]);
        assert_eq!(starts("SELECT 1 THROW 50001, 'x', 1"), ["THROW"]);
        assert_eq!(starts("SELECT 1 KILL 52"), ["KILL"]);
        assert!(starts("SELECT receive, send, throw FROM q WHERE n IN (SELECT 1)").is_empty());
        assert!(starts("SELECT n AS throw FROM a ORDER BY n OFFSET 1 ROWS FETCH NEXT 1 ROWS ONLY").is_empty());
        assert!(starts("WITH c AS (SELECT 1 AS n) SELECT * FROM c WITH (NOLOCK)").is_empty());
    }

    /// The statements of a text as T-SQL cuts them, with or without `;` between them: each
    /// with the comment on the line before it (the text's first line too), without its `;`,
    /// in every `GO` batch. A comment after a statement on its line goes with neither.
    #[test]
    fn statements_with_and_without_semicolons() {
        assert_eq!(sqls("SELECT * FROM a SELECT * FROM b"), ["SELECT * FROM a", "SELECT * FROM b"]);
        assert_eq!(sqls("SELECT * FROM a; SELECT * FROM b;"), ["SELECT * FROM a", "SELECT * FROM b"]);
        let text = "-- a\nSELECT 1; -- after one\n-- b\nSELECT 2\nGO\n-- c\nIF @x = 1 SELECT 3 ELSE SELECT 4";
        assert_eq!(sqls(text), ["-- a\nSELECT 1", "-- b\nSELECT 2", "-- c\nIF @x = 1 SELECT 3 ELSE SELECT 4"]);
        assert_eq!(Script::new(Dialect::Mssql, text).statements().count(), 3);
        assert!(sqls("-- nothing\nGO\n\nGO").is_empty());
    }

    /// The statements of a text as the [`Script`] has them in SQL Server.
    fn sqls(text: &str) -> Vec<&str> {
        Script::new(Dialect::Mssql, text).statements().map(|s| &text[s.range()]).collect()
    }

    /// Q19: the script's statements are T-SQL's, not its pieces, so a pass that reads a
    /// statement's head sees each verb (B24 and B25 read the piece's first one only). A block
    /// is one statement with the `;` inside it, and a batch that defines a routine is one up to
    /// its `GO`, as Ctrl+Enter sends them.
    #[test]
    fn statements_are_tsql_statements() {
        let verbs = |text: &str| -> Vec<String> {
            Script::new(Dialect::Mssql, text).statements().map(|s| s.head().verb().unwrap_or("").to_ascii_uppercase()).collect()
        };
        assert_eq!(verbs("UPDATE a SET n = 1\nDELETE FROM b"), ["UPDATE", "DELETE"]);
        assert_eq!(verbs("SELECT 1\nSET LANGUAGE French"), ["SELECT", "SET"]);
        let text = "IF @x = 1\nBEGIN\n UPDATE a SET n = 1;\n UPDATE b SET n = 2;\nEND;\nSELECT 3";
        assert_eq!(sqls(text), ["IF @x = 1\nBEGIN\n UPDATE a SET n = 1;\n UPDATE b SET n = 2;\nEND", "SELECT 3"]);
        let script = Script::new(Dialect::Mssql, text);
        let block = script.statements().next().unwrap();
        assert_eq!(block.reach(), text.find("END;").unwrap() + 4);
        assert_eq!(block.tokens().first().map(|t| t.text(text)), Some("IF"));
        assert_eq!(block.tokens().last().map(|t| t.text(text)), Some("END"));
        let routine = "-- archive\nCREATE PROCEDURE p AS\nUPDATE a SET n = 1;\nDELETE FROM b\nGO\nSELECT 1";
        assert_eq!(sqls(routine), ["-- archive\nCREATE PROCEDURE p AS\nUPDATE a SET n = 1;\nDELETE FROM b", "SELECT 1"]);
        // A `;` outside parentheses ends a statement in a `CASE` too, as it ends the piece.
        assert_eq!(sqls("SELECT CASE WHEN 1 = 1 THEN 1; RECEIVE * FROM q; END"), ["SELECT CASE WHEN 1 = 1 THEN 1", "RECEIVE * FROM q", "END"]);
        assert_eq!(sqls("SELECT (CASE WHEN 1 = 1 THEN 1 END); SELECT 2"), ["SELECT (CASE WHEN 1 = 1 THEN 1 END)", "SELECT 2"]);
    }

    /// What an `IF`, a `WHILE` and a block hold, at every depth; a plain statement holds none.
    #[test]
    fn statements_hold_statements() {
        fn held(text: &str) -> Vec<String> {
            fn walk(s: &Stmt, depth: usize, out: &mut Vec<String>) {
                for h in s.held() {
                    out.push(format!("{depth}:{}", h.sql()));
                    walk(&h, depth + 1, out);
                }
            }
            let mut out = Vec::new();
            for s in Script::new(Dialect::Mssql, text).statements() {
                walk(&s, 1, &mut out);
            }
            out
        }
        assert_eq!(held("IF OBJECT_ID('t') IS NULL CREATE TABLE t (n int)"), ["1:CREATE TABLE t (n int)"]);
        assert_eq!(held("IF @x = 1 SELECT 1; ELSE SET LANGUAGE French"), ["1:SELECT 1", "1:SET LANGUAGE French"]);
        assert_eq!(held("IF EXISTS (SELECT 1 FROM a) DROP TABLE a"), ["1:DROP TABLE a"]);
        assert_eq!(
            held("WHILE @i < 3\nBEGIN\n SET @i += 1;\n IF @i = 2 BEGIN ALTER TABLE a ADD m int; END\nEND"),
            [
                "1:BEGIN\n SET @i += 1;\n IF @i = 2 BEGIN ALTER TABLE a ADD m int; END\nEND",
                "2:SET @i += 1",
                "2:IF @i = 2 BEGIN ALTER TABLE a ADD m int; END",
                "3:BEGIN ALTER TABLE a ADD m int; END",
                "4:ALTER TABLE a ADD m int"
            ]
        );
        assert_eq!(held("BEGIN TRY\n DROP TABLE a\nEND TRY\nBEGIN CATCH\n CREATE TABLE a (n int)\nEND CATCH"), ["1:DROP TABLE a", "1:CREATE TABLE a (n int)"]);
        // Still being typed: what is there so far.
        assert_eq!(held("IF @x = 1 BEGIN DROP TABLE a; CREATE"), ["1:BEGIN DROP TABLE a; CREATE", "2:DROP TABLE a", "2:CREATE"]);
        assert!(held("DROP TABLE IF EXISTS a").is_empty());
        assert!(held("BEGIN TRAN; UPDATE a SET n = 1; COMMIT").is_empty());
        assert!(held("SELECT CASE WHEN 1 = 1 THEN 1 END").is_empty());
        // Elsewhere no statement holds another outside a routine's body.
        assert!(Script::new(Dialect::Mysql, "CREATE PROCEDURE p() BEGIN DROP TABLE a; END").statements().all(|s| s.held().is_empty()));
    }

    /// How deep the texts of the tests below nest: far deeper than a thread's stack has room
    /// for a frame per level, and deep enough that reading every level again for each level
    /// around it would take hours.
    const LEVELS: usize = 100_000;

    /// What the statement of one level of a [`nested`] text holds ([`Stmt::held`]): its own
    /// statements and the next level's, in order.
    struct Level {
        held: Vec<Range<usize>>,
        /// Which of them is the next level's.
        next: usize,
    }

    /// A text `levels` deep: level `i` is made by `forms[i % forms.len()]`, what opens it and
    /// what closes it, with the next level between, and `inner` at the bottom. A level's own
    /// statements are written between `|`. With the text, what each level holds.
    fn nested(levels: usize, forms: &[(&str, &str)], inner: &str) -> (String, Vec<Level>) {
        // Appends `marked` without its `|`, and the ranges it marked to `own`.
        fn push(text: &mut String, marked: &str, own: &mut Vec<Range<usize>>) {
            for (n, part) in marked.split('|').enumerate() {
                if n % 2 == 1 {
                    own.push(text.len()..text.len() + part.len());
                }
                text.push_str(part);
            }
        }
        let form = |i: usize| forms[i % forms.len()];
        let mut text = String::new();
        let (mut starts, mut before, mut after, mut ends) = (Vec::new(), Vec::new(), vec![Vec::new(); levels], vec![0; levels + 1]);
        for i in 0..levels {
            starts.push(text.len());
            let mut own = Vec::new();
            push(&mut text, form(i).0, &mut own);
            before.push(own);
        }
        starts.push(text.len());
        text.push_str(inner);
        ends[levels] = text.len();
        for i in (0..levels).rev() {
            push(&mut text, form(i).1, &mut after[i]);
            ends[i] = text.len();
        }
        let levels = (0..levels)
            .map(|i| {
                let mut held = before[i].clone();
                held.push(starts[i + 1]..ends[i + 1]);
                held.extend(after[i].iter().cloned());
                Level { held, next: before[i].len() }
            })
            .collect();
        (text, levels)
    }

    /// Cuts a text that [`nested`] made, `LEVELS` deep, into its statements and walks down
    /// through what each level holds, every level checked, down to `inner`, which holds none;
    /// then Protect's count walks all the levels again and finds the statements that run, `runs`
    /// of them. On a thread with a small stack (256 KiB, an eighth of a test thread's, and a
    /// debug build's frames are large), in a time that a slow machine meets in a debug build
    /// too. Reading every level again for each level around it took hours at this depth.
    fn cut_and_walk(forms: &[(&str, &str)], inner: &'static str, runs: impl FnOnce(&[Level]) -> usize) {
        let (text, levels) = nested(LEVELS, forms, inner);
        let runs = runs(&levels);
        let walk = move || {
            let started = Instant::now();
            let script = Script::new(Dialect::Mssql, &text);
            let top: Vec<Stmt> = script.statements().collect();
            assert_eq!((top.len(), top[0].range()), (1, 0..text.len()));
            let mut at = top[0];
            for (depth, level) in levels.iter().enumerate() {
                let held = at.held();
                assert_eq!(held.iter().map(Stmt::range).collect::<Vec<_>>(), level.held, "level {depth}");
                at = held[level.next];
            }
            assert_eq!((at.sql(), at.held().len()), (inner, 0));
            assert_eq!(crate::sql::tally(&script).statements, runs);
            started.elapsed()
        };
        let took = std::thread::Builder::new().stack_size(256 << 10).spawn(walk).expect("a thread").join().expect("no overflow, no panic");
        assert!(took < Duration::from_secs(10), "{LEVELS} levels took {took:?}");
    }

    /// SQL-X2: an `IF` nested in an `IF` without `BEGIN`. The rule went down one frame per
    /// level: cutting the text overflowed a 256 KiB stack at 800 levels, a debug build's.
    /// Reading every level again for each level around it, walking 4,000 levels took seven
    /// seconds, and Protect's count as long again.
    #[test]
    fn deep_if_without_begin() {
        cut_and_walk(&[("IF @x = 1 ", "")], "SELECT 1", |_| 1);
    }

    /// SQL-X2: an `ELSE IF` chain, each `IF` with a statement of its own. Cutting it overflowed
    /// a 256 KiB stack at 1,450 levels; walking 4,000 levels took 22 seconds.
    #[test]
    fn long_else_if_chain() {
        cut_and_walk(&[("IF @x = 1 |SELECT 1| ELSE ", "")], "SELECT 2", |_| LEVELS + 1);
    }

    /// SQL-X2: `BEGIN … END` nested in `BEGIN … END`. Finding a block's `END` was a loop, but
    /// each level walked to it again: 4,000 levels took six and a half seconds.
    #[test]
    fn deep_blocks() {
        cut_and_walk(&[("BEGIN ", " END")], "SELECT 1", |_| 1);
    }

    /// SQL-X2: a `WHILE` nested in a `WHILE` without `BEGIN`. Cutting it overflowed a 256 KiB
    /// stack at 800 levels; walking 4,000 levels took six seconds.
    #[test]
    fn deep_while_without_begin() {
        cut_and_walk(&[("WHILE @i < 3 ", "")], "SET @i += 1", |_| 1);
    }

    /// SQL-X2: all of them in each other, with an `ELSE` after the statement an `IF` runs, a
    /// block with a statement of its own and a `;`, and `TRY … CATCH`. An `IF` without `ELSE` is
    /// never right inside one with an `ELSE` after it, which it would take. Walking 4,000 levels
    /// took seven seconds.
    #[test]
    fn everything_nested_in_everything() {
        let forms = [
            ("IF @x = 1 ", ""),
            ("BEGIN ", " END"),
            ("IF @y = 1 ", " ELSE |SELECT 3|"),
            ("WHILE @i < 3 ", ""),
            ("IF @z = 1 |SELECT 4| ELSE ", ""),
            ("BEGIN |PRINT 'x'|; ", "; END"),
            ("BEGIN TRY ", " END TRY BEGIN CATCH |SELECT 2| END CATCH"),
        ];
        // The innermost statement, and each level's own.
        cut_and_walk(&forms, "DROP TABLE #t", |levels| 1 + levels.iter().map(|l| l.held.len() - 1).sum::<usize>());
    }

    /// The ends that [`Stmt::held`] keeps for the levels below ([`Flow`]) are only a cache: on
    /// random T-SQL, every level, asked top down and then all again, holds what the rule finds
    /// without them. A token the rule reads without [`ControlFlow::read`] noting it would let a
    /// level take over an end it must not, and fail this.
    #[test]
    fn kept_ends_never_change_an_answer() {
        const PIECES: &[&str] = &[
            "IF @a = 1 ",
            "IF EXISTS (SELECT 1) ",
            "ELSE ",
            "ELSE IF @b = 2 ",
            "WHILE @i < 3 ",
            "BEGIN ",
            "END ",
            "BEGIN TRY ",
            "END TRY ",
            "BEGIN CATCH ",
            "END CATCH ",
            "BEGIN TRAN ",
            "END CONVERSATION @h ",
            "CASE WHEN @a = 1 THEN 2 END ",
            "SELECT 1 ",
            "SELECT a FROM t JOIN u ON (SELECT 1) = 1 ",
            "UPDATE t SET a = 1 ",
            "INSERT INTO t (a) ",
            "EXEC p ",
            "(SELECT 2) ",
            "DROP TABLE IF EXISTS #t ",
            "SET NOCOUNT ON ",
            "ORDER BY offset ",
            "OFFSET (SELECT 1) ROWS ",
            "offset - 1 rows ",
            "FETCH NEXT (SELECT 1) ROWS ONLY ",
            "FETCH next ",
            "MERGE t USING (SELECT 1) s ON 1 = 1 ",
            "ALTER RESOURCE GOVERNOR ",
            "RECONFIGURE ",
            "ALTER TABLE t ALTER COLUMN ",
            "ALTER INDEX i ON ",
            "DROP c ",
            "ADD SIGNATURE TO p BY CERTIFICATE c ",
            "CREATE SCHEMA s ",
            "UPDATE STATISTICS t ",
            "ON t AFTER INSERT ",
            "SELECT 2 * ",
            "[f]((SELECT 1)) ",
            "load ",
            "WITH c AS (SELECT 1) ",
            "l: ",
            "RECEIVE ",
            "THROW ",
            "; ",
            "(",
            ")",
            "\nGO\n",
            "-- c\n",
        ];
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        for round in 0..5_000 {
            let text: String = (0..below(60)).map(|_| PIECES[below(PIECES.len())]).collect();
            let script = Script::new(Dialect::Mssql, &text);
            // Where statement `s`'s code tokens stand among the script's.
            let code = |s: &Stmt| {
                let first = script.code().partition_point(|t| t.start < s.tokens()[0].start);
                first..first + s.tokens().len()
            };
            for pass in ["first", "again"] {
                let mut open: Vec<Stmt> = script.statements().collect();
                while let Some(s) = open.pop() {
                    let r = code(&s);
                    let kept = held(&script, r.clone());
                    let fresh = ControlFlow::new(script.paired().slice(r.clone()), script.flow(), r.start, None).held(0);
                    assert_eq!(kept, fresh, "round {round}, {pass} pass, statement {:?} of {text:?}", s.sql());
                    open.extend(s.held());
                }
            }
        }
    }
}
