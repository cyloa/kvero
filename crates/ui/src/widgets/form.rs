//! A form: fields with their labels above them and the buttons that answer it, as the
//! connection form uses. Fields are text, password, number (digits only), choice (a dropdown:
//! the menu) and checkbox; each can show a message under it (an error in the error colour, a
//! note muted), wrapped to its cell. Every modal panel's controls are a form: a dialog's is a
//! form of buttons only, the request card's a reason field and switches.
//!
//! Fields can be put in titled groups ([`Form::group`]) and laid out in columns
//! ([`Form::set_columns`]), a field taking a whole row where it needs one ([`Form::wide`]). A
//! narrow field can sit beside the one before it in its cell (the port beside the host:
//! [`Form::beside`]), and a button beside a field ([`Form::add_side_button`]). Tab goes through
//! them in the order they were added, which is the order they read in.
//!
//! Each button stands for a value of the form's `B`, which a press hands back
//! ([`FormAction::Pressed`]); a choice made with [`Form::add_enum`] gives back the value of its
//! option ([`Form::get`]). Neither is read by its position. The answering buttons sit in a
//! footer the container draws them in ([`Form::draw_buttons`]); some can be set apart at its
//! left ([`Form::add_button_left`]). The container may own stops of its own at the front of the
//! Tab order ([`Form::set_outer`]): a dialog's Copy buttons.
//!
//! A form can arm ([`Form::arm`]), as a safety question's does: until a moment after it shows
//! (and again after the window comes back), the buttons that wait ([`Form::set_waits`]) are drawn
//! inactive and a press of one does nothing, and the run key presses nothing at all, so a key or
//! a click meant for something else does not answer it. A click on a button of such a form leaves
//! the focus where it was, where a stray Enter answers nothing.
//!
//! A container that scrolls the fields says where they show ([`Form::set_view`]): a field
//! scrolled out of it takes no press and no hover, so one under the footer cannot take a press
//! meant for a button there. It asks where the keyboard is ([`Form::focus_span`]) to scroll that
//! into view, which it does with every key: a switch, a choice or a button beside a field that
//! does not show whole takes no key, so the first one only brings it into view and nobody sets
//! what they do not see. What is typed goes into a text field at once, which shows it as it
//! comes into view.
//!
//! Tab and Shift+Tab go through the fields and then the buttons. Enter presses the focused
//! button, or in a field the default one ([`ButtonRow::default_button`]); the run key, Ctrl+
//! Enter, presses the default one from anywhere. Esc cancels. In a choice Left and Right step
//! through the options and Space or a click opens them; in a checkbox Space or a click toggles
//! it. Text fields are [`TextField`]s, so they edit, undo and compose as every other text input
//! does: a key goes to the focused field first, and the form acts only on what the field
//! leaves, so while the input method composes every key is the field's.

use std::time::Instant;

use super::buttons::{ButtonLook, ButtonRow, FocusRing, button_width, checkbox, checkbox_radius, control_box, draw_button, focus_ring, is_run_key};
use super::menu::{Entry, Menu, MenuAction, MenuItem};
use super::textfield::{FieldAction, TextField};
use super::{ButtonKind, Host, Input, KeyInput, Reply, Ui, dot};
use crate::canvas::{Canvas, Rect};
use crate::icons::{self, Dir, Icon};
use crate::metrics::{Bar, CHECKBOX_SIZE, CONTROL, CONTROL_RADIUS, DOT_SIZE, GAP, GROUP_GAP, LABEL_GAP, SMALL_LINE_GAP, TEXT_INSET};
use crate::text::{Face, wrap};
use crate::window::{Key, MouseButton, NamedKey};

/// What a field is, with what it holds.
enum Control {
    /// Typed text: plain, a password, or a number (digits only).
    Text {
        input: Box<TextField>,
        number: bool,
    },
    /// One of `options`, from a dropdown; a coloured dot before each option that has one (an
    /// environment's colour).
    Choice {
        options: Vec<String>,
        chosen: usize,
        dots: Vec<Option<u32>>,
    },
    Checkbox(bool),
}

struct Field {
    label: String,
    control: Control,
    /// A message under the field, and whether it is an error.
    message: Option<(String, bool)>,
    /// The group it is in, by its index in the form's titles.
    group: Option<usize>,
    /// It takes a whole row of the columns.
    wide: bool,
    /// It sits beside the field before it, in that one's cell, this many logical pixels wide,
    /// without a label of its own.
    beside: Option<f32>,
}

impl Field {
    fn is_checkbox(&self) -> bool {
        matches!(self.control, Control::Checkbox(_))
    }
}

/// A button beside a field ("SSH profile…" beside the SSH choice).
struct Side<B> {
    field: usize,
    label: String,
    value: B,
    rect: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    /// The container's stop `k` (see [`Form::set_outer`]).
    Outer(usize),
    Field(usize),
    /// A button beside a field.
    Side(usize),
    Button(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormAction<B> {
    /// Field `i`'s value changed.
    Changed(usize),
    /// The button standing for this value was pressed.
    Pressed(B),
    /// Esc.
    Cancel,
}

/// A choice whose options stand for values of `T`, as [`Form::add_enum`] makes it. It keeps
/// the values beside the labels the form shows, so the two cannot drift apart.
#[derive(Clone, Debug)]
pub struct Choice<T> {
    field: usize,
    values: Vec<T>,
}

impl<T> Choice<T> {
    /// The field's index, as [`FormAction::Changed`] names it.
    pub fn field(&self) -> usize {
        self.field
    }
}

/// Logical pixels between two rows of fields, and under a group's title.
const ROW_GAP: f32 = 10.0;

/// A field's label over its control.
const LABEL: Bar = Bar { least: 14.0, face: Face::Small, pad: 0.0 };

/// The least width, logical, that lays a form of several columns out in them.
const COLUMNS_FROM: f32 = 360.0;

/// A choice box's chevron: its size, how far left of the text's inset its centre sits, and the
/// room it keeps from the text.
const CHEVRON: f32 = 9.0;
const CHEVRON_X: f32 = 5.0;
const CHEVRON_ROOM: f32 = 14.0;

/// Where a field's parts were laid out, for drawing and for clicks.
#[derive(Clone, Debug, Default)]
struct Slot {
    /// The label's left, top and width; none for a checkbox and a field beside another.
    label: Option<(i32, i32, i32)>,
    control: Rect,
    /// The lines of its message (and of the field beside it), wrapped to its cell, and the
    /// left and top of the first.
    message: Vec<(String, bool)>,
    message_at: (i32, i32),
    /// The bottom of its cell, under its message.
    bottom: i32,
}

pub struct Form<B> {
    fields: Vec<Field>,
    /// The groups' titles.
    groups: Vec<String>,
    columns: usize,
    /// Laid out as a list of switches under a field (the request card's): rows closer, and
    /// checkboxes one under the other without a gap.
    compact: bool,
    /// Enter in a field presses nothing (the request card: a reason is typed, then a button is
    /// chosen).
    quiet_enter: bool,
    /// How many stops of the container's come first in the Tab order.
    outer: usize,
    sides: Vec<Side<B>>,
    side_hover: Option<usize>,
    buttons: ButtonRow<B>,
    /// From when the buttons that wait, and the run key, act; `None` for a form that does not
    /// arm.
    arm_at: Option<Instant>,
    /// The buttons that wait for the form to be armed.
    waits: Vec<usize>,
    /// The last draw showed the buttons that wait as waiting: once the form is armed it wants a
    /// new frame, which nothing else may bring.
    drawn_waiting: bool,
    focus: Focus,
    focused: bool,
    /// The field the pointer is over (the button row keeps its own).
    hover: Option<usize>,
    /// Each field's parts as of the last layout, and each group title's row.
    slots: Vec<Slot>,
    titles: Vec<(usize, Rect)>,
    /// A choice's options, open.
    menu: Option<(usize, Menu<usize>)>,
    /// The choice an option was last picked for, until [`Form::take_picked`] asks.
    picked: Option<usize>,
    canvas: Rect,
    /// Where the fields show, when the container scrolls them; `None` is everywhere.
    view: Option<Rect>,
}

impl<B: Copy> Default for Form<B> {
    fn default() -> Self {
        Form::new()
    }
}

impl<B: Copy> Form<B> {
    pub fn new() -> Form<B> {
        Form {
            fields: Vec::new(),
            groups: Vec::new(),
            columns: 1,
            compact: false,
            quiet_enter: false,
            outer: 0,
            sides: Vec::new(),
            side_hover: None,
            buttons: ButtonRow::new(),
            arm_at: None,
            waits: Vec::new(),
            drawn_waiting: false,
            focus: Focus::Field(0),
            focused: false,
            hover: None,
            slots: Vec::new(),
            titles: Vec::new(),
            menu: None,
            picked: None,
            canvas: Rect::default(),
            view: None,
        }
    }

    fn add(&mut self, label: &str, control: Control) -> usize {
        let group = self.groups.len().checked_sub(1);
        self.fields.push(Field { label: label.into(), control, message: None, group, wide: false, beside: None });
        self.fields.len() - 1
    }

    fn add_input(&mut self, label: &str, value: &str, password: bool, number: bool) -> usize {
        let mut input = TextField::single_line();
        input.set_password(password);
        input.set_text(value);
        self.add(label, Control::Text { input: Box::new(input), number })
    }

    /// Starts a group titled `title`: the fields added after it are in it, under its title.
    pub fn group(&mut self, title: &str) {
        self.groups.push(title.to_string());
    }

    /// Lays the fields out in `n` columns (one at first): each takes the next cell of its
    /// group's rows, left to right.
    pub fn set_columns(&mut self, n: usize) {
        self.columns = n.max(1);
    }

    /// Lays the form out as a list of switches under a field, as the request card has them:
    /// the rows [`GAP`] apart, and checkboxes one under the other without a gap.
    pub fn set_compact(&mut self) {
        self.compact = true;
    }

    /// Enter in a field presses nothing: a reason is typed, then a button is chosen (the
    /// request card). The run key still presses the default button.
    pub fn set_quiet_enter(&mut self) {
        self.quiet_enter = true;
    }

    /// The container has `n` stops of its own at the front of the Tab order (a dialog's Copy
    /// buttons): the form walks the focus through them, and the container draws them and acts
    /// on them ([`Form::focused_outer`]).
    pub fn set_outer(&mut self, n: usize) {
        self.outer = n;
    }

    /// The container's stop with the focus, while the form has the keyboard.
    pub fn focused_outer(&self) -> Option<usize> {
        match self.focus {
            Focus::Outer(k) if self.focused && k < self.outer => Some(k),
            _ => None,
        }
    }

    /// Field `i` takes a whole row (a path, a long list).
    pub fn wide(&mut self, i: usize) {
        self.fields[i].wide = true;
    }

    /// Field `i` sits beside the field before it, in its cell, `width` logical pixels wide and
    /// without a label of its own (the port beside the host, under the label "Host and port").
    pub fn beside(&mut self, i: usize, width: f32) {
        self.fields[i].beside = Some(width);
    }

    /// Adds a text field; its index.
    pub fn add_text(&mut self, label: &str, value: &str) -> usize {
        self.add_input(label, value, false, false)
    }

    pub fn add_password(&mut self, label: &str) -> usize {
        self.add_input(label, "", true, false)
    }

    pub fn add_number(&mut self, label: &str, value: Option<i64>) -> usize {
        self.add_input(label, &value.map(|v| v.to_string()).unwrap_or_default(), false, true)
    }

    pub fn add_choice(&mut self, label: &str, options: &[&str], selected: usize) -> usize {
        let chosen = selected.min(options.len().saturating_sub(1));
        self.add(label, Control::Choice { options: options.iter().map(|s| s.to_string()).collect(), chosen, dots: Vec::new() })
    }

    /// Adds a choice of `options`, each a value and its label, with `selected`'s option chosen
    /// (the first when it is none of them). There is at least one option.
    pub fn add_enum<T: Clone + PartialEq>(&mut self, label: &str, options: &[(T, &str)], selected: &T) -> Choice<T> {
        assert!(!options.is_empty(), "a choice has options");
        let labels: Vec<&str> = options.iter().map(|(_, l)| *l).collect();
        let at = options.iter().position(|(v, _)| v == selected).unwrap_or(0);
        let field = self.add_choice(label, &labels, at);
        Choice { field, values: options.iter().map(|(v, _)| v.clone()).collect() }
    }

    /// The coloured dot drawn before each option of choice `i` (`None` for an option without
    /// one), as an environment shows its colour.
    pub fn set_dots(&mut self, i: usize, dots: Vec<Option<u32>>) {
        if let Control::Choice { dots: d, .. } = &mut self.fields[i].control {
            *d = dots;
        }
    }

    /// The value of the option chosen in `c`.
    pub fn get<T: Clone>(&self, c: &Choice<T>) -> T {
        c.values[self.choice(c.field).min(c.values.len() - 1)].clone()
    }

    /// Chooses `value`'s option in `c`, if it has one.
    pub fn set<T: PartialEq>(&mut self, c: &Choice<T>, value: &T) {
        if let Some(k) = c.values.iter().position(|v| v == value) {
            self.set_choice(c.field, k);
        }
    }

    pub fn add_checkbox(&mut self, label: &str, on: bool) -> usize {
        self.add(label, Control::Checkbox(on))
    }

    /// Adds a button standing for `value`, right of those added before; its position.
    pub fn add_button(&mut self, label: &str, kind: ButtonKind, value: B) -> usize {
        self.buttons.push(label, kind, value)
    }

    /// Adds a button standing for `value` at the footer's left end, apart from the answers at
    /// its right; its position. Add these before the others: Tab goes in the order buttons
    /// were added.
    pub fn add_button_left(&mut self, label: &str, kind: ButtonKind, value: B) -> usize {
        self.buttons.push_left(label, kind, value)
    }

    /// Adds a secondary button standing for `value` beside field `field`, at its right in its
    /// cell. Tab reaches it right after the field.
    pub fn add_side_button(&mut self, field: usize, label: &str, value: B) {
        self.sides.push(Side { field, label: label.to_string(), value, rect: Rect::default() });
    }

    /// Button `i` is the default one: Enter in a field and the run key press it, and it has
    /// the focus first in a form without fields.
    pub fn set_default(&mut self, i: usize) {
        self.buttons.set_default(i);
    }

    /// The focus starts on button `i`, which need not be the default one (a safety question
    /// starts on its safe answer). For a form being set up, before it has the keyboard.
    pub fn focus_button(&mut self, i: usize) {
        if i < self.buttons.len() {
            self.focus = Focus::Button(i);
        }
    }

    /// Fills button `i` with `fill` and writes its label in `text` (the run on production, in
    /// the environment's colour).
    pub fn set_button_fill(&mut self, i: usize, fill: u32, text: u32) {
        self.buttons.set_fill(i, fill, text);
    }

    /// The first primary button, if there is one.
    pub fn primary_button(&self) -> Option<usize> {
        self.buttons.primary()
    }

    /// Button `i` waits: it acts only once the form is armed ([`Form::arm`]).
    pub fn set_waits(&mut self, i: usize) {
        self.waits.push(i);
    }

    /// The buttons that wait, and the run key, act from `at` on: a moment after the form shows,
    /// and again after the window comes back to the front. A form that is never told so does
    /// not arm: its buttons act at once.
    pub fn arm(&mut self, at: Instant) {
        self.arm_at = Some(at);
    }

    /// Whether the buttons that wait act at `now`.
    pub fn armed(&self, now: Instant) -> bool {
        self.arm_at.is_none_or(|at| now >= at)
    }

    /// When the form becomes armed, for a redraw then; `None` once it is.
    pub fn arming_at(&self, now: Instant) -> Option<Instant> {
        self.arm_at.filter(|&at| now < at)
    }

    /// Whether the form was last drawn with its buttons waiting and is armed now: it is to be
    /// drawn again, so they show they act.
    pub fn armed_since_drawn(&self, now: Instant) -> bool {
        self.drawn_waiting && self.armed(now)
    }

    /// What the `i`th button from the left stands for: for a test of a form's layout.
    pub fn button(&self, i: usize) -> Option<B> {
        self.buttons.value(i)
    }

    /// Button `i`'s place as of the last draw.
    pub fn button_rect(&self, i: usize) -> Option<Rect> {
        self.buttons.rect(i)
    }

    /// What the button at (x, y) stands for, as of the last draw.
    pub fn button_at(&self, x: f64, y: f64) -> Option<B> {
        self.buttons.hit(x, y).and_then(|i| self.buttons.value(i))
    }

    /// The place of the button beside a field that stands for `value`, as of the last draw.
    pub fn side_rect(&self, value: B) -> Option<Rect>
    where
        B: PartialEq,
    {
        self.sides.iter().find(|s| s.value == value).map(|s| s.rect)
    }

    /// The label of the button with the focus, if a button has it.
    pub fn focused_button(&self) -> Option<&str> {
        match self.focus {
            Focus::Button(b) => self.buttons.label(b),
            Focus::Side(k) => self.sides.get(k).map(|s| s.label.as_str()),
            Focus::Field(_) | Focus::Outer(_) => None,
        }
    }

    /// The text field of field `i`, if it is one.
    fn input(&self, i: usize) -> Option<&TextField> {
        match self.fields.get(i).map(|f| &f.control) {
            Some(Control::Text { input, .. }) => Some(input),
            _ => None,
        }
    }

    fn input_mut(&mut self, i: usize) -> Option<&mut TextField> {
        match self.fields.get_mut(i).map(|f| &mut f.control) {
            Some(Control::Text { input, .. }) => Some(input),
            _ => None,
        }
    }

    /// A field's placeholder.
    pub fn set_placeholder(&mut self, i: usize, s: &str) {
        if let Some(f) = self.input_mut(i) {
            f.set_placeholder(s);
        }
    }

    /// The text of a text, password or number field; a choice's option; "true"/"false".
    pub fn value(&self, i: usize) -> String {
        match &self.fields[i].control {
            Control::Text { input, .. } => input.text(),
            Control::Choice { options, chosen, .. } => options.get(*chosen).cloned().unwrap_or_default(),
            Control::Checkbox(on) => on.to_string(),
        }
    }

    /// Puts `s` into text field `i`.
    pub fn set_value(&mut self, i: usize, s: &str) {
        if let Some(f) = self.input_mut(i) {
            f.set_text(s);
        }
    }

    pub fn number(&self, i: usize) -> Option<i64> {
        self.input(i)?.text().parse().ok()
    }

    /// The choice whose list an option was picked from since this was last asked. Picking the
    /// option that is set already changes nothing, so it brings no [`FormAction::Changed`]; a
    /// container that takes a picked option for the user's word asks here.
    pub fn take_picked(&mut self) -> Option<usize> {
        self.picked.take()
    }

    pub fn choice(&self, i: usize) -> usize {
        match &self.fields[i].control {
            Control::Choice { chosen, .. } => *chosen,
            _ => 0,
        }
    }

    pub fn set_choice(&mut self, i: usize, k: usize) {
        if let Control::Choice { chosen, .. } = &mut self.fields[i].control {
            *chosen = k;
        }
    }

    pub fn checked(&self, i: usize) -> bool {
        matches!(self.fields[i].control, Control::Checkbox(true))
    }

    pub fn set_checked(&mut self, i: usize, on: bool) {
        if let Control::Checkbox(c) = &mut self.fields[i].control {
            *c = on;
        }
    }

    /// Field `i`'s label.
    pub fn label(&self, i: usize) -> &str {
        &self.fields[i].label
    }

    /// A message under field `i`: an error, or a note.
    pub fn set_message(&mut self, i: usize, message: Option<&str>, error: bool) {
        self.fields[i].message = message.map(|m| (m.to_string(), error));
    }

    /// The message under field `i`, if it has one.
    pub fn message(&self, i: usize) -> Option<&str> {
        self.fields[i].message.as_ref().map(|(m, _)| m.as_str())
    }

    /// Whether the message under field `i` is an error.
    pub fn has_error(&self, i: usize) -> bool {
        self.fields[i].message.as_ref().is_some_and(|(_, error)| *error)
    }

    /// The first field, in the order Tab goes, with an error under it.
    pub fn first_error(&self) -> Option<usize> {
        self.fields.iter().position(|f| f.message.as_ref().is_some_and(|(_, error)| *error))
    }

    /// The text field of field `i` (its caret, selection, undo), which is a text, password or
    /// number field.
    pub fn field_input(&mut self, i: usize) -> &mut TextField {
        self.input_mut(i).expect("a text field")
    }

    /// Which field has the focus, if a field does.
    pub fn focused_field(&self) -> Option<usize> {
        match self.focus {
            Focus::Field(i) if i < self.fields.len() => Some(i),
            _ => None,
        }
    }

    /// Whether the form has fields (a form of buttons only is a dialog's).
    pub fn has_fields(&self) -> bool {
        !self.fields.is_empty()
    }

    /// The first field labelled `label`, if there is one: for a form whose fields change with
    /// what is chosen in it, and for tests, which find a field by what it reads.
    pub fn find(&self, label: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.label == label)
    }

    /// The fields' labels, in the order they were added, which is the order Tab goes through
    /// them.
    pub fn labels(&self) -> Vec<&str> {
        self.fields.iter().map(|f| f.label.as_str()).collect()
    }

    /// The text field with the focus, if a text field has it.
    fn focused_input(&mut self) -> Option<&mut TextField> {
        match self.focus {
            Focus::Field(i) => self.input_mut(i),
            _ => None,
        }
    }

    /// Moves the focus to `to`, telling the text fields (and through them the input method).
    fn set_focus(&mut self, host: &mut dyn Host, to: Focus) {
        if self.focused
            && to != self.focus
            && let Some(f) = self.focused_input()
        {
            f.set_focused(host, false);
        }
        self.focus = to;
        if self.focused
            && let Some(f) = self.focused_input()
        {
            f.set_focused(host, true);
            f.select_all();
        }
    }

    /// The top and bottom of what has the keyboard among the fields, as last laid out: the
    /// field's cell from its label to its message, or a button beside a field. `None` on a
    /// button of the footer or one of the container's stops.
    pub fn focus_span(&self) -> Option<(i32, i32)> {
        match self.focus {
            Focus::Field(i) => {
                let s = self.slots.get(i)?;
                Some((s.label.map_or(s.control.y, |(_, y, _)| y), s.bottom.max(s.control.bottom())))
            }
            Focus::Side(k) => self.sides.get(k).map(|s| (s.rect.y, s.rect.bottom())),
            Focus::Outer(_) | Focus::Button(_) => None,
        }
    }

    /// Whether `k` would set the switch, step the choice or press the button beside a field that
    /// has the keyboard while it does not show whole, as of the last layout (see the module's
    /// header).
    fn acts_unseen(&self, k: &KeyInput) -> bool {
        let (r, acts) = match self.focus {
            Focus::Field(i) => match (self.fields.get(i).map(|f| &f.control), self.slots.get(i)) {
                (Some(Control::Checkbox(_)), Some(s)) => (s.control, matches!(k.key, Key::Named(NamedKey::Space))),
                (Some(Control::Choice { .. }), Some(s)) => {
                    let steps = [NamedKey::Space, NamedKey::ArrowLeft, NamedKey::ArrowRight, NamedKey::ArrowUp, NamedKey::ArrowDown];
                    (s.control, matches!(&k.key, Key::Named(n) if steps.contains(n)))
                }
                _ => return false,
            },
            Focus::Side(b) => match self.sides.get(b) {
                Some(s) => (s.rect, matches!(k.key, Key::Named(NamedKey::Enter | NamedKey::Space)) && !k.mods.control_key()),
                None => return false,
            },
            Focus::Outer(_) | Focus::Button(_) => return false,
        };
        // In a view lower than the control, what fits of it is all there is to see.
        let whole = |v: Rect| v.h > 0 && v.intersect(&r).h >= r.h.min(v.h);
        acts && !self.view.is_none_or(whole)
    }

    /// Where the fields show, for a container that scrolls them (see the module's header).
    pub fn set_view(&mut self, view: Option<Rect>) {
        self.view = view;
    }

    /// Whether (x, y) is where the fields show.
    fn in_view(&self, x: f64, y: f64) -> bool {
        self.view.is_none_or(|v| v.contains(x, y))
    }

    /// Gives field `i` the focus with its text selected (as Duplicate does with the name).
    pub fn focus_field(&mut self, host: &mut dyn Host, i: usize) {
        self.set_focus(host, Focus::Field(i));
    }

    /// A form of buttons only starts on its default button, unless it was told another
    /// ([`Form::focus_button`]).
    pub fn start_on_default(&mut self) {
        if self.fields.is_empty()
            && matches!(self.focus, Focus::Field(_))
            && let Some(b) = self.buttons.default_button()
        {
            self.focus = Focus::Button(b);
        }
    }

    pub fn set_focused(&mut self, host: &mut dyn Host, focused: bool) {
        self.focused = focused;
        self.start_on_default();
        if let Some(f) = self.focused_input() {
            f.set_focused(host, focused);
        }
        if !focused {
            self.menu = None;
        }
    }

    /// The order Tab goes in: the container's stops, the fields, each followed by the buttons
    /// beside it, then the buttons.
    fn ring(&self) -> FocusRing<Focus> {
        let mut ring: Vec<Focus> = (0..self.outer).map(Focus::Outer).collect();
        for i in 0..self.fields.len() {
            ring.push(Focus::Field(i));
            ring.extend(self.sides.iter().enumerate().filter(|(_, s)| s.field == i).map(|(k, _)| Focus::Side(k)));
        }
        ring.extend((0..self.buttons.len()).map(Focus::Button));
        FocusRing(ring)
    }

    /// What pressing button `b` at `now` gives: nothing for a button that waits while the form
    /// is not armed.
    fn press(&self, b: usize, now: Instant) -> Reply<FormAction<B>> {
        if self.waits.contains(&b) && !self.armed(now) {
            return Reply::Handled;
        }
        self.buttons.value(b).map_or(Reply::Handled, |v| Reply::Action(FormAction::Pressed(v)))
    }

    fn press_side(&self, k: usize) -> Reply<FormAction<B>> {
        self.sides.get(k).map_or(Reply::Handled, |s| Reply::Action(FormAction::Pressed(s.value)))
    }

    /// The height the fields need `w` wide, without the buttons, which the container draws in
    /// a footer of its own.
    pub fn fields_height(&mut self, ui: &mut Ui, w: i32) -> i32 {
        self.lay(ui, Rect::new(0, 0, w, 0))
    }

    /// Lays the fields out in `r` (its height is not read); the height they take.
    fn lay(&mut self, ui: &mut Ui, r: Rect) -> i32 {
        let cols = if self.columns > 1 && r.w >= ui.px(COLUMNS_FROM) { self.columns } else { 1 };
        let (col_gap, row_gap, group_gap) = (ui.px(GROUP_GAP), ui.px(if self.compact { GAP } else { ROW_GAP }), ui.px(GROUP_GAP));
        let col_w = (r.w - col_gap * (cols as i32 - 1)) / cols as i32;
        let label_h = LABEL.height(ui);
        let ch = CONTROL.height(ui);
        let caps_h = ui.line_h(Face::Caps);
        let small_h = ui.line_h(Face::Small) + ui.px(SMALL_LINE_GAP);

        // The rows: each field in its cell, a group's title before its first row.
        struct Row {
            title: Option<usize>,
            group_start: bool,
            cells: Vec<(usize, usize, bool)>,
        }
        let mut rows: Vec<Row> = Vec::new();
        let mut group: Option<Option<usize>> = None;
        let mut col = cols;
        for (i, f) in self.fields.iter().enumerate() {
            if f.beside.is_some() && i > 0 {
                continue;
            }
            if group != Some(f.group) {
                rows.push(Row { title: f.group, group_start: true, cells: Vec::new() });
                group = Some(f.group);
                col = 0;
            }
            let wide = f.wide || cols == 1;
            if (wide && col > 0) || col >= cols {
                rows.push(Row { title: None, group_start: false, cells: Vec::new() });
                col = 0;
            }
            rows.last_mut().expect("a row").cells.push((i, col, wide));
            col = if wide { cols } else { col + 1 };
        }

        self.slots = vec![Slot::default(); self.fields.len()];
        self.titles.clear();
        let side_w: Vec<i32> = self.sides.iter().map(|s| button_width(ui, &s.label, ButtonKind::Normal, None, 0.0)).collect();
        let mut y = r.y;
        let mut first = true;
        let mut after_checks = false;
        for row in &rows {
            let checks = !row.cells.is_empty() && row.cells.iter().all(|&(i, _, _)| self.fields[i].is_checkbox());
            if !first {
                y += if row.group_start {
                    group_gap
                } else if self.compact && checks && after_checks {
                    0
                } else {
                    row_gap
                };
            }
            if let Some(t) = row.title {
                self.titles.push((t, Rect::new(r.x, y, r.w, caps_h)));
                y += caps_h + row_gap;
            }
            if row.cells.is_empty() {
                continue;
            }
            first = false;
            after_checks = checks;
            let top = if checks { 0 } else { label_h + ui.px(LABEL_GAP) };
            let mut row_h = 0;
            for &(i, col, wide) in &row.cells {
                let x = r.x + col as i32 * (col_w + col_gap);
                let w = if wide { r.w } else { col_w };
                let mut right = x + w;
                // The buttons beside it, then the field beside it, from the right.
                let next = (i + 1 < self.fields.len() && self.fields[i + 1].beside.is_some()).then_some(i + 1);
                for (k, s) in self.sides.iter_mut().enumerate().rev() {
                    if s.field == i || Some(s.field) == next {
                        s.rect = Rect::new(right - side_w[k], y + top, side_w[k], ch);
                        right -= side_w[k] + ui.px(GAP);
                    }
                }
                if let Some(j) = next {
                    let bw = ui.px(self.fields[j].beside.unwrap_or(72.0));
                    self.slots[j].control = Rect::new(right - bw, y + top, bw, ch);
                    right -= bw + ui.px(GAP);
                }
                let f = &self.fields[i];
                let control = if f.is_checkbox() {
                    let label_w = ui.text.measure(&f.label, Face::Sans).ceil() as i32;
                    Rect::new(x, y + top, (ui.px(CHECKBOX_SIZE) + ui.px(GAP) + label_w).min(right - x), ch)
                } else {
                    Rect::new(x, y + top, (right - x).max(0), ch)
                };
                let mut message = Vec::new();
                for k in [Some(i), next].into_iter().flatten() {
                    if let Some((m, error)) = &self.fields[k].message {
                        message.extend(wrap(ui.text, m, Face::Small, w).into_iter().map(|l| (m[l].to_string(), *error)));
                    }
                }
                let msg_y = y + top + ch + ui.px(LABEL_GAP);
                let cell_h = top + ch + if message.is_empty() { 0 } else { ui.px(LABEL_GAP) + message.len() as i32 * small_h - ui.px(SMALL_LINE_GAP) };
                row_h = row_h.max(cell_h);
                let label = (!f.is_checkbox()).then_some((x, y, w));
                self.slots[i] = Slot { label, control, message, message_at: (x, msg_y), bottom: y + cell_h };
                if let Some(j) = next {
                    self.slots[j].bottom = y + cell_h;
                }
            }
            y += row_h;
        }
        y - r.y
    }

    /// Draws the fields into `r`, without the buttons; the height they took.
    pub fn draw_fields(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect) -> i32 {
        self.canvas = Rect::new(0, 0, c.width(), c.height());
        let h = self.lay(ui, r);
        let t = ui.theme;
        let rad = CONTROL_RADIUS * ui.scale;
        let focus = if self.focused { Some(self.focus) } else { None };

        // The groups' titles: in capitals, with a rule to the right edge.
        for (g, row) in &self.titles {
            let tw = ui.text.draw(c, (row.x, row.y), &self.groups[*g], Face::Caps, t.fg_muted, row.w);
            let rx = row.x + tw + ui.px(GAP);
            if rx < row.right() {
                c.fill(Rect::new(rx, row.y + row.h / 2, row.right() - rx, 1), t.line);
            }
        }

        let label_h = LABEL.height(ui);
        let small_h = ui.line_h(Face::Small) + ui.px(SMALL_LINE_GAP);
        for i in 0..self.fields.len() {
            let slot = self.slots[i].clone();
            let control = slot.control;
            let has_focus = focus == Some(Focus::Field(i));
            let hovered = self.hover == Some(i);
            let open = self.menu.as_ref().is_some_and(|(k, _)| *k == i);
            let f = &mut self.fields[i];
            if let Some((lx, ly, lw)) = slot.label {
                let lr = Rect::new(lx, ly, lw, label_h);
                ui.text.draw(c, (lx, ui.text_y(lr, Face::Small)), &f.label, Face::Small, t.fg_muted, lw);
            }
            match &mut f.control {
                // The field draws its own box and, with the focus, its ring.
                Control::Text { input, .. } => input.draw(c, ui, control),
                Control::Choice { options, chosen, dots } => {
                    if has_focus || open {
                        focus_ring(c, ui, control, rad, t.raised);
                    }
                    control_box(c, ui, control, t.line_strong, if hovered { t.hover } else { t.field });
                    let pad = ui.px(TEXT_INSET);
                    let mut x = control.x + pad;
                    if let Some(Some(color)) = dots.get(*chosen) {
                        x = dot(c, ui, control, x, DOT_SIZE, *color, true) + ui.px(GAP);
                    }
                    let text = options.get(*chosen).map_or("", String::as_str);
                    let room = control.right() - x - pad - ui.px(CHEVRON_ROOM);
                    ui.text.draw(c, (x, ui.text_y(control, Face::Sans)), text, Face::Sans, t.fg, room.max(0));
                    let at = Rect::new(control.right() - pad - ui.px(CHEVRON_X), control.y, 0, control.h);
                    icons::draw_sized(c, ui, Icon::Chevron(Dir::Down), at, CHEVRON, t.fg_muted);
                }
                Control::Checkbox(on) => {
                    let s = ui.px(CHECKBOX_SIZE);
                    let b = Rect::new(control.x, control.y + (control.h - s) / 2, s, s);
                    if has_focus {
                        focus_ring(c, ui, b, checkbox_radius(ui), t.raised);
                    }
                    checkbox(c, ui, b, *on, if hovered { t.accent } else { t.line_strong });
                    let lx = b.right() + ui.px(GAP);
                    // Cut in its middle where it is too long: two switches often differ at the end.
                    let room = (control.right() - lx).max(0);
                    let label = ui.text.fit_middle(&f.label, Face::Sans, room).into_owned();
                    ui.text.draw(c, (lx, ui.text_y(control, Face::Sans)), &label, Face::Sans, t.fg, room);
                }
            }
            let (mx, mut my) = slot.message_at;
            for (line, error) in &slot.message {
                ui.text.draw(c, (mx, my), line, Face::Small, if *error { t.error } else { t.fg_muted }, r.right() - mx);
                my += small_h;
            }
        }

        // The buttons beside fields.
        for k in 0..self.sides.len() {
            let s = &self.sides[k];
            let (rect, label) = (s.rect, s.label.clone());
            let look = ButtonLook { hovered: self.side_hover == Some(k), focused: focus == Some(Focus::Side(k)), ..ButtonLook::plain(t.raised) };
            draw_button(c, ui, rect, &label, look);
        }
        h
    }

    /// Draws the buttons in a footer `r`, centred in its height: the left ones from its left,
    /// the others ending at its right. A button whose value `live` says no to is drawn
    /// inactive, as is a button that waits while the form is not armed.
    pub fn draw_buttons(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect, live: impl Fn(&B) -> bool) {
        let focused_button = match (self.focused, self.focus) {
            (true, Focus::Button(k)) => Some(k),
            _ => None,
        };
        let armed = self.armed(ui.now);
        self.drawn_waiting = self.arm_at.is_some() && !armed;
        let waits = &self.waits;
        let y = r.y + (r.h - ButtonRow::<B>::height(ui)) / 2;
        self.buttons.draw(c, ui, (r.x, r.right(), y), focused_button, |k, value| live(value) && (armed || !waits.contains(&k)));
    }

    /// The width the buttons set apart at the footer's left take, with the gap after them.
    pub fn left_buttons_width(&self, ui: &mut Ui) -> i32 {
        self.buttons.left_width(ui)
    }

    /// The width the footer's right buttons take.
    pub fn right_buttons_width(&self, ui: &mut Ui) -> i32 {
        self.buttons.right_width(ui)
    }

    /// Whether a choice's options are open. They take every input until they close, and they
    /// stay where they opened, so a container that scrolls the fields keeps them still meanwhile.
    pub fn choice_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Re-anchors an open choice menu to its field's current slot rect after the dialog scrolled
    /// it into view.
    pub fn reanchor_menu(&mut self) {
        if let Some((i, _)) = self.menu {
            self.open_menu(i);
        }
    }

    /// Draws a choice's open options, over everything.
    pub fn draw_menu(&mut self, c: &mut Canvas, ui: &mut Ui) {
        if let Some((_, m)) = &mut self.menu {
            m.draw(c, ui, self.canvas);
        }
    }

    fn open_menu(&mut self, i: usize) {
        let Control::Choice { options, chosen, .. } = &self.fields[i].control else { return };
        let chosen = *chosen;
        let items = options.iter().enumerate().map(|(k, o)| Entry::Item(MenuItem::new(o, "").checked(k == chosen), k)).collect();
        let r = self.slots.get(i).map(|s| s.control).unwrap_or_default();
        let mut m = Menu::with_flip(items, (r.x, r.bottom() + 2), (r.right(), r.y - 2)).min_width(r.w);
        m.set_hovered(Some(chosen));
        self.menu = Some((i, m));
    }

    fn step_choice(&mut self, i: usize, by: isize) -> Reply<FormAction<B>> {
        let Control::Choice { options, chosen, .. } = &mut self.fields[i].control else { return Reply::Handled };
        let n = options.len() as isize;
        let k = (*chosen as isize + by).clamp(0, (n - 1).max(0)) as usize;
        if k == *chosen {
            return Reply::Handled;
        }
        *chosen = k;
        Reply::Action(FormAction::Changed(i))
    }

    /// Toggles checkbox `i`.
    fn toggle(&mut self, i: usize) -> Reply<FormAction<B>> {
        if let Control::Checkbox(on) = &mut self.fields[i].control {
            *on = !*on;
        }
        Reply::Action(FormAction::Changed(i))
    }

    fn hit(&self, x: f64, y: f64) -> Option<Focus> {
        if self.in_view(x, y) {
            if let Some(i) = self.slots.iter().position(|s| s.control.contains(x, y)) {
                return Some(Focus::Field(i));
            }
            if let Some(k) = self.sides.iter().position(|s| s.rect.contains(x, y)) {
                return Some(Focus::Side(k));
            }
        }
        self.buttons.hit(x, y).map(Focus::Button)
    }

    pub fn handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) -> Reply<FormAction<B>> {
        // An open choice takes everything.
        if let Some((i, m)) = &mut self.menu {
            let i = *i;
            return match m.handle(ui, host, input) {
                Reply::Action(MenuAction::Chosen(k)) => {
                    self.menu = None;
                    self.picked = Some(i);
                    let changed = self.choice(i) != k;
                    self.set_choice(i, k);
                    if changed { Reply::Action(FormAction::Changed(i)) } else { Reply::Redraw }
                }
                Reply::Action(MenuAction::Closed) => {
                    self.menu = None;
                    Reply::Redraw
                }
                other => other.forget(),
            };
        }
        match input {
            Input::Key(k) if self.acts_unseen(k) => Reply::Redraw,
            Input::Key(k) => {
                // The focused field first: a text field leaves Tab, Esc and Enter to the form
                // unless the input method composes.
                let taken = match self.focus {
                    Focus::Field(i) if i < self.fields.len() => self.field_key(ui, host, i, input),
                    _ => Reply::Ignored,
                };
                if taken.handled() { taken } else { self.form_key(host, k, ui.now) }
            }
            Input::Ime(_) => match self.focus {
                Focus::Field(i) if self.input(i).is_some() => self.field_key(ui, host, i, input),
                _ => Reply::Ignored,
            },
            Input::Press { x, y, button: b, .. } => {
                let Some(hit) = self.hit(*x, *y) else { return Reply::Ignored };
                if *b != MouseButton::Left {
                    return Reply::Handled;
                }
                // A form that arms keeps the focus off a button clicked: where it was, a stray
                // Enter answers nothing.
                let keep = self.arm_at.is_some() && matches!(hit, Focus::Button(_));
                if hit != self.focus && !keep {
                    self.set_focus(host, hit);
                }
                match hit {
                    Focus::Button(k) => self.press(k, ui.now),
                    Focus::Side(k) => self.press_side(k),
                    Focus::Outer(_) => Reply::Handled,
                    Focus::Field(i) => match &mut self.fields[i].control {
                        Control::Checkbox(_) => self.toggle(i),
                        Control::Choice { .. } => {
                            self.open_menu(i);
                            Reply::Redraw
                        }
                        Control::Text { input: f, .. } => {
                            f.handle(ui, host, input);
                            Reply::Redraw
                        }
                    },
                }
            }
            Input::PointerMove { x, y } => {
                let shown = self.in_view(*x, *y);
                let h = self.slots.iter().position(|s| shown && s.control.contains(*x, *y));
                let mut changed = std::mem::replace(&mut self.hover, h) != h;
                let side = self.sides.iter().position(|s| shown && s.rect.contains(*x, *y));
                changed |= std::mem::replace(&mut self.side_hover, side) != side;
                changed |= self.buttons.pointer_move(*x, *y);
                // A drag selecting in the focused text field goes on outside it.
                if let Some(f) = self.focused_input() {
                    changed |= f.handle(ui, host, input).redraw();
                }
                Reply::changed(changed)
            }
            Input::Release { .. } => match self.focus {
                Focus::Field(i) => match self.input_mut(i) {
                    Some(f) => f.handle(ui, host, input).map(|_| FormAction::Changed(i)),
                    None => Reply::Ignored,
                },
                _ => Reply::Ignored,
            },
            Input::PointerLeft => Reply::changed(self.hover.take().is_some() | self.side_hover.take().is_some() | self.buttons.set_hover(None)),
            _ => Reply::Ignored,
        }
    }

    /// A key the focused field left at `now`: Tab moves on, Esc cancels, Enter presses a button
    /// (the run key the default one, from anywhere, once the form is armed); on a button Space
    /// presses it, and Left and Right move to the next one.
    fn form_key(&mut self, host: &mut dyn Host, k: &KeyInput, now: Instant) -> Reply<FormAction<B>> {
        let ctrl = k.mods.control_key();
        match (&k.key, self.focus) {
            (Key::Named(NamedKey::Tab), _) if !ctrl && !k.mods.alt_key() => {
                if let Some(next) = self.ring().next(self.focus, k.mods.shift_key()) {
                    self.set_focus(host, next);
                }
                Reply::Redraw
            }
            (Key::Named(NamedKey::Escape), _) => Reply::Action(FormAction::Cancel),
            // Before the form is armed the run key presses nothing, whichever button it would.
            _ if is_run_key(k) && !self.armed(now) => Reply::Handled,
            _ if is_run_key(k) => self.buttons.default_button().map_or(Reply::Handled, |b| self.press(b, now)),
            // The run key held, or with Shift or Alt: nothing.
            (Key::Named(NamedKey::Enter), _) if ctrl => Reply::Handled,
            (Key::Named(NamedKey::Enter), Focus::Button(b)) => self.press(b, now),
            (Key::Named(NamedKey::Enter | NamedKey::Space), Focus::Side(s)) if !ctrl => self.press_side(s),
            (Key::Named(NamedKey::Enter), Focus::Field(_)) if self.quiet_enter => Reply::Handled,
            (Key::Named(NamedKey::Enter), Focus::Field(_)) => self.buttons.default_button().map_or(Reply::Handled, |b| self.press(b, now)),
            (Key::Named(NamedKey::Space), Focus::Button(b)) => self.press(b, now),
            (Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight), Focus::Button(b)) => {
                self.focus = Focus::Button(self.buttons.step(b, k.key == Key::Named(NamedKey::ArrowRight)));
                Reply::Redraw
            }
            _ => Reply::Ignored,
        }
    }

    fn field_key(&mut self, ui: &mut Ui, host: &mut dyn Host, i: usize, input: &Input) -> Reply<FormAction<B>> {
        let changed = |_: FieldAction| FormAction::Changed(i);
        match (&mut self.fields[i].control, input) {
            (Control::Choice { .. }, Input::Key(k)) => match &k.key {
                Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowUp) => self.step_choice(i, -1),
                Key::Named(NamedKey::ArrowRight | NamedKey::ArrowDown) if !k.mods.alt_key() => self.step_choice(i, 1),
                Key::Named(NamedKey::Space | NamedKey::ArrowDown) => {
                    self.open_menu(i);
                    Reply::Redraw
                }
                _ => Reply::Ignored,
            },
            (Control::Checkbox(_), Input::Key(k)) if k.key == Key::Named(NamedKey::Space) => self.toggle(i),
            (Control::Checkbox(_) | Control::Choice { .. }, _) => Reply::Ignored,
            (Control::Text { input: f, number: true }, Input::Key(k)) => {
                // Digits only: other typed text, and a paste that is not a number, do nothing.
                if let Some(t) = &k.text
                    && !k.mods.control_key()
                    && t.chars().any(|c| !c.is_control() && !c.is_ascii_digit())
                {
                    return Reply::Handled;
                }
                if k.mods.control_key() && matches!(&k.key, Key::Character(c) if c.eq_ignore_ascii_case("v")) {
                    let paste = host.paste_text().unwrap_or_default();
                    let paste = paste.trim();
                    if !paste.is_empty() && paste.chars().all(|c| c.is_ascii_digit()) {
                        f.insert(paste);
                        return Reply::Action(FormAction::Changed(i));
                    }
                    return Reply::Handled;
                }
                f.handle(ui, host, input).map(changed)
            }
            (Control::Text { number: true, .. }, Input::Ime(_)) => Reply::Handled,
            (Control::Text { input: f, .. }, _) => f.handle(ui, host, input).map(changed),
        }
    }
}

#[cfg(test)]
mod tests;
