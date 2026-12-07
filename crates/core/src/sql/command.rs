//! What the app does for a mysql client command, which it never sends as written: the client
//! runs these itself (`\u db`, `status`, `\W`, `source f`), and the server would reject them.
//! The app talks to the server through its own driver, so it does what a GUI can sensibly do
//! in the client's place: it switches the database as the client does, stops a run where the
//! client stops reading, and leaves the rest out with a message that says so. It never runs a
//! local program or reads a local file because SQL text asks it to. Compared with `mysql
//! --force -vvv` and the server's general log on MySQL 8.4.

/// A mysql client command, as the app carries it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientCommand {
    /// `\u db`: the client switches the database, and so does the app, by sending `USE` for
    /// it ([`ClientCommand::sql`]) as a statement of its own, which the session and the schema
    /// tree follow as they follow a `USE db;` typed out.
    Use(String),
    /// `\q`, `quit`, `exit`: the client stops reading the script there, so Run all stops there.
    Quit { name: String },
    /// A command that is not sent, and why ([`NotSent`]); `name` as written (`\W`, `status`).
    NotSent { name: String, why: NotSent },
}

/// Why a mysql client command was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// It changes only the client's own display or files (`\W`, `status`, `pager`, `tee`,
    /// `prompt`), or the client's connection (`connect`, `\x`), which the app has its own of.
    Client,
    /// `system` and `\!` run a local program, which SQL text never makes the app do.
    Program,
    /// `source` and `\.` read a local file, which SQL text never makes the app do.
    File,
    /// `charset` and `\C` change the connection's character set. The driver reads every
    /// result as UTF-8, so the connection stays utf8mb4.
    Charset,
    /// `\u` without a database name, which the client refuses too.
    NoDatabase,
}

impl ClientCommand {
    /// The command whose text (its name and argument, as the lexer cut them) is `text`, or
    /// `None` for `\d`, which only sets the delimiter and has no step of its own. `delimiter`:
    /// the one in effect, which the text of a command inside a statement ends with (`\u db;`)
    /// and which is no part of its argument.
    pub(crate) fn parse(text: &str, delimiter: &str) -> Option<ClientCommand> {
        let text = text.trim();
        let text = text.strip_suffix(delimiter).unwrap_or(text);
        let (name, arg) = if text.starts_with('\\') {
            text.split_at(text.char_indices().nth(2).map_or(text.len(), |(i, _)| i))
        } else {
            text.split_at(text.find(char::is_whitespace).unwrap_or(text.len()))
        };
        let lower = name.to_ascii_lowercase();
        let not_sent = |why| Some(ClientCommand::NotSent { name: name.to_string(), why });
        match (name, lower.as_str()) {
            ("\\d", _) => None,
            ("\\u", _) => match database_name(arg) {
                Some(db) => Some(ClientCommand::Use(db)),
                None => not_sent(NotSent::NoDatabase),
            },
            ("\\q", _) | (_, "quit" | "exit") => Some(ClientCommand::Quit { name: name.to_string() }),
            ("\\!", _) | (_, "system") => not_sent(NotSent::Program),
            ("\\.", _) | (_, "source") => not_sent(NotSent::File),
            ("\\C", _) | (_, "charset") => not_sent(NotSent::Charset),
            _ => not_sent(NotSent::Client),
        }
    }

    /// What is sent to the server in its place: `USE` for `\u db`, nothing for the others.
    pub fn sql(&self) -> Option<String> {
        match self {
            ClientCommand::Use(db) => Some(format!("USE `{}`", db.replace('`', "``"))),
            _ => None,
        }
    }

    /// Whether the run stops at it.
    pub fn quits(&self) -> bool {
        matches!(self, ClientCommand::Quit { .. })
    }

    /// The line the run's messages show for it, if it is not sent: one plain sentence.
    pub fn message(&self) -> Option<String> {
        let (name, why) = match self {
            ClientCommand::Use(_) => return None,
            ClientCommand::Quit { name } => {
                return Some(format!("`{name}` is a mysql client command that ends the script; nothing after it was run."));
            }
            ClientCommand::NotSent { name, why } => (name, why),
        };
        let rest = match why {
            NotSent::Client => "",
            NotSent::Program => ", and no program was run",
            NotSent::File => ", and no file was read",
            NotSent::Charset => ": the connection stays utf8mb4, which results are read in",
            NotSent::NoDatabase => ": it needs a database name",
        };
        Some(format!("`{name}` is a mysql client command; it was not sent{rest}."))
    }
}

/// The database name of a `\u`, read as the mysql client reads it: the first word, or what a
/// quote (`'`, `"`, `` ` ``) holds, a backslash taking the character after it as it is.
fn database_name(arg: &str) -> Option<String> {
    let mut chars = arg.trim_start().chars().peekable();
    let quote = chars.next_if(|c| matches!(c, '\'' | '"' | '`'));
    let mut name = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.extend(chars.next()),
            c if Some(c) == quote => break,
            c if quote.is_none() && c.is_whitespace() => break,
            c => name.push(c),
        }
    }
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each command's meaning, and the database name read as the client reads it.
    #[test]
    fn commands_and_what_they_mean() {
        let use_ = |db: &str| Some(ClientCommand::Use(db.into()));
        let not_sent = |name: &str, why| Some(ClientCommand::NotSent { name: name.into(), why });
        let cases: &[(&str, &str, Option<ClientCommand>)] = &[
            ("\\u shop", ";", use_("shop")),
            ("\\u shop;", ";", use_("shop")),
            ("\\u   shop   ;", ";", use_("shop")),
            ("\\u shop//", "//", use_("shop")),
            ("\\u `my shop`", ";", use_("my shop")),
            ("\\u 'a''b'", ";", use_("a")),
            ("\\u sh\\op", ";", use_("shop")),
            ("\\u shop extra", ";", use_("shop")),
            ("\\u", ";", not_sent("\\u", NotSent::NoDatabase)),
            ("\\u ;", ";", not_sent("\\u", NotSent::NoDatabase)),
            ("\\q", ";", Some(ClientCommand::Quit { name: "\\q".into() })),
            ("Quit", ";", Some(ClientCommand::Quit { name: "Quit".into() })),
            ("exit", ";", Some(ClientCommand::Quit { name: "exit".into() })),
            ("\\! ls", ";", not_sent("\\!", NotSent::Program)),
            ("system ls -l", ";", not_sent("system", NotSent::Program)),
            ("\\. /tmp/x.sql", ";", not_sent("\\.", NotSent::File)),
            ("source /tmp/x.sql", ";", not_sent("source", NotSent::File)),
            ("\\C utf8mb4", ";", not_sent("\\C", NotSent::Charset)),
            ("charset latin1", ";", not_sent("charset", NotSent::Charset)),
            ("\\W", ";", not_sent("\\W", NotSent::Client)),
            ("Warnings", ";", not_sent("Warnings", NotSent::Client)),
            ("tee /tmp/out -- all", ";", not_sent("tee", NotSent::Client)),
            ("\\x", ";", not_sent("\\x", NotSent::Client)),
            ("\\d //", ";", None),
        ];
        for (text, delimiter, want) in cases {
            assert_eq!(&ClientCommand::parse(text, delimiter), want, "{text:?}");
        }
    }

    /// What is sent for `\u`, quoted as MySQL needs, and the plain line for the others.
    #[test]
    fn what_is_sent_and_said() {
        assert_eq!(ClientCommand::Use("shop".into()).sql().as_deref(), Some("USE `shop`"));
        assert_eq!(ClientCommand::Use("a`b".into()).sql().as_deref(), Some("USE `a``b`"));
        assert_eq!(ClientCommand::Use("shop".into()).message(), None);
        let said = |text: &str| ClientCommand::parse(text, ";").and_then(|c| c.message());
        assert_eq!(said("\\W").as_deref(), Some("`\\W` is a mysql client command; it was not sent."));
        assert_eq!(said("status").as_deref(), Some("`status` is a mysql client command; it was not sent."));
        assert_eq!(said("\\! ls").as_deref(), Some("`\\!` is a mysql client command; it was not sent, and no program was run."));
        assert_eq!(said("source f").as_deref(), Some("`source` is a mysql client command; it was not sent, and no file was read."));
        assert_eq!(
            said("charset latin1").as_deref(),
            Some("`charset` is a mysql client command; it was not sent: the connection stays utf8mb4, which results are read in.")
        );
        assert_eq!(said("\\q").as_deref(), Some("`\\q` is a mysql client command that ends the script; nothing after it was run."));
        assert!(ClientCommand::parse("quit", ";").unwrap().quits());
        assert_eq!(ClientCommand::parse("\\W", ";").unwrap().sql(), None);
    }
}
