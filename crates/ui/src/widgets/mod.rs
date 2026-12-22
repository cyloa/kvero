//! Widgets drawn on the canvas, and the one protocol they share.
//!
//! # The protocol
//!
//! A widget is a plain state struct the caller owns. It has no idea where it sits or whether it
//! has the focus until the caller says so, and it never reaches for the window itself:
//!
//! - **Drawing:** `draw(&mut self, c: &mut Canvas, ui: &mut Ui, r: Rect)` draws the widget into
//!   `r` (physical pixels) and remembers `r` for hit testing until the next draw. A widget that
//!   reads its rows from the caller takes them as one more argument (the grid a
//!   `&dyn GridSource`, the text view a `&dyn TextSource`). Overlays
//!   (menu, palette, dialog, tooltip, the editor's completion popup) are given the whole window
//!   and place themselves in it.
//! - **Input:** `handle(&mut self, ui: &mut Ui, host: &mut dyn Host, input: &Input) ->
//!   Reply<Action>` takes one [`Input`] and says what came of it ([`Reply`]): ignored (the
//!   caller may give it to someone else, as a text field ignores Enter), handled, handled and to
//!   be redrawn, or an action for the caller (a row chosen, a tab closed). Keys reach only the
//!   widget the caller gives them to; pointer input is given to the widget under the pointer, or
//!   to the one that took the button press until its release.
//! - **Focus:** `set_focused(&mut self, host: &mut dyn Host, focused: bool)` where focus matters.
//!   A text field turns the input method on with it and off without it.
//! - **Animation:** a widget that glides has `animate(&mut self, now) -> bool` (moved; another
//!   frame wanted while `animating()`), as the window's [`App`](crate::window::App) does. Nothing
//!   animates at rest, the caret does not blink: an idle window draws nothing and uses no CPU.
//! - **Time:** [`Ui::now`] is the time of the event or frame, so tests decide what time it is.
//!   [`Ui::glide`] says whether steps glide there or jump, so tests turn glides off: a widget's
//!   scroll views follow the last `Ui` they were drawn or handled with, as they follow its scale.
//!
//! [`Host`] is what a widget may ask of the window: the input method and the clipboard. The
//! window's [`Context`] is one; [`MemoryHost`] is another for tests, which records what was asked.
//!
//! The panels over the whole window (palette, key sheet, form dialog, and the application's own, such as
//! its request card) are [`Overlay`]s, so the application stacks them and focuses, draws and
//! animates each alike. The modal ones are drawn in one [`frame`], and their controls are a
//! [`form::Form`]: the fields, the button row of [`buttons`], the Tab order and the default
//! button. A key goes to their focused text field first, the container acting only on what the
//! field leaves.
//!
//! Every widget that scrolls lays its content out on a [`scroll::ScrollView`], which owns the
//! offsets and their glides, the wheel, the bars and showing a part of the content; lists and
//! trees share [`list::Rows`] on top of it, and read-only text is a [`textview::TextView`].
//!
//! What the widgets paint alike (a floating panel, chips, keycaps, marked text) is in
//! [`paint`], and named from here; the marks they draw (×, +, checks, chevrons) are
//! [`icons`](crate::icons).

mod paint;

pub mod buttons;
pub mod chart;
pub mod code_box;
pub mod dialog;
pub mod editor;
pub mod form;
pub mod form_dialog;
pub mod frame;
pub mod grid;
pub mod key_sheet;
pub mod list;
pub mod menu;
pub mod overlay;
pub mod palette;
pub mod scroll;
pub mod scrollbar;
pub mod splitter;
pub mod statusbar;
pub mod tabs;
pub mod textfield;
pub mod textview;
pub mod tooltip;
pub mod tree;

#[cfg(test)]
mod snapshots;

/// A picture for [`Host::copy_image`]: the platform's, so a host hands it on as it is.
pub use kvero_platform::clipboard::Picture;
pub use overlay::Overlay;
pub use paint::*;

use crate::canvas::Rect;
use crate::text::{Face, Text};
use crate::theme::Theme;
use crate::window::{Context, Event, Ime, ImePurpose, Key, KeyCode, ModifiersState, MouseButton, NamedKey, PhysicalKey};
use std::time::{Duration, Instant};

/// Presses closer than this in time (and a few pixels apart) count as a double or triple click.
pub const MULTI_CLICK: Duration = Duration::from_millis(400);

/// What every widget draws and measures with.
pub struct Ui<'a> {
    pub text: &'a mut Text,
    pub theme: &'a Theme,
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// The time of the event being handled or the frame being drawn.
    pub now: Instant,
    /// Whether steps (the wheel, the keys, a page on a scrollbar) glide to where they go, as in
    /// the window, or jump there at once, as tests want them to.
    pub glide: bool,
}

impl Ui<'_> {
    /// `v` logical pixels in physical ones.
    pub fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    /// The height of a line of text in `face`.
    pub fn line_h(&self, face: Face) -> i32 {
        self.text.metrics(face).height
    }

    /// The top of a line of `face` text centred in `r`.
    pub fn text_y(&self, r: Rect, face: Face) -> i32 {
        r.y + (r.h - self.line_h(face)) / 2
    }
}

/// What a widget may ask of the window it is in.
pub trait Host {
    /// Lets the input method send preedit and commits: only while a text field has the focus.
    fn set_ime_allowed(&mut self, allowed: bool);
    /// Where the caret is, in physical pixels, for the input method's candidate window.
    fn set_ime_cursor_area(&mut self, r: Rect);
    /// What the focused field holds, for the input method: a password field says so, and an
    /// input method that listens keeps what is typed there out of its suggestions and history.
    /// A host without an input method ignores it.
    fn set_ime_purpose(&mut self, _purpose: ImePurpose) {}
    /// Puts text on the clipboard. The error says why it could not, for the caller to show:
    /// no display, or no clipboard tool installed.
    fn copy_text(&mut self, text: &str) -> Result<(), String>;
    /// Puts a picture on the clipboard (a chart, as PNG and as the system's bitmap). The error
    /// says why it could not, as for text. A host without a clipboard for pictures says so.
    fn copy_image(&mut self, _picture: &Picture) -> Result<(), String> {
        Err("no clipboard for pictures here".into())
    }
    /// The clipboard's text, if it holds any.
    fn paste_text(&mut self) -> Option<String>;
    /// How many copies, of text or of a picture, were asked of the clipboard through this
    /// host, whether they worked or not. Work that copies late (a picture made on a thread of
    /// its own) compares it with what it was when asked for, and leaves the clipboard to a
    /// copy that came meanwhile, wherever that came from.
    fn copies(&self) -> u64;
    /// Says that a copy failed, with the error [`Host::copy_text`] gave, for a widget that has
    /// nowhere to show it (a text field): the host keeps it for the application to show (see
    /// [`Host::take_copy_failure`]). A host without an application ignores it.
    fn copy_failed(&mut self, _error: &str) {}
    /// The failed copy [`Host::copy_failed`] was last told of, once: the application asks
    /// after each input and shows it in the status bar.
    fn take_copy_failure(&mut self) -> Option<String> {
        None
    }
}

impl Host for Context<'_> {
    fn set_ime_allowed(&mut self, allowed: bool) {
        Context::set_ime_allowed(self, allowed);
    }

    fn set_ime_cursor_area(&mut self, r: Rect) {
        Context::set_ime_cursor_area(self, r);
    }

    fn set_ime_purpose(&mut self, purpose: ImePurpose) {
        Context::set_ime_purpose(self, purpose);
    }

    fn copy_text(&mut self, text: &str) -> Result<(), String> {
        self.count_copy();
        kvero_platform::clipboard::copy_text(text).map_err(|e| {
            eprintln!("kvero: copy failed: {e}");
            e.to_string()
        })
    }

    fn copy_image(&mut self, picture: &Picture) -> Result<(), String> {
        self.count_copy();
        kvero_platform::clipboard::copy_image(picture).map_err(|e| {
            eprintln!("kvero: copying a picture failed: {e}");
            e.to_string()
        })
    }

    fn paste_text(&mut self) -> Option<String> {
        kvero_platform::clipboard::read_text()
    }

    fn copies(&self) -> u64 {
        Context::copies(self)
    }

    fn copy_failed(&mut self, error: &str) {
        Context::set_copy_failure(self, error);
    }

    fn take_copy_failure(&mut self) -> Option<String> {
        Context::take_copy_failure(self)
    }
}

/// A host without a window: a clipboard in memory, and a record of what the input method was
/// told. For tests, and for widgets drawn offscreen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryHost {
    pub ime_allowed: bool,
    pub ime_area: Option<Rect>,
    /// How many times the caret's area was set.
    pub ime_area_updates: usize,
    pub ime_purpose: ImePurpose,
    pub clipboard: Option<String>,
    /// The PNG of the picture last copied, and its size. A copy of a picture replaces the text
    /// on the clipboard, and a copy of text the picture, as on a system's clipboard.
    pub picture: Option<(u32, u32, Vec<u8>)>,
    /// Set, copying fails with this error and leaves the clipboard as it is: a session
    /// without a clipboard tool.
    pub copy_error: Option<String>,
    /// The failed copy a widget said it could not show (see [`Host::copy_failed`]).
    pub copy_failure: Option<String>,
    /// How many copies were asked for, failed ones too (see [`Host::copies`]).
    pub copies: u64,
}

impl Host for MemoryHost {
    fn set_ime_allowed(&mut self, allowed: bool) {
        self.ime_allowed = allowed;
        if !allowed {
            self.ime_area = None;
        }
    }

    fn set_ime_cursor_area(&mut self, r: Rect) {
        self.ime_area = Some(r);
        self.ime_area_updates += 1;
    }

    fn set_ime_purpose(&mut self, purpose: ImePurpose) {
        self.ime_purpose = purpose;
    }

    fn copy_text(&mut self, text: &str) -> Result<(), String> {
        self.copies += 1;
        if let Some(e) = &self.copy_error {
            return Err(e.clone());
        }
        self.clipboard = Some(text.to_string());
        self.picture = None;
        Ok(())
    }

    fn copy_image(&mut self, picture: &Picture) -> Result<(), String> {
        self.copies += 1;
        if let Some(e) = &self.copy_error {
            return Err(e.clone());
        }
        self.picture = Some((picture.width, picture.height, picture.png.to_vec()));
        self.clipboard = None;
        Ok(())
    }

    fn paste_text(&mut self) -> Option<String> {
        self.clipboard.clone()
    }

    fn copies(&self) -> u64 {
        self.copies
    }

    fn copy_failed(&mut self, error: &str) {
        self.copy_failure = Some(error.to_string());
    }

    fn take_copy_failure(&mut self) -> Option<String> {
        self.copy_failure.take()
    }
}

/// A key press, as a widget sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyInput {
    /// What the key means on the layout; with Ctrl, a letter key of a non-Latin layout comes as
    /// its Latin letter (see `InputState::translate`).
    pub key: Key,
    /// The text the key types, if any (winit's `KeyEvent::text`).
    pub text: Option<String>,
    pub mods: ModifiersState,
    pub repeat: bool,
}

impl KeyInput {
    /// Whether it asks for the menu of what the cursor is on: the Menu key, or Shift+F10, as
    /// many laptops have no Menu key.
    pub fn asks_for_menu(&self) -> bool {
        let plain = !self.mods.control_key() && !self.mods.alt_key() && !self.mods.super_key();
        match self.key {
            Key::Named(NamedKey::ContextMenu) => true,
            Key::Named(NamedKey::F10) => plain && self.mods.shift_key(),
            _ => false,
        }
    }
}

/// Input for a widget, translated from window events (see [`InputState`]). Positions are in
/// physical pixels, in window coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Key(KeyInput),
    Ime(Ime),
    PointerMove {
        x: f64,
        y: f64,
    },
    /// A button pressed; `clicks` counts presses in quick succession at about the same place:
    /// 2 for a double click, 3 for a triple click.
    Press {
        x: f64,
        y: f64,
        button: MouseButton,
        clicks: u8,
        mods: ModifiersState,
    },
    Release {
        x: f64,
        y: f64,
        button: MouseButton,
    },
    /// A mouse wheel, in lines (positive is up or left, as winit has it).
    WheelLines {
        x: f32,
        y: f32,
        mods: ModifiersState,
    },
    /// A touchpad, in pixels (positive is up or left).
    WheelPixels {
        x: f64,
        y: f64,
    },
    PointerLeft,
}

impl Input {
    /// A named key with modifiers.
    pub fn named(key: NamedKey, mods: ModifiersState) -> Input {
        let text = match key {
            NamedKey::Space => Some(" ".to_string()),
            NamedKey::Enter => Some("\r".to_string()),
            NamedKey::Tab => Some("\t".to_string()),
            _ => None,
        };
        Input::Key(KeyInput { key: Key::Named(key), text, mods, repeat: false })
    }

    /// A character key that types `s`, without modifiers.
    pub fn typed(s: &str) -> Input {
        Input::Key(KeyInput { key: Key::Character(s.into()), text: Some(s.to_string()), mods: ModifiersState::empty(), repeat: false })
    }

    /// A character key with modifiers held (Ctrl+Z is `Input::chord("z", CONTROL)`): no text.
    pub fn chord(s: &str, mods: ModifiersState) -> Input {
        Input::Key(KeyInput { key: Key::Character(s.into()), text: None, mods, repeat: false })
    }

    /// Where the pointer is, for input that has a position.
    pub fn position(&self) -> Option<(f64, f64)> {
        match *self {
            Input::PointerMove { x, y } | Input::Press { x, y, .. } | Input::Release { x, y, .. } => Some((x, y)),
            _ => None,
        }
    }
}

/// Turns window events into [`Input`]: keeps the modifiers and the pointer position, and counts
/// clicks. One per window.
#[derive(Clone, Debug, Default)]
pub struct InputState {
    pub mods: ModifiersState,
    pub pointer: (f64, f64),
    /// The last press: when, where, which button, and how many it made.
    last_press: Option<(Instant, (f64, f64), MouseButton, u8)>,
}

impl InputState {
    /// The input `ev` gives at `now`, if it is input for widgets. Modifier changes are kept
    /// here and come with the keys, presses and wheel turns that follow.
    pub fn translate(&mut self, ev: &Event, now: Instant) -> Option<Input> {
        match ev {
            Event::Modifiers(m) => {
                self.mods = *m;
                None
            }
            Event::Key(k) if k.state == crate::window::ElementState::Pressed => Some(Input::Key(KeyInput {
                key: shortcut_key(&k.logical_key, k.physical_key, self.mods),
                text: k.text.as_ref().map(|t| t.to_string()),
                mods: self.mods,
                repeat: k.repeat,
            })),
            Event::Key(_) => None,
            Event::Ime(ime) => Some(Input::Ime(ime.clone())),
            &Event::PointerMoved { x, y } => {
                self.pointer = (x, y);
                Some(Input::PointerMove { x, y })
            }
            Event::PointerLeft => Some(Input::PointerLeft),
            &Event::Button { button, pressed: true } => {
                let (x, y) = self.pointer;
                let near = |p: (f64, f64)| (p.0 - x).abs() <= 4.0 && (p.1 - y).abs() <= 4.0;
                let clicks = match self.last_press {
                    Some((t, p, b, n)) if b == button && near(p) && now.saturating_duration_since(t) < MULTI_CLICK => n % 3 + 1,
                    _ => 1,
                };
                self.last_press = Some((now, (x, y), button, clicks));
                Some(Input::Press { x, y, button, clicks, mods: self.mods })
            }
            &Event::Button { button, pressed: false } => Some(Input::Release { x: self.pointer.0, y: self.pointer.1, button }),
            &Event::WheelLines { x, y } => Some(Input::WheelLines { x, y, mods: self.mods }),
            &Event::WheelPixels { x, y } => Some(Input::WheelPixels { x, y }),
            Event::CloseRequested | Event::Focused(_) => None,
        }
    }
}

/// The letter keys, in the order of the letters they type on a US layout.
const LETTER_KEYS: [KeyCode; 26] = [
    KeyCode::KeyA,
    KeyCode::KeyB,
    KeyCode::KeyC,
    KeyCode::KeyD,
    KeyCode::KeyE,
    KeyCode::KeyF,
    KeyCode::KeyG,
    KeyCode::KeyH,
    KeyCode::KeyI,
    KeyCode::KeyJ,
    KeyCode::KeyK,
    KeyCode::KeyL,
    KeyCode::KeyM,
    KeyCode::KeyN,
    KeyCode::KeyO,
    KeyCode::KeyP,
    KeyCode::KeyQ,
    KeyCode::KeyR,
    KeyCode::KeyS,
    KeyCode::KeyT,
    KeyCode::KeyU,
    KeyCode::KeyV,
    KeyCode::KeyW,
    KeyCode::KeyX,
    KeyCode::KeyY,
    KeyCode::KeyZ,
];

/// The key a press stands for. With Ctrl held (and not Alt), a letter key that types something
/// outside ASCII, as on a Cyrillic, Greek or Hebrew layout, stands for the Latin letter on the
/// same key, so Ctrl+C, V, X, Z, A and the application's shortcuts work on every layout. Keys
/// that type ASCII keep their meaning, so Dvorak or AZERTY keep their own letters.
fn shortcut_key(logical: &Key, physical: PhysicalKey, mods: ModifiersState) -> Key {
    let foreign = matches!(logical, Key::Character(c) if !c.is_ascii());
    if !foreign || !mods.control_key() || mods.alt_key() {
        return logical.clone();
    }
    let PhysicalKey::Code(code) = physical else { return logical.clone() };
    let Some(i) = LETTER_KEYS.iter().position(|&k| k == code) else { return logical.clone() };
    let latin = (b'a' + i as u8) as char;
    let latin = if mods.shift_key() { latin.to_ascii_uppercase() } else { latin };
    Key::Character(latin.to_string().into())
}

/// What came of an input.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply<A> {
    /// Not for this widget: the caller may give it to another.
    Ignored,
    /// Taken, and nothing shows differently.
    Handled,
    /// Taken; draw again.
    Redraw,
    /// Something for the caller to act on (draw again too).
    Action(A),
}

impl<A> Reply<A> {
    /// Whether the widget took the input.
    pub fn handled(&self) -> bool {
        !matches!(self, Reply::Ignored)
    }

    /// Whether a new frame is wanted.
    pub fn redraw(&self) -> bool {
        matches!(self, Reply::Redraw | Reply::Action(_))
    }

    pub fn action(self) -> Option<A> {
        match self {
            Reply::Action(a) => Some(a),
            _ => None,
        }
    }

    /// `Redraw` when `changed`, else `Handled`.
    pub fn changed(changed: bool) -> Reply<A> {
        if changed { Reply::Redraw } else { Reply::Handled }
    }

    /// The same reply, an action turned into a redraw: for a widget inside another whose
    /// actions the outer one does not pass on.
    pub fn forget<B>(self) -> Reply<B> {
        match self {
            Reply::Ignored => Reply::Ignored,
            Reply::Handled => Reply::Handled,
            Reply::Redraw | Reply::Action(_) => Reply::Redraw,
        }
    }

    /// The same reply with another kind of action.
    pub fn map<B>(self, f: impl FnOnce(A) -> B) -> Reply<B> {
        match self {
            Reply::Ignored => Reply::Ignored,
            Reply::Handled => Reply::Handled,
            Reply::Redraw => Reply::Redraw,
            Reply::Action(a) => Reply::Action(f(a)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Modifiers come along with what follows; presses close in time and place count up to a
    /// triple click and start over; far apart or late, they count one.
    #[test]
    fn input_state_counts_clicks() {
        let t0 = Instant::now();
        let mut st = InputState::default();
        assert_eq!(st.translate(&Event::Modifiers(ModifiersState::SHIFT), t0), None);
        assert_eq!(st.translate(&Event::PointerMoved { x: 10.0, y: 20.0 }, t0), Some(Input::PointerMove { x: 10.0, y: 20.0 }));
        let press =
            |st: &mut InputState, ms: u64| match st.translate(&Event::Button { button: MouseButton::Left, pressed: true }, t0 + Duration::from_millis(ms)) {
                Some(Input::Press { clicks, mods, x, y, .. }) => {
                    assert_eq!((mods, x, y), (ModifiersState::SHIFT, st.pointer.0, st.pointer.1));
                    clicks
                }
                other => panic!("{other:?}"),
            };
        assert_eq!([press(&mut st, 0), press(&mut st, 100), press(&mut st, 200), press(&mut st, 300)], [1, 2, 3, 1]);
        assert_eq!(press(&mut st, 1000), 1, "too late");
        st.translate(&Event::PointerMoved { x: 30.0, y: 20.0 }, t0);
        assert_eq!(press(&mut st, 1100), 1, "too far");
        assert_eq!(
            st.translate(&Event::Button { button: MouseButton::Left, pressed: false }, t0),
            Some(Input::Release { x: 30.0, y: 20.0, button: MouseButton::Left })
        );
        assert_eq!(st.translate(&Event::WheelLines { x: 0.0, y: -1.0 }, t0), Some(Input::WheelLines { x: 0.0, y: -1.0, mods: ModifiersState::SHIFT }));
        assert_eq!(st.translate(&Event::Focused(true), t0), None);
        assert_eq!(st.translate(&Event::Ime(Ime::Commit("字".into())), t0), Some(Input::Ime(Ime::Commit("字".into()))));
    }

    /// With Ctrl, a key that types a Cyrillic, Greek or Hebrew letter stands for the Latin
    /// letter on the same key; ASCII layouts, plain typing, AltGr and other keys keep theirs.
    #[test]
    fn shortcuts_work_on_every_layout() {
        let ch = |s: &str| Key::Character(s.into());
        let code = PhysicalKey::Code;
        let ctrl = ModifiersState::CONTROL;
        assert_eq!(shortcut_key(&ch("с"), code(KeyCode::KeyC), ctrl), ch("c"), "Russian");
        assert_eq!(shortcut_key(&ch("ψ"), code(KeyCode::KeyC), ctrl), ch("c"), "Greek");
        assert_eq!(shortcut_key(&ch("ז"), code(KeyCode::KeyZ), ctrl), ch("z"), "Hebrew");
        assert_eq!(shortcut_key(&ch("Я"), code(KeyCode::KeyZ), ctrl | ModifiersState::SHIFT), ch("Z"), "Ctrl+Shift+Z");
        // Dvorak's Ctrl+C is where its C is; AZERTY's Ctrl+A where its A is.
        assert_eq!(shortcut_key(&ch("c"), code(KeyCode::KeyI), ctrl), ch("c"));
        assert_eq!(shortcut_key(&ch("a"), code(KeyCode::KeyQ), ctrl), ch("a"));
        // Typing, and AltGr (Ctrl+Alt), type what the layout says.
        assert_eq!(shortcut_key(&ch("с"), code(KeyCode::KeyC), ModifiersState::empty()), ch("с"));
        assert_eq!(shortcut_key(&ch("ł"), code(KeyCode::KeyL), ctrl | ModifiersState::ALT), ch("ł"));
        // Keys without a Latin letter (AZERTY's é on the 2), and named keys, stay.
        assert_eq!(shortcut_key(&ch("ж"), code(KeyCode::Semicolon), ctrl), ch("ж"));
        assert_eq!(shortcut_key(&ch("é"), code(KeyCode::Digit2), ctrl), ch("é"));
        let enter = Key::Named(NamedKey::Enter);
        assert_eq!(shortcut_key(&enter, code(KeyCode::Enter), ctrl), enter);
    }

    /// Replies: what they say, and what an outer widget makes of an inner one's.
    #[test]
    fn replies() {
        assert!(!Reply::<()>::Ignored.handled() && Reply::<()>::Handled.handled());
        assert!(Reply::Action(1).redraw() && !Reply::<u8>::Handled.redraw());
        assert_eq!(Reply::Action(1).forget::<()>(), Reply::Redraw);
        assert_eq!(Reply::Action(1).map(|v| v + 1), Reply::Action(2));
        assert_eq!(Reply::<()>::changed(false), Reply::Handled);
    }
}
