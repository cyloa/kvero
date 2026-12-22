//! `.sql` files (PLAN section 10), and `.kql` files of a KQL tab: Ctrl+O opens one and Ctrl+S
//! saves the tab's text to its file, asking for a path the first time (Ctrl+Shift+S always
//! asks). A file opens whatever its extension (`.kql`, Kusto's own `.csl`, or any text), on the
//! tab's connection; a name saved without one gets the tab's language's, [`extension`]. The path is typed into a prompt
//! where Tab completes it from the folder's entries, as a shell does: the one match in full, or
//! as far as several matches agree, listing them under the field. With nothing left to
//! complete Tab goes on, to Browse… ([`crate::browse`]). While nothing is typed, the prompt that
//! opens a file lists the files opened or saved last under the field.
//!
//! These are the user's own files, not customer data the app keeps: saving writes a temporary
//! file beside the old one and renames it over it, so a full disk or a crash leaves the old
//! file whole, and the file keeps the permissions it had.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use kvero_core::driver::Language;
use kvero_engine::TabId;
use kvero_platform::paths::NewFile;
use kvero_platform::picker::{FileType, Purpose, Request};
use kvero_ui::widgets::form::Form;
use kvero_ui::widgets::form_dialog::{FormDialog, Note, NoteColor, Pick};
use kvero_ui::widgets::{ButtonKind, Host, Input, Ui};
use kvero_ui::window::{Key, NamedKey};

use crate::browse::{BROWSE, Chosen, browse_hint, is_browse_key, query_files, starts_at};
use crate::panel::{ModalReply, form_overlay};

/// Matches listed under the field at most, and files opened or saved last.
pub const LISTED: usize = 8;

/// What the prompt's path is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathPurpose {
    Open,
    /// Saving tab's text.
    Save(TabId),
    /// Saving the picture of the chart of a result of the tab, named by its key, the one that
    /// showed when the prompt opened (the chart's menu's Save picture).
    Picture(TabId, crate::results::ResultKey, PictureFormat),
}

/// The kind of file a chart's picture is saved as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    /// The pixels as drawn.
    Png,
    /// The chart as shapes and text, which scale and edit (the chart widget's own drawing).
    Svg,
}

impl PictureFormat {
    pub fn extension(self) -> &'static str {
        match self {
            PictureFormat::Png => "png",
            PictureFormat::Svg => "svg",
        }
    }
}

/// What a button of the path prompt asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathButton {
    Cancel,
    /// Open, or Save.
    Go,
    /// The system's file dialog.
    Browse,
    /// The file at this place of those opened or saved last.
    Recent(usize),
}

/// The path prompt.
pub struct PathPrompt {
    dialog: FormDialog<PathButton>,
    pub purpose: PathPurpose,
    field: PathField,
    /// What saving adds to a name without an extension, the tab's language's.
    extension: &'static str,
    language: Language,
    /// What the field held when the prompt opened, while which the files used last show.
    start: String,
    /// The files opened or saved last, the latest first (opening only).
    recent: Vec<PathBuf>,
    /// Browse… is there.
    browse: bool,
    /// The file the system's dialog put into the field.
    chosen: Option<Chosen>,
}

/// A form's field for a file's path, as the path prompt and the export dialog have one: Tab in
/// it completes the path from its folder's entries ([`complete`]) and lists the matches under
/// it, where a problem with the path is said too.
#[derive(Clone, Copy, Debug)]
pub struct PathField {
    field: usize,
    /// Whether the list under the field also says how many matches it leaves out, and that
    /// nothing matched. The path prompt says both; the export dialog lists only the first.
    tells_all: bool,
}

impl PathField {
    /// Adds the field, labelled "File", with `path` in it.
    pub fn add<B: Copy>(f: &mut Form<B>, path: &str, tells_all: bool) -> PathField {
        PathField { field: f.add_text("File", path), tells_all }
    }

    /// The field's number in its form.
    pub fn field(self) -> usize {
        self.field
    }

    /// Tab while the field has the keyboard completes the path ([`PathField::complete`]).
    /// Whether `input` was that and did something: with nothing left to add and nothing new to
    /// say, Tab goes on to the next control, as in every form.
    pub fn tab<B: Copy>(self, d: &mut FormDialog<B>, input: &Input, base: &Path) -> bool {
        if !is_plain_tab(input) || d.form.focused_field() != Some(self.field) {
            return false;
        }
        let was = (self.text(d), d.notes.clone());
        self.complete(d, base);
        (self.text(d), &d.notes) != (was.0, &was.1)
    }

    /// The path as typed.
    pub fn text<B: Copy>(self, d: &FormDialog<B>) -> String {
        d.form.value(self.field)
    }

    pub fn set_text<B: Copy>(self, d: &mut FormDialog<B>, text: &str) {
        d.form.set_value(self.field, text);
    }

    /// The field takes the keyboard, the caret at the end of the path.
    pub fn focus_end<B: Copy>(self, d: &mut FormDialog<B>, host: &mut dyn Host) {
        d.form.focus_field(host, self.field);
        self.caret_to_end(d);
    }

    fn caret_to_end<B: Copy>(self, d: &mut FormDialog<B>) {
        let f = d.form.field_input(self.field);
        let end = f.end();
        f.set_cursor(end);
    }

    /// Tab in the field: completes the path, relative to `base`, and lists the matches when
    /// there are several.
    pub fn complete<B: Copy>(self, d: &mut FormDialog<B>, base: &Path) {
        let v = self.text(d);
        let (done, matches) = complete(&v, base);
        if done != v {
            self.set_text(d, &done);
            self.caret_to_end(d);
        }
        d.notes.clear();
        if matches.len() > 1 {
            let mut shown: Vec<String> = matches.iter().take(LISTED).cloned().collect();
            if self.tells_all && matches.len() > LISTED {
                shown.push(format!("and {} more", matches.len() - LISTED));
            }
            d.notes.push(Note { text: shown.join("   "), color: NoteColor::Dim });
        } else if self.tells_all && matches.is_empty() && done == v && !v.is_empty() && !base.join(expand(&v)).exists() {
            d.notes.push(Note { text: "Nothing here starts like that".into(), color: NoteColor::Dim });
        }
    }

    /// Says what went wrong under the field.
    pub fn problem<B: Copy>(d: &mut FormDialog<B>, text: &str) {
        d.notes = said(Some(text), true);
    }
}

/// Whether `input` is Tab without a modifier: in a path field, it completes the path.
pub fn is_plain_tab(input: &Input) -> bool {
    matches!(input, Input::Key(k) if k.key == Key::Named(NamedKey::Tab) && !k.mods.shift_key() && !k.mods.control_key() && !k.mods.alt_key())
}

/// What tells a version of a file on disk at a glance: its modification time and size. An edit
/// that keeps the size within the file system's timestamp resolution keeps it too, and so does
/// a tool that sets the time back (`touch -r`, a restore), so it is not enough alone: a file is
/// compared by a hash of its bytes as well ([`Seen`]).
pub type Stamp = (SystemTime, u64);

/// The file's stamp now; `None` when it is not there (or cannot be looked at).
pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// A hash of a file's bytes, to tell apart two versions with one stamp. It is FNV-1a, written
/// out here so that it stays the same from one build to the next: the session keeps it. Two
/// texts of one length that differ in a single byte never have the same hash.
pub fn digest(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// The version of a file last read or written here (a tab's file, `connections.toml`): the
/// file's stamp after that, and the hash of the bytes read or written. The hash is of our own
/// bytes, so someone else's edit between our write and the stamp taken after it still tells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub stamp: Option<Stamp>,
    /// `None` when the bytes are not known: a tab's session saved before they were kept, or a
    /// file that could not be read ([`Seen::read`]).
    pub digest: Option<u64>,
}

impl Seen {
    /// `bytes` were just read from `path`, or written there.
    pub fn of(path: &Path, bytes: &[u8]) -> Seen {
        Seen { stamp: stamp(path), digest: Some(digest(bytes)) }
    }

    /// The file at `path` as it is now, read whole for its hash: none when it cannot be read or
    /// is not there. The stamp is taken before the read, so an edit in between makes it differ
    /// from the file, and the next check reads the file again.
    pub fn read(path: &Path) -> Seen {
        let stamp = stamp(path);
        Seen { stamp, digest: std::fs::read(path).ok().map(|bytes| digest(&bytes)) }
    }

    /// Whether the file at `path` is no longer this version (or is gone). Another stamp says
    /// so at once; the same stamp is checked by reading the file and comparing its hash. That
    /// read costs what reading the file costs, but the check runs only before the tab's text
    /// is saved over the file (a save writes it whole anyway) and once per tab when the session
    /// comes back; nothing looks at the file in between. `connections.toml`, which is small, is
    /// checked when the window gets the focus and before the profiles are saved.
    pub fn changed(&self, path: &Path) -> bool {
        let now = stamp(path);
        if now != self.stamp {
            return true;
        }
        match (now, self.digest) {
            (Some(_), Some(d)) => std::fs::read(path).map_or(true, |bytes| digest(&bytes) != d),
            _ => false,
        }
    }
}

/// The line break a file uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    fn text(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
            LineEnding::Cr => "\r",
        }
    }
}

/// How a file holds its text besides the text itself: a byte order mark, and its line breaks.
/// The editor works with `\n` only and without the mark; the tab keeps what the file had, so a
/// save of a one-character edit changes that character, not every line of the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFormat {
    pub bom: bool,
    /// The line break used most often: that of every line when the file has one kind only, and
    /// of the lines a save adds when it has several.
    pub line_ending: LineEnding,
    /// For a file whose lines end in more than one way: its lines as last read or written, with
    /// their breaks, so a save gives each line it kept its own break.
    mixed: Option<Mixed>,
}

/// The lines of a file with mixed line breaks, and the break after each (all but the last).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Mixed {
    lines: Vec<String>,
    breaks: Vec<LineEnding>,
}

/// The most cells the line matching of a save works through (their lengths take 4 bytes each);
/// past that, the changed lines are paired in order instead.
const MATCH_CELLS: usize = 1 << 22;

impl FileFormat {
    /// The format of a file's bytes: the mark if it starts with one, the line break used most
    /// often (`\n` when there is none, or on a tie), and when there are several kinds (and the
    /// text is UTF-8), every line with its own.
    pub fn of(bytes: &[u8]) -> FileFormat {
        let bom = bytes.starts_with(BOM);
        let body = if bom { &bytes[BOM.len()..] } else { bytes };
        let (mut starts, mut breaks) = (vec![0], Vec::new());
        let mut i = 0;
        while i < body.len() {
            let found = match body[i] {
                b'\r' if body.get(i + 1) == Some(&b'\n') => LineEnding::CrLf,
                b'\r' => LineEnding::Cr,
                b'\n' => LineEnding::Lf,
                _ => {
                    i += 1;
                    continue;
                }
            };
            breaks.push(found);
            i += found.text().len();
            starts.push(i);
        }
        let count = |e: LineEnding| breaks.iter().filter(|b| **b == e).count();
        let (lf, crlf, cr) = (count(LineEnding::Lf), count(LineEnding::CrLf), count(LineEnding::Cr));
        let line_ending = if crlf > lf && crlf >= cr {
            LineEnding::CrLf
        } else if cr > lf && cr > crlf {
            LineEnding::Cr
        } else {
            LineEnding::Lf
        };
        let kinds = [lf, crlf, cr].iter().filter(|n| **n > 0).count();
        // Breaks are ASCII, so the lines of UTF-8 text are UTF-8 too.
        let mixed = (kinds > 1 && std::str::from_utf8(body).is_ok()).then(|| {
            // Line k runs from its start to its break, the last one to the end.
            let end = |k: usize| breaks.get(k).map_or(body.len(), |b| starts[k + 1] - b.text().len());
            let lines = (0..starts.len()).map(|k| String::from_utf8_lossy(&body[starts[k]..end(k)]).into_owned()).collect();
            Mixed { lines, breaks: breaks.clone() }
        });
        FileFormat { bom, line_ending, mixed }
    }

    /// The bytes of the editor's `text` (lines broken with `\n`) as a file of this format.
    pub fn encode(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() + 3);
        if self.bom {
            out.extend_from_slice(BOM);
        }
        match (&self.mixed, self.line_ending) {
            (None, LineEnding::Lf) => out.extend_from_slice(text.as_bytes()),
            (None, other) => out.extend_from_slice(text.replace('\n', other.text()).as_bytes()),
            (Some(m), _) => {
                let lines: Vec<&str> = text.split('\n').collect();
                let breaks = m.breaks_for(&lines, self.line_ending);
                for (k, line) in lines.iter().enumerate() {
                    out.extend_from_slice(line.as_bytes());
                    if let Some(b) = breaks.get(k) {
                        out.extend_from_slice(b.text().as_bytes());
                    }
                }
            }
        }
        out
    }
}

impl Mixed {
    /// The break after each of `new`'s lines but the last. The editor has the text with `\n`
    /// only, so its lines are matched against the file's: a line kept (the longest common
    /// sequence of lines) keeps its break, a changed line in place of another takes that one's,
    /// and a line added gets `added`, the break used most.
    fn breaks_for(&self, new: &[&str], added: LineEnding) -> Vec<LineEnding> {
        let old = &self.lines;
        // The file's last line has no break: one kept but no longer last gets `added`.
        let old_break = |i: usize| self.breaks.get(i).copied().unwrap_or(added);
        let mut out = vec![added; new.len()];
        // Most edits leave the start and the end alone: those match without the table.
        let same_start = old.iter().zip(new).take_while(|(o, n)| o.as_str() == **n).count();
        let same_end = old[same_start..].iter().rev().zip(new[same_start..].iter().rev()).take_while(|(o, n)| o.as_str() == **n).count();
        for (k, b) in out.iter_mut().enumerate().take(same_start) {
            *b = old_break(k);
        }
        for k in 0..same_end {
            out[new.len() - 1 - k] = old_break(old.len() - 1 - k);
        }
        let (o_end, n_end) = (old.len() - same_end, new.len() - same_end);
        let (o, n) = (&old[same_start..o_end], &new[same_start..n_end]);
        // Between two matched lines, the old lines and the new ones there pair up in order.
        // The matched lines end with a pair past both ends, so the gap after the last is paired too.
        let (mut oi, mut ni) = (0, 0);
        for (a, b) in common_lines(o, n).into_iter().chain(std::iter::once((o.len(), n.len()))) {
            for t in 0..(b - ni).min(a - oi) {
                out[same_start + ni + t] = old_break(same_start + oi + t);
            }
            if b < n.len() {
                out[same_start + b] = old_break(same_start + a);
            }
            (oi, ni) = (a + 1, b + 1);
        }
        out.truncate(new.len().saturating_sub(1));
        out
    }
}

/// The pairs (old index, new index) of a longest common sequence of lines, in order; none when
/// the table would be larger than [`MATCH_CELLS`].
fn common_lines(old: &[String], new: &[&str]) -> Vec<(usize, usize)> {
    let (h, w) = (old.len(), new.len());
    if h == 0 || w == 0 || (h + 1).saturating_mul(w + 1) > MATCH_CELLS {
        return Vec::new();
    }
    // `len[i][j]`: the longest common sequence of `old[i..]` and `new[j..]`.
    let at = |i: usize, j: usize| i * (w + 1) + j;
    let mut len = vec![0u32; (h + 1) * (w + 1)];
    for i in (0..h).rev() {
        for j in (0..w).rev() {
            len[at(i, j)] = if old[i] == new[j] { len[at(i + 1, j + 1)] + 1 } else { len[at(i + 1, j)].max(len[at(i, j + 1)]) };
        }
    }
    let (mut i, mut j, mut pairs) = (0, 0, Vec::new());
    while i < h && j < w {
        if old[i] == new[j] {
            pairs.push((i, j));
            (i, j) = (i + 1, j + 1);
        } else if len[at(i + 1, j)] >= len[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// The extension saving adds to a name without one: `kql` for a tab's KQL (Azure Monitor Logs),
/// `sql` for its SQL.
pub fn extension(language: Language) -> &'static str {
    match language {
        Language::Kql => "kql",
        Language::Sql => "sql",
    }
}

/// The UTF-8 byte order mark.
const BOM: &[u8] = b"\xef\xbb\xbf";

/// Reads a query file (`.sql`, `.kql`, any text) as text, how the file holds it, and the version
/// read. A leading byte
/// order mark (SSMS writes one) is not part of the text: sent to a server it would be part of
/// the first statement. Line breaks come as `\n`, as the editor has them.
pub fn read_sql(path: &Path) -> std::io::Result<(String, FileFormat, Seen)> {
    let bytes = std::fs::read(path)?;
    let format = FileFormat::of(&bytes);
    let seen = Seen::of(path, &bytes);
    let body = if format.bom { bytes[BOM.len()..].to_vec() } else { bytes };
    let text = String::from_utf8(body).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"))?;
    let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text };
    Ok((text, format, seen))
}

/// The format of the file at `path` as it is now, or the plain one when it cannot be read.
pub fn format_of(path: &Path) -> FileFormat {
    std::fs::read(path).map(|b| FileFormat::of(&b)).unwrap_or_default()
}

/// Writes `text` to `path` in `format` through a temporary file in the same folder, renamed
/// over the old file once it is complete and on disk; the format of what it wrote, which the
/// tab keeps for its next save, and the version it wrote. Each save has a temporary file of
/// its own (`.<name>.<process>-<n>.kvero-save`, see [`kvero_platform::paths::replace`]), so two
/// windows saving at once never write into one. A file that is there keeps its permissions, and
/// a new one gets the usual ones; through a symbolic link, also one whose file is not there yet,
/// the file it points to is written and the link stays.
pub fn write_atomically(path: &Path, text: &str, format: &FileFormat) -> std::io::Result<(FileFormat, Seen)> {
    let bytes = format.encode(text);
    kvero_platform::paths::replace(path, &bytes, NewFile::LikeExisting)?;
    Ok((FileFormat::of(&bytes), Seen::of(path, &bytes)))
}

/// `path` with `~` at its start meaning the home folder.
pub fn expand(path: &str) -> PathBuf {
    if path == "~" || path.starts_with("~/") { kvero_platform::paths::expand_tilde(path) } else { PathBuf::from(path) }
}

/// Completes `input` from the entries of its folder: the completed text, and the matches when
/// there are several. Folders end in `/`; hidden entries match only a prefix starting with `.`.
/// `base` is the folder a relative path starts from.
pub fn complete(input: &str, base: &Path) -> (String, Vec<String>) {
    let cut = input.rfind('/').map_or(0, |i| i + 1);
    let (dir_part, prefix) = input.split_at(cut);
    let dir = if dir_part.is_empty() { base.to_path_buf() } else { base.join(expand(dir_part)) };
    let Ok(entries) = std::fs::read_dir(&dir) else { return (input.to_string(), Vec::new()) };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) {
                return None;
            }
            let is_dir = e.file_type().is_ok_and(|t| t.is_dir()) || e.path().is_dir();
            Some(if is_dir { format!("{name}/") } else { name })
        })
        .collect();
    names.sort();
    match names.as_slice() {
        [] => (input.to_string(), Vec::new()),
        [one] => (format!("{dir_part}{one}"), Vec::new()),
        many => {
            // As far as every match agrees.
            let first = &many[0];
            let mut common = first.len();
            for n in &many[1..] {
                common = common.min(first.bytes().zip(n.bytes()).take_while(|(a, b)| a == b).count());
            }
            while !first.is_char_boundary(common) {
                common -= 1;
            }
            (format!("{dir_part}{}", &first[..common.max(prefix.len())]), many.to_vec())
        }
    }
}

/// The notes of a path's form that say `text`, or nothing.
pub fn said(text: Option<&str>, error: bool) -> Vec<Note> {
    let color = if error { NoteColor::Bad } else { NoteColor::Plain };
    text.map(|t| Note { text: t.to_string(), color }).into_iter().collect()
}

/// A path the way the prompt shows it: under the home folder as `~/…`.
pub fn display(path: &Path) -> String {
    let home = kvero_platform::paths::expand_tilde("~");
    match path.strip_prefix(&home) {
        Ok(rest) if home.as_os_str().len() > 1 => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

impl PathPrompt {
    /// The prompt, with `path` in its field, for a tab whose text is in `language`: a name
    /// saved without an extension gets that language's.
    pub fn new(purpose: PathPurpose, path: &str, language: Language) -> PathPrompt {
        let mut f = Form::new();
        let field = PathField::add(&mut f, path, true);
        f.add_button("Cancel", ButtonKind::Normal, PathButton::Cancel);
        f.add_button(if purpose == PathPurpose::Open { "Open" } else { "Save" }, ButtonKind::Primary, PathButton::Go);
        let kind = if language == Language::Kql { "KQL" } else { "SQL" };
        let extension = if let PathPurpose::Picture(_, _, f) = purpose { f.extension() } else { extension(language) };
        let (title, message, go) = match purpose {
            PathPurpose::Open => (format!("Open a {kind} file"), "It opens in a new tab on this tab's connection.".to_string(), "opens"),
            PathPurpose::Save(_) => (format!("Save the tab as a {kind} file"), format!(".{extension} is added when the name has no extension."), "saves"),
            PathPurpose::Picture(_, _, PictureFormat::Png) => {
                ("Save the chart as a picture".to_string(), "As drawn, in a PNG file: .png is added when the name has no extension.".to_string(), "saves")
            }
            PathPurpose::Picture(_, _, PictureFormat::Svg) => {
                ("Save the chart as SVG".to_string(), "As shapes and text, which scale: .svg is added when the name has no extension.".to_string(), "saves")
            }
        };
        let mut dialog = FormDialog::new(&title, &message, f);
        dialog.keys = vec![("Tab".into(), "completes the path".into()), ("Enter".into(), go.into())];
        dialog.width = 560.0;
        PathPrompt { dialog, purpose, field, extension, language, start: path.to_string(), recent: Vec::new(), browse: false, chosen: None }
    }

    /// Adds Browse… beside the field: this system has a file dialog.
    pub fn offer_browse(&mut self) {
        self.browse = true;
        self.dialog.form.add_side_button(self.field.field(), BROWSE, PathButton::Browse);
        // Three keys share the footer with the buttons, so Tab's is said in a word.
        let go = self.dialog.keys.pop();
        self.dialog.keys = vec![("Tab".into(), "completes".into()), browse_hint()];
        self.dialog.keys.extend(go);
    }

    /// Lists `files` under the field for as long as nothing is typed into it.
    pub fn offer_recent(&mut self, files: Vec<PathBuf>) {
        self.recent = files;
        self.recent_follow();
    }

    /// The files used last show while the field is empty or still holds what it started with.
    fn recent_follow(&mut self) {
        let text = self.text();
        let wanted = !self.recent.is_empty() && (text.trim().is_empty() || text == self.start);
        if wanted == !self.dialog.picks().is_empty() {
            return;
        }
        let rows = self.recent.iter().enumerate().filter(|_| wanted).map(|(i, f)| Pick {
            text: f.file_name().unwrap_or(f.as_os_str()).to_string_lossy().into_owned(),
            detail: f.parent().map(display).unwrap_or_default(),
            value: PathButton::Recent(i),
        });
        self.dialog.set_picks("Opened or saved last", rows.collect());
    }

    /// Input; what the window does about it. Tab in the field completes the path.
    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input, base: &Path) -> ModalReply<PathButton> {
        if self.browse && is_browse_key(input) {
            return ModalReply::Act(PathButton::Browse);
        }
        let reply = if self.field.tab(&mut self.dialog, input, base) {
            ModalReply::Redraw(true)
        } else {
            ModalReply::of_form(self.dialog.handle(ui, host, input), PathButton::Cancel)
        };
        self.recent_follow();
        reply
    }

    /// The system's dialog for this prompt: for a file to open, or one to save as with the name
    /// the field has.
    pub fn request(&self, base: &Path) -> Request {
        let (folder, name) = starts_at(&self.text(), base);
        let (purpose, title, types) = match self.purpose {
            PathPurpose::Open => (Purpose::Open, self.dialog.title.clone(), query_files(self.language)),
            PathPurpose::Save(_) => (Purpose::Save, self.dialog.title.clone(), query_files(self.language).into_iter().take(1).collect()),
            PathPurpose::Picture(_, _, PictureFormat::Png) => (Purpose::Save, self.dialog.title.clone(), vec![FileType::new("PNG pictures", &["png"])]),
            PathPurpose::Picture(_, _, PictureFormat::Svg) => (Purpose::Save, self.dialog.title.clone(), vec![FileType::new("SVG pictures", &["svg"])]),
        };
        Request { purpose, title, folder: Some(folder), name, types, owner: None }
    }

    /// Puts `path`, a file chosen in the system's dialog or from the list, into the field.
    pub fn choose(&mut self, host: &mut dyn Host, path: PathBuf) {
        let chosen = Chosen::new(path);
        self.field.set_text(&mut self.dialog, chosen.text());
        self.field.focus_end(&mut self.dialog, host);
        self.dialog.notes.clear();
        self.chosen = Some(chosen);
        self.recent_follow();
    }

    /// The file at place `i` of those the prompt lists.
    pub fn recent(&self, i: usize) -> Option<&Path> {
        self.recent.get(i).map(PathBuf::as_path)
    }

    /// Whether `path` was chosen in the system's dialog, which asked about replacing it.
    pub fn may_replace(&self, path: &Path) -> bool {
        self.chosen.as_ref().is_some_and(|c| c.may_replace(&self.text(), path))
    }

    /// The panel the prompt is drawn in: where it and its parts were drawn, for tests.
    pub fn dialog(&self) -> &FormDialog<PathButton> {
        &self.dialog
    }

    /// Says `text` under the field, in red when it is an error; `None` takes away what is said.
    pub fn say(&mut self, text: Option<&str>, error: bool) {
        self.dialog.notes = said(text, error);
    }

    /// The field takes the keyboard, the caret at the end of the path.
    pub fn focus_field(&mut self, host: &mut dyn Host) {
        self.field.focus_end(&mut self.dialog, host);
    }

    /// The path as typed.
    pub fn text(&self) -> String {
        self.field.text(&self.dialog)
    }

    pub fn set_text(&mut self, text: &str) {
        self.field.set_text(&mut self.dialog, text);
        self.recent_follow();
    }

    /// What the prompt says under its title.
    pub fn message(&self) -> &str {
        &self.dialog.message
    }

    /// The lines under the field: the matches of a completion, or what went wrong.
    pub fn notes(&self) -> &[Note] {
        &self.dialog.notes
    }

    /// The path typed, `~` expanded and relative to `base`, or the file chosen; for saving, the
    /// tab's language's extension added to a name without one.
    pub fn path(&self, base: &Path) -> Option<PathBuf> {
        let text = self.text();
        let v = text.trim();
        if v.is_empty() {
            return None;
        }
        let mut p = self.chosen.as_ref().and_then(|c| c.path(&text)).map_or_else(|| base.join(expand(v)), Path::to_path_buf);
        if matches!(self.purpose, PathPurpose::Save(_) | PathPurpose::Picture(..)) && p.extension().is_none() && !v.ends_with('/') {
            p.set_extension(self.extension);
        }
        Some(p)
    }

    /// Says what went wrong under the field.
    pub fn problem(&mut self, text: &str) {
        PathField::problem(&mut self.dialog, text);
    }
}

form_overlay!(PathPrompt);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_like_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir(d.join("queries")).unwrap();
        std::fs::write(d.join("queries").join("orders.sql"), "").unwrap();
        std::fs::write(d.join("queries").join("order_lines.sql"), "").unwrap();
        std::fs::write(d.join("report.sql"), "").unwrap();
        std::fs::write(d.join(".hidden.sql"), "").unwrap();
        assert_eq!(complete("qu", d), ("queries/".to_string(), vec![]));
        let (done, many) = complete("queries/or", d);
        assert_eq!(done, "queries/order");
        assert_eq!(many, ["order_lines.sql", "orders.sql"]);
        assert_eq!(complete("queries/orders", d).0, "queries/orders.sql");
        assert_eq!(complete("", d).1, ["queries/", "report.sql"], "hidden entries stay hidden");
        assert_eq!(complete(".h", d).0, ".hidden.sql");
        assert_eq!(complete("nothing", d), ("nothing".to_string(), vec![]));
        let abs = format!("{}/rep", d.display());
        assert_eq!(complete(&abs, Path::new("/")).0, format!("{}/report.sql", d.display()));

        // Reading drops a byte order mark; saving replaces the file whole and keeps its mode.
        let bom = d.join("ssms.sql");
        std::fs::write(&bom, "\u{feff}SELECT 1;").unwrap();
        let (text, format, _) = read_sql(&bom).unwrap();
        assert_eq!((text.as_str(), format), ("SELECT 1;", FileFormat { bom: true, line_ending: LineEnding::Lf, mixed: None }));
        kvero_platform::paths::make_private(&bom).unwrap();
        let before = stamp(&bom);
        write_atomically(&bom, "SELECT 2;", &FileFormat::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&bom).unwrap(), "SELECT 2;");
        assert_ne!(stamp(&bom), before);
        if let Some(m) = kvero_platform::paths::mode(&bom) {
            assert_eq!(m, 0o600, "the file keeps its permissions");
        }
        assert!(!d.join(".ssms.sql.kvero-save").exists(), "no temporary file is left");
        write_atomically(&d.join("new.sql"), "x", &FileFormat::default()).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("new.sql")).unwrap(), "x");
        assert!(write_atomically(&d.join("no/such/dir/x.sql"), "x", &FileFormat::default()).is_err());

        let mut p = PathPrompt::new(PathPurpose::Save(1), "queries/new", Language::Sql);
        assert_eq!(p.path(d), Some(d.join("queries/new.sql")));
        let mut kql = PathPrompt::new(PathPurpose::Save(1), "queries/new", Language::Kql);
        assert_eq!(kql.path(d), Some(d.join("queries/new.kql")));
        kql.set_text("queries/new.csl");
        assert_eq!(kql.path(d), Some(d.join("queries/new.csl")), "an extension typed stays");
        assert_eq!(PathPrompt::new(PathPurpose::Open, "queries/new", Language::Kql).path(d), Some(d.join("queries/new")), "opening adds none");
        p.set_text("queries/or");
        p.field.complete(&mut p.dialog, d);
        assert_eq!(p.text(), "queries/order");
        assert!(p.notes()[0].text.contains("orders.sql"));
        p.set_text("queries/orders.sql");
        p.field.complete(&mut p.dialog, d);
        assert!(p.notes().is_empty(), "all of a file's name leaves nothing to say: {:?}", p.notes());
        p.set_text("nothing");
        p.field.complete(&mut p.dialog, d);
        assert_eq!(p.notes()[0].text, "Nothing here starts like that");
    }

    /// B42: a file's version is told by its stamp, and where the stamp is the same by the hash
    /// of its bytes: an edit of the same size with the modification time set back is seen, the
    /// tab's own write is not. The hash is FNV-1a's in every build, as the session keeps it.
    #[test]
    fn a_version_is_told_by_its_bytes_when_the_stamp_is_the_same() {
        assert_eq!((digest(b""), digest(b"a"), digest(b"foobar")), (0xcbf2_9ce4_8422_2325, 0xaf63_dc4c_8601_ec8c, 0x8594_4171_f739_67e8));
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.sql");
        let (_, seen) = write_atomically(&f, "SELECT 1;", &FileFormat::default()).unwrap();
        assert!(!seen.changed(&f), "the tab's own write");
        assert_eq!(read_sql(&f).unwrap().2, seen, "read back, the same version");
        let time = seen.stamp.unwrap().0;
        std::fs::write(&f, "SELECT 2;").unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(time).unwrap();
        assert_eq!(stamp(&f), seen.stamp, "the stamp says nothing changed");
        assert!(seen.changed(&f), "the bytes do");
        std::fs::remove_file(&f).unwrap();
        assert!(seen.changed(&f), "gone");
    }

    /// B57: a file's byte order mark and its line break, the one used most, are read with it
    /// and written back; the text in between has `\n` only.
    #[test]
    fn the_mark_and_line_breaks_are_kept() {
        assert_eq!(FileFormat::of(b"a\r\nb\r\nc"), FileFormat { bom: false, line_ending: LineEnding::CrLf, mixed: None });
        assert_eq!(FileFormat::of(b"a\r\nb\r\nc\n").line_ending, LineEnding::CrLf);
        assert_eq!(FileFormat::of(b"a\nb\r\nc\n").line_ending, LineEnding::Lf);
        assert_eq!(FileFormat::of(b"a\rb\r"), FileFormat { bom: false, line_ending: LineEnding::Cr, mixed: None });
        assert_eq!(FileFormat::of(b"\xef\xbb\xbfSELECT 1"), FileFormat { bom: true, line_ending: LineEnding::Lf, mixed: None });
        assert_eq!(FileFormat::of(b"a\r\nb\n").line_ending, LineEnding::Lf, "a tie is \\n");
        let mixed = FileFormat::of(b"a\r\nb\nc").mixed.unwrap();
        assert_eq!((mixed.lines, mixed.breaks), (vec!["a".to_string(), "b".into(), "c".into()], vec![LineEnding::CrLf, LineEnding::Lf]));

        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("ssms.sql");
        let original = b"\xef\xbb\xbfSELECT 1\r\nFROM t;\r\n";
        std::fs::write(&f, original).unwrap();
        let (text, format, _) = read_sql(&f).unwrap();
        assert_eq!(text, "SELECT 1\nFROM t;\n");
        assert_eq!(format, FileFormat { bom: true, line_ending: LineEnding::CrLf, mixed: None });
        write_atomically(&f, &text.replace('1', "2"), &format).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"\xef\xbb\xbfSELECT 2\r\nFROM t;\r\n", "only the edited character changed");
        assert_eq!(format_of(&f), format);
        assert_eq!(format_of(&dir.path().join("gone.sql")), FileFormat::default());
        std::fs::write(&f, b"\xffSELECT").unwrap();
        assert_eq!(read_sql(&f).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    }

    /// Q13: a `.sql` file reached through symbolic links (a chain of two) stays reached that way:
    /// the file at the end is replaced and keeps its permissions. A link whose file is not there
    /// yet stays a link too, and the save creates the file where it points.
    #[cfg(unix)]
    #[test]
    #[allow(deprecated)] // `soft_link` is the portable way to make a link for the test.
    fn saving_through_a_symlink_keeps_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::create_dir(d.join("repo")).unwrap();
        let real = d.join("repo").join("report.sql");
        std::fs::write(&real, "SELECT 1;").unwrap();
        kvero_platform::paths::make_private(&real).unwrap();
        std::fs::soft_link("repo/report.sql", d.join("report.sql")).unwrap();
        let second = d.join("again.sql");
        std::fs::soft_link("report.sql", &second).unwrap();
        write_atomically(&second, "SELECT 2;", &FileFormat::default()).unwrap();
        for link in [d.join("report.sql"), second] {
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "{}", link.display());
        }
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "SELECT 2;");
        if let Some(m) = kvero_platform::paths::mode(&real) {
            assert_eq!(m, 0o600, "the file keeps its permissions");
        }

        let dangling = d.join("new.sql");
        std::fs::soft_link("repo/new.sql", &dangling).unwrap();
        write_atomically(&dangling, "SELECT 3;", &FileFormat::default()).unwrap();
        assert!(std::fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(d.join("repo").join("new.sql")).unwrap(), "SELECT 3;");
        let mut names: Vec<_> = std::fs::read_dir(d.join("repo")).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        assert_eq!(names, ["new.sql", "report.sql"], "no temporary file is left");
    }

    /// Two windows saving one file at once: each save writes a temporary file of its own, so
    /// every save succeeds, the file is one of them whole, and no temporary file is left.
    #[test]
    fn saves_at_once_do_not_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.sql");
        let texts: Vec<String> = (0..2).map(|k| k.to_string().repeat(256 * 1024)).collect();
        std::thread::scope(|s| {
            for t in &texts {
                let path = &path;
                s.spawn(move || {
                    for _ in 0..40 {
                        write_atomically(path, t, &FileFormat::default()).unwrap();
                    }
                });
            }
        });
        assert!(texts.contains(&std::fs::read_to_string(&path).unwrap()), "one save's text whole");
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["x.sql"]);
    }

    /// B57: a file whose lines end in a mix of `\n`, `\r\n` and `\r` keeps each line's own
    /// break when a line in the middle is edited, lines are added and others removed; the lines
    /// added get the break used most.
    #[test]
    fn mixed_line_breaks_are_kept_line_by_line() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("mixed.sql");
        let original: &[u8] = b"-- one\r\nSELECT a,\n  b\r  c\r\nFROM t\r\nWHERE x = 1\nAND y = 2\r\n;\n";
        std::fs::write(&f, original).unwrap();
        let (text, format, _) = read_sql(&f).unwrap();
        assert_eq!(text, "-- one\nSELECT a,\n  b\n  c\nFROM t\nWHERE x = 1\nAND y = 2\n;\n");
        assert_eq!(format.line_ending, LineEnding::CrLf);

        // One line in the middle edited: only its characters change.
        let edited = text.replace("FROM t", "FROM orders");
        let (format, _) = write_atomically(&f, &edited, &format).unwrap();
        let expected: &[u8] = b"-- one\r\nSELECT a,\n  b\r  c\r\nFROM orders\r\nWHERE x = 1\nAND y = 2\r\n;\n";
        assert_eq!(String::from_utf8_lossy(&std::fs::read(&f).unwrap()), String::from_utf8_lossy(expected));
        assert_eq!(format, format_of(&f), "the tab keeps the format of what it wrote");

        // A line added (it gets \r\n, the break used most) and one removed: the others keep theirs.
        let edited = edited.replace("  b\n", "").replace("WHERE x = 1\n", "WHERE x = 1\nAND z = 3\n");
        let (format, _) = write_atomically(&f, &edited, &format).unwrap();
        let expected: &[u8] = b"-- one\r\nSELECT a,\n  c\r\nFROM orders\r\nWHERE x = 1\nAND z = 3\r\nAND y = 2\r\n;\n";
        assert_eq!(String::from_utf8_lossy(&std::fs::read(&f).unwrap()), String::from_utf8_lossy(expected));

        // The same line twice, and a line moved: the lines kept are matched, not only counted.
        let edited = edited.replace("AND z = 3\n", "").replace(";\n", "AND z = 3\n;\n");
        write_atomically(&f, &edited, &format).unwrap();
        let expected: &[u8] = b"-- one\r\nSELECT a,\n  c\r\nFROM orders\r\nWHERE x = 1\nAND y = 2\r\nAND z = 3\r\n;\n";
        assert_eq!(String::from_utf8_lossy(&std::fs::read(&f).unwrap()), String::from_utf8_lossy(expected));

        // A file too long to match line by line, its first and last lines edited: the lines
        // between pair up in order and keep their breaks.
        let long: Vec<u8> = (0..2500).flat_map(|k| format!("line {k}{}", ["\n", "\r\n", "\r"][k % 3]).into_bytes()).collect();
        std::fs::write(&f, &long).unwrap();
        let (text, format, _) = read_sql(&f).unwrap();
        let edited = text.replacen("line 0\n", "first\n", 1).replace("line 2499\n", "last\n");
        write_atomically(&f, &edited, &format).unwrap();
        let mut expected = long.clone();
        expected.splice(..6, b"first".iter().copied());
        let end = expected.len() - "line 2499\n".len();
        expected.splice(end..end + 9, b"last".iter().copied());
        assert_eq!(std::fs::read(&f).unwrap(), expected);
    }
}
