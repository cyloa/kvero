//! ssh_config's `Match` lines, judged as `match_cfg_line` in OpenSSH's `readconf.c` judges
//! them, for the criteria this client can know: `all`, `host`, `originalhost`, `user`,
//! `localuser`, and `canonical` and `final` as they are without `CanonicalizeHostname`
//! (true only in the second pass that a `Match final` asks for). The others (`exec`,
//! `tagged`, `localnetwork`, `version`, `sessiontype`, `command`) depend on what only `ssh`
//! knows or would run, so a line with one of them is [`Verdict::Unknown`] unless a criterion
//! this client can judge already rules it out, as `ssh` does not run an `exec` after a
//! criterion that failed.

use crate::pattern;

/// The criteria of one `Match` line, as written after the keyword.
#[derive(Clone, Debug)]
pub(super) struct MatchLine {
    /// The line as written, for the error texts.
    pub text: String,
    pub line: usize,
    args: Vec<String>,
}

/// What `Match` criteria are judged against.
pub(super) struct Facts<'a> {
    /// The host for `host`: in the first pass the `HostName` met so far with its `%h`
    /// expanded, else the name connected to; in the second pass the final host name, in lower
    /// case.
    pub host: &'a str,
    /// The name as the profile gives it, for `originalhost`.
    pub original_host: &'a str,
    /// The remote user so far: the profile's, else a `User` met so far, else the local user.
    pub user: &'a str,
    pub local_user: &'a str,
    /// Whether this is the second pass, which `Match final` asks for.
    pub final_pass: bool,
}

/// Whether a `Match` line holds for a connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Applies,
    DoesNot,
    /// This client cannot tell, for the reason given ("it runs a command", …).
    Unknown(String),
}

/// The criteria that take an argument and may be written `name=argument` (OpenSSH 10).
const WITH_ARGUMENT: [&str; 10] = ["host", "originalhost", "user", "localuser", "localnetwork", "version", "tagged", "command", "sessiontype", "exec"];

impl MatchLine {
    /// The `Match` line `text`, number `line`, whose criteria are `args`.
    pub fn new(text: &str, args: Vec<String>, line: usize) -> MatchLine {
        MatchLine { text: text.trim().to_owned(), line, args }
    }

    /// Whether the line asks for a second pass: it has `final` without `!`, which counts
    /// whatever the other criteria say, as in `ssh`. A `final` that is the argument of
    /// another criterion (`exec final`) is not one.
    pub fn wants_final_pass(&self) -> bool {
        let mut args = self.args.iter();
        while let Some(raw) = args.next() {
            let (negate, attr) = match raw.strip_prefix('!') {
                Some(a) => (true, a),
                None => (false, raw.as_str()),
            };
            if attr.eq_ignore_ascii_case("all") {
                return false;
            }
            if attr.eq_ignore_ascii_case("final") {
                if !negate {
                    return true;
                }
            } else if !attr.eq_ignore_ascii_case("canonical") && !attr.contains('=') {
                args.next();
            }
        }
        false
    }

    /// Judges the line. Every criterion has to hold (several on one line are ANDed); `!`
    /// before a criterion negates it. A line `ssh` refuses ("Bad Match condition") is
    /// unknown, so it never holds options this client cannot do without.
    pub fn judge(&self, f: &Facts) -> Verdict {
        let mut result = true;
        let mut unknown: Option<String> = None;
        let mut attributes = 0;
        let mut args = self.args.iter();
        let bad = |why: String| Verdict::Unknown(format!("ssh refuses the line: {why}"));
        while let Some(raw) = args.next() {
            let (negate, attr) = match raw.strip_prefix('!') {
                Some(a) => (true, a),
                None => (false, raw.as_str()),
            };
            if attr.eq_ignore_ascii_case("all") {
                // `all` stands alone; `ssh` lets one criterion before it pass, and then
                // stops there.
                if attributes > 1 || args.next().is_some() {
                    return bad("\"all\" cannot be combined with other criteria".to_owned());
                }
                return verdict(result && !negate, unknown);
            }
            attributes += 1;
            if attr.eq_ignore_ascii_case("canonical") || attr.eq_ignore_ascii_case("final") {
                result &= f.final_pass != negate;
                continue;
            }
            let split = attr.split_once('=').filter(|(name, _)| WITH_ARGUMENT.iter().any(|w| w.eq_ignore_ascii_case(name)));
            let (name, arg) = match split {
                Some((name, arg)) => (name, arg),
                None => match args.next() {
                    Some(arg) => (attr, arg.as_str()),
                    None => return bad(format!("\"{attr}\" needs an argument")),
                },
            };
            if arg.is_empty() {
                return bad(format!("\"{name}\" needs an argument"));
            }
            let holds = match name.to_ascii_lowercase().as_str() {
                "host" => host_matches(f.host, arg),
                "originalhost" => host_matches(f.original_host, arg),
                "user" => list_matches(f.user, arg),
                "localuser" => list_matches(f.local_user, arg),
                "exec" => {
                    unknown.get_or_insert_with(|| "it runs a command (exec)".to_owned());
                    continue;
                }
                other @ ("localnetwork" | "version" | "tagged" | "command" | "sessiontype") => {
                    unknown.get_or_insert_with(|| format!("it depends on what only ssh knows ({other})"));
                    continue;
                }
                other => return bad(format!("\"{other}\" is no Match criterion")),
            };
            result &= holds != negate;
        }
        if attributes == 0 {
            return bad("it has no criteria".to_owned());
        }
        verdict(result, unknown)
    }
}

/// The verdict of a line whose judged criteria come to `result`, with `unknown` saying why
/// one of the others cannot be judged: a criterion that fails decides it.
fn verdict(result: bool, unknown: Option<String>) -> Verdict {
    match (result, unknown) {
        (false, _) => Verdict::DoesNot,
        (true, Some(why)) => Verdict::Unknown(why),
        (true, None) => Verdict::Applies,
    }
}

/// `match_hostname`: the comma-separated patterns against the host, whatever the case.
fn host_matches(host: &str, list: &str) -> bool {
    pattern::match_list(list.split(','), host, true)
}

/// `match_pattern_list` without folding case, as `ssh` matches user names.
fn list_matches(name: &str, list: &str) -> bool {
    pattern::match_list(list.split(','), name, false)
}
