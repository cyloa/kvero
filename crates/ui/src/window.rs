//! The window: winit's event loop and a softbuffer surface, run for an [`App`] that draws into a
//! [`Canvas`]. The loop sleeps until input, a message from
//! another thread (through a [`Waker`]) or a deadline; every frame asks for a frame callback, so
//! animations run at the display's rate; and the pixel buffers give their memory back while
//! the window is not drawn (see `crate::idle`).
//!
//! [`Offscreen`] runs the same app without a window: one frame into a pixel buffer, for
//! snapshot tests and measurements.

mod os;

use crate::canvas::{Canvas, Rect};
use crate::idle::Idle;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};

pub use winit::event::{ElementState, Ime, KeyEvent, MouseButton};
pub use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
pub use winit::window::{CursorIcon, ImePurpose};

type Surface = softbuffer::Surface<Rc<Window>, Rc<Window>>;

/// The loop wakes at least this often while nothing else is due. winit hands over wakeups for
/// traffic on other queues of the display connection (softbuffer's, where the compositor
/// releases a buffer that `Idle` is waiting to give back) only with a finite deadline.
/// Recheck when updating winit or changing how the loop waits.
const LONGEST_SLEEP: Duration = Duration::from_secs(3600);

/// What the window tells the app, in physical pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The window's close button, or the compositor asking it to close. The app calls
    /// [`Context::exit`] to go.
    CloseRequested,
    /// A key pressed or released, never a synthetic one (keys held when the focus came).
    Key(KeyEvent),
    Modifiers(ModifiersState),
    PointerMoved {
        x: f64,
        y: f64,
    },
    PointerLeft,
    Button {
        button: MouseButton,
        pressed: bool,
    },
    /// A mouse wheel, in lines (one notch is one; winit's sign: positive is up or left).
    WheelLines {
        x: f32,
        y: f32,
    },
    /// A touchpad, in pixels (positive is up or left).
    WheelPixels {
        x: f64,
        y: f64,
    },
    /// Input method: preedit and commit. Only sent while allowed (see
    /// [`Context::set_ime_allowed`]).
    Ime(Ime),
    Focused(bool),
}

/// A program shown in a window (or offscreen). Every method runs on the UI thread.
pub trait App {
    /// What other threads send through the [`Waker`].
    type Msg: Send + 'static;

    /// The pixels per logical pixel; called before the first frame and when it changes.
    fn set_scale(&mut self, scale: f32);
    /// The window's size in physical pixels.
    fn resize(&mut self, w: u32, h: u32);
    /// Draws a whole frame.
    fn draw(&mut self, c: &mut Canvas);
    /// Moves animations on to `now`, before a frame is drawn. Whether another frame is wanted.
    fn animate(&mut self, _now: Instant) -> bool {
        false
    }
    /// Whether an animation is under way (a glide an event started), so frames are wanted.
    fn animating(&self) -> bool {
        false
    }
    /// Input. Whether the window needs a new frame.
    fn event(&mut self, cx: &mut Context, ev: Event) -> bool;
    /// A message from another thread. Whether the window needs a new frame.
    fn message(&mut self, cx: &mut Context, msg: Self::Msg) -> bool;
    /// Before the loop sleeps, and when the deadline from `wake_deadline` came. Whether the
    /// window needs a new frame (a message timed out, a tooltip is due).
    fn wake(&mut self, _cx: &mut Context) -> bool {
        false
    }
    /// When `wake` is to run next, if at all.
    fn wake_deadline(&self) -> Option<Instant> {
        None
    }
    /// The pointer shape over the window now.
    fn cursor(&self) -> CursorIcon {
        CursorIcon::Default
    }
    /// The window was not drawn for a while and gives its pixel buffers back (see
    /// `crate::idle`): the app gives back what it builds again when needed, such as its text's
    /// glyphs ([`crate::text::Text::release_memory`]), before the heap is trimmed.
    fn release_memory(&mut self) {}
    /// The window is going away, whichever way it ends.
    fn exiting(&mut self) {}
}

/// What the app may ask of its window while it handles something.
#[derive(Debug, Default)]
struct WindowState {
    scale: f32,
    ime_allowed: bool,
    ime_area: Option<Rect>,
    ime_purpose: ImePurpose,
    /// A failed copy a widget could not show, until the app takes it.
    copy_failure: Option<String>,
    /// How many copies were asked of the clipboard (see [`crate::widgets::Host::copies`]).
    copies: u64,
    /// The frame's colours the app last set.
    frame: Option<Frame>,
    exit: bool,
}

/// The window, as an event handler sees it.
pub struct Context<'a> {
    window: Option<&'a Window>,
    state: &'a mut WindowState,
}

impl Context<'_> {
    /// Pixels per logical pixel.
    pub fn scale(&self) -> f32 {
        self.state.scale
    }

    /// Lets the input method send preedit and commits ([`Event::Ime`]): on while a text field
    /// has the focus, off otherwise, so that keys elsewhere reach the app as keys.
    pub fn set_ime_allowed(&mut self, allowed: bool) {
        if self.state.ime_allowed != allowed {
            self.state.ime_allowed = allowed;
            if !allowed {
                self.state.ime_area = None;
            }
            if let Some(w) = self.window {
                w.set_ime_allowed(allowed);
            }
        }
    }

    /// What the focused field holds, for the input method (a password, or text). Only Wayland
    /// passes it on; elsewhere winit ignores it.
    pub fn set_ime_purpose(&mut self, purpose: ImePurpose) {
        if self.state.ime_purpose != purpose {
            self.state.ime_purpose = purpose;
            if let Some(w) = self.window {
                w.set_ime_purpose(purpose);
            }
        }
    }

    /// Keeps the error of a copy that failed in a widget with nowhere to show it (a text field),
    /// for the app to show after the input (see [`Context::take_copy_failure`]).
    pub fn set_copy_failure(&mut self, error: &str) {
        self.state.copy_failure = Some(error.to_string());
    }

    /// The failed copy last kept, once.
    pub fn take_copy_failure(&mut self) -> Option<String> {
        self.state.copy_failure.take()
    }

    /// How many copies were asked of the clipboard from this window, failed ones too.
    pub fn copies(&self) -> u64 {
        self.state.copies
    }

    /// One more copy asked of the clipboard.
    pub(crate) fn count_copy(&mut self) {
        self.state.copies += 1;
    }

    /// Where the caret is, in physical pixels, so the input method's candidate window opens
    /// next to it. Set again after every caret move.
    pub fn set_ime_cursor_area(&mut self, r: Rect) {
        if self.state.ime_area != Some(r) {
            self.state.ime_area = Some(r);
            if let Some(w) = self.window {
                w.set_ime_cursor_area(PhysicalPosition::new(r.x, r.y), PhysicalSize::new(r.w.max(1) as u32, r.h.max(1) as u32));
            }
        }
    }

    /// Colours the frame the system draws around the window ([`Frame`]): set again when the
    /// theme changes, so the title bar goes on looking like the app under it.
    pub fn set_frame(&mut self, frame: Frame) {
        if self.state.frame != Some(frame) {
            self.state.frame = Some(frame);
            if let Some(w) = self.window {
                os::apply_frame(w, frame);
            }
        }
    }

    /// The window as a dialog of the system's names the one it goes over: on Windows and X11.
    /// `None` on Wayland, where another process can only be told of a window through a protocol
    /// winit does not have, and with no window (offscreen).
    pub fn dialog_owner(&self) -> Option<kvero_platform::picker::Owner> {
        self.window.and_then(os::dialog_owner)
    }

    /// Closes the window and ends the loop once this event is handled.
    pub fn exit(&mut self) {
        self.state.exit = true;
    }
}

/// Wakes the UI thread with a message, from any thread. Sending fails once the window is gone.
pub struct Waker<M: 'static>(WakerKind<M>);

enum WakerKind<M: 'static> {
    Loop(EventLoopProxy<M>),
    /// Offscreen: messages wait until [`Offscreen::pump`].
    Channel(mpsc::Sender<M>),
}

impl<M: 'static> Clone for Waker<M> {
    fn clone(&self) -> Self {
        Waker(match &self.0 {
            WakerKind::Loop(p) => WakerKind::Loop(p.clone()),
            WakerKind::Channel(s) => WakerKind::Channel(s.clone()),
        })
    }
}

impl<M: Send + 'static> Waker<M> {
    /// Sends `msg` to the app; false once the window is gone.
    pub fn send(&self, msg: M) -> bool {
        match &self.0 {
            WakerKind::Loop(p) => p.send_event(msg).is_ok(),
            WakerKind::Channel(s) => s.send(msg).is_ok(),
        }
    }
}

/// How the window first appears.
#[derive(Clone, Debug)]
pub struct WindowOptions {
    pub title: String,
    /// The Wayland app id, for window rules. It is not set as the X11 class, which stays
    /// winit's default.
    pub app_id: String,
    /// Logical pixels.
    pub size: (f64, f64),
    pub min_size: (f64, f64),
    /// The colours of the frame the system draws, from the first frame on, so the window does
    /// not open in the system's colours first ([`Context::set_frame`]).
    pub frame: Option<Frame>,
    /// Windows: the number of the icon resource the program carries, for the title bar and the
    /// taskbar button. Elsewhere the desktop entry names the icon, and this is not used.
    pub icon_resource: Option<u16>,
}

impl Default for WindowOptions {
    fn default() -> Self {
        WindowOptions { title: "Kvero".into(), app_id: "kvero".into(), size: (1200.0, 760.0), min_size: (480.0, 300.0), frame: None, icon_resource: None }
    }
}

/// The colours of the window's frame where the system draws it: the title bar, its text and the
/// border, `0x00RRGGBB`. Only Windows draws one: Windows 11 takes the colours, Windows 10 only
/// whether it is light or dark, which also gives the caption buttons their colour. On Wayland
/// and X11 the compositor's decorations (or none) stay as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub title_bar: u32,
    pub title: u32,
    pub border: u32,
    pub light: bool,
}

struct Runner<A: App> {
    app: A,
    opts: WindowOptions,
    window: Option<(Rc<Window>, Surface)>,
    /// The size the surface was last given.
    size: (u32, u32),
    /// The pointer shape last set.
    cursor: CursorIcon,
    idle: Idle,
    focused: bool,
    state: WindowState,
    /// Why the loop could not go on, for `run` to return.
    failed: Option<String>,
}

impl<A: App> Runner<A> {
    fn cx<'a>(window: Option<&'a Window>, state: &'a mut WindowState) -> Context<'a> {
        Context { window, state }
    }
}

impl<A: App> ApplicationHandler<A::Msg> for Runner<A> {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(self.opts.title.clone())
            .with_inner_size(LogicalSize::new(self.opts.size.0, self.opts.size.1))
            .with_min_inner_size(LogicalSize::new(self.opts.min_size.0, self.opts.min_size.1));
        let attrs = os::creation(attrs, &self.opts, self.state.frame.or(self.opts.frame));
        let window = match el.create_window(attrs) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                self.failed = Some(format!("cannot create window: {e}"));
                el.exit();
                return;
            }
        };
        let surface = softbuffer::Context::new(window.clone()).and_then(|ctx| Surface::new(&ctx, window.clone()));
        let surface = match surface {
            Ok(s) => s,
            Err(e) => {
                self.failed = Some(format!("cannot create drawing surface: {e}"));
                el.exit();
                return;
            }
        };
        self.state.scale = window.scale_factor() as f32;
        self.app.set_scale(self.state.scale);
        let size = window.inner_size();
        self.app.resize(size.width, size.height);
        window.request_redraw();
        self.window = Some((window, surface));
    }

    fn user_event(&mut self, el: &ActiveEventLoop, msg: A::Msg) {
        let window = self.window.as_ref().map(|(w, _)| w.clone());
        let redraw = self.app.message(&mut Self::cx(window.as_deref(), &mut self.state), msg) || self.app.animating();
        if self.state.exit {
            return el.exit();
        }
        if redraw && let Some(w) = &window {
            w.request_redraw();
        }
    }

    /// Before sleeping: wake again only when the app has something due, or the pixel buffers
    /// are to give their memory back.
    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let window = self.window.as_ref().map(|(w, _)| w.clone());
        let redraw = self.app.wake(&mut Self::cx(window.as_deref(), &mut self.state));
        if self.state.exit {
            return el.exit();
        }
        if let Some((w, surface)) = &mut self.window {
            if redraw {
                w.request_redraw();
            } else {
                let app = &mut self.app;
                self.idle.give_back(surface, self.focused, || app.release_memory());
            }
        }
        let wake = self.app.wake_deadline().unwrap_or_else(|| Instant::now() + LONGEST_SLEEP);
        el.set_control_flow(ControlFlow::WaitUntil(self.idle.due(self.focused).map_or(wake, |t| wake.min(t))));
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.app.exiting();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some((window, surface)) = &mut self.window else { return };
        let window = window.clone();
        let app = &mut self.app;
        let mut cx = Context { window: Some(&window), state: &mut self.state };
        let redraw = match event {
            WindowEvent::CloseRequested => app.event(&mut cx, Event::CloseRequested),
            WindowEvent::Resized(s) => {
                app.resize(s.width, s.height);
                true
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                cx.state.scale = scale_factor as f32;
                app.set_scale(scale_factor as f32);
                true
            }
            WindowEvent::RedrawRequested => {
                let size = window.inner_size();
                let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
                // softbuffer draws into two buffers in turn and sizes each only when drawing into
                // it: one more frame after a resize, or the other keeps its old size (and memory).
                let resized = self.size != (size.width, size.height);
                if resized {
                    if let Err(e) = surface.resize(w, h) {
                        eprintln!("kvero: resize failed: {e}");
                        return;
                    }
                    self.size = (size.width, size.height);
                }
                app.resize(size.width, size.height);
                // Every frame asks for a frame callback, which on Wayland holds the next redraw
                // back until the compositor wants one: a glide runs at the display's rate, and a
                // drag sends a frame per refresh, not one per pointer event.
                let moving = app.animate(Instant::now());
                match surface.buffer_mut() {
                    Ok(mut buf) => {
                        let mut c = Canvas::new(&mut buf, size.width as i32, size.height as i32);
                        app.draw(&mut c);
                        window.pre_present_notify();
                        if let Err(e) = buf.present() {
                            eprintln!("kvero: present failed: {e}");
                        }
                        self.idle.drawn();
                    }
                    Err(e) => eprintln!("kvero: no buffer: {e}"),
                }
                moving || resized
            }
            WindowEvent::Focused(focused) => {
                self.focused = focused;
                app.event(&mut cx, Event::Focused(focused))
            }
            WindowEvent::ModifiersChanged(m) => app.event(&mut cx, Event::Modifiers(m.state())),
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. } => app.event(&mut cx, Event::Key(event)),
            WindowEvent::CursorMoved { position, .. } => app.event(&mut cx, Event::PointerMoved { x: position.x, y: position.y }),
            WindowEvent::CursorLeft { .. } => app.event(&mut cx, Event::PointerLeft),
            WindowEvent::MouseInput { state, button, .. } => app.event(&mut cx, Event::Button { button, pressed: state == ElementState::Pressed }),
            WindowEvent::MouseWheel { delta, .. } => match delta {
                MouseScrollDelta::LineDelta(x, y) => app.event(&mut cx, Event::WheelLines { x, y }),
                MouseScrollDelta::PixelDelta(p) => app.event(&mut cx, Event::WheelPixels { x: p.x, y: p.y }),
            },
            WindowEvent::Ime(ime) => app.event(&mut cx, Event::Ime(ime)),
            _ => false,
        };
        if self.state.exit {
            el.exit();
        } else if redraw || app.animating() {
            window.request_redraw();
        }
        let cursor = app.cursor();
        if cursor != self.cursor {
            self.cursor = cursor;
            window.set_cursor(cursor);
        }
    }
}

/// Opens the window and runs the loop until the app calls [`Context::exit`] or the display
/// goes away. `make` builds the app with the waker other threads use to reach it.
pub fn run<A: App>(opts: WindowOptions, make: impl FnOnce(Waker<A::Msg>) -> A) -> Result<(), String> {
    let event_loop = EventLoop::<A::Msg>::with_user_event().build().map_err(|e| format!("cannot connect to the display: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let app = make(Waker(WakerKind::Loop(event_loop.create_proxy())));
    let mut runner = Runner {
        app,
        opts,
        window: None,
        size: (0, 0),
        cursor: CursorIcon::Default,
        idle: Idle::default(),
        focused: false,
        state: WindowState { scale: 1.0, ..Default::default() },
        failed: None,
    };
    event_loop.run_app(&mut runner).map_err(|e| e.to_string())?;
    runner.failed.map_or(Ok(()), Err)
}

/// An app without a window: events go in, frames come out as pixels (`0x00RRGGBB`). For
/// snapshot tests and measurements.
pub struct Offscreen<M: Send + 'static> {
    w: u32,
    h: u32,
    state: WindowState,
    buf: Vec<u32>,
    tx: mpsc::Sender<M>,
    rx: mpsc::Receiver<M>,
}

impl<M: Send + 'static> Offscreen<M> {
    /// A `w`x`h` physical pixel "window" at `scale`.
    pub fn new(w: u32, h: u32, scale: f32) -> Self {
        let (tx, rx) = mpsc::channel();
        Offscreen { w, h, state: WindowState { scale, ..Default::default() }, buf: Vec::new(), tx, rx }
    }

    /// The waker to build the app with; its messages arrive in [`Offscreen::pump`].
    pub fn waker(&self) -> Waker<M> {
        Waker(WakerKind::Channel(self.tx.clone()))
    }

    /// Tells the app its scale and size, as a window's first frame does.
    pub fn start<A: App<Msg = M>>(&mut self, app: &mut A) {
        app.set_scale(self.state.scale);
        app.resize(self.w, self.h);
    }

    pub fn event<A: App<Msg = M>>(&mut self, app: &mut A, ev: Event) -> bool {
        app.event(&mut Context { window: None, state: &mut self.state }, ev)
    }

    /// Delivers the messages sent so far; whether one wants a new frame.
    pub fn pump<A: App<Msg = M>>(&mut self, app: &mut A) -> bool {
        let mut redraw = false;
        while let Ok(msg) = self.rx.try_recv() {
            redraw |= app.message(&mut Context { window: None, state: &mut self.state }, msg);
        }
        redraw
    }

    /// Animates to `now` and draws a frame; the pixels, row by row.
    pub fn frame<A: App<Msg = M>>(&mut self, app: &mut A, now: Instant) -> &[u32] {
        app.animate(now);
        self.buf.resize((self.w * self.h) as usize, 0);
        let mut c = Canvas::new(&mut self.buf, self.w as i32, self.h as i32);
        app.draw(&mut c);
        &self.buf
    }

    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    /// Whether the app has the input method on, and where it put the caret.
    pub fn ime(&self) -> (bool, Option<Rect>) {
        (self.state.ime_allowed, self.state.ime_area)
    }

    /// Whether the app asked to close.
    pub fn exited(&self) -> bool {
        self.state.exit
    }

    /// The colours the app last gave the window's frame.
    pub fn window_frame(&self) -> Option<Frame> {
        self.state.frame
    }

    /// The last frame as a binary PPM image.
    pub fn ppm(&self) -> Vec<u8> {
        ppm(&self.buf, self.w, self.h)
    }
}

/// `0x00RRGGBB` pixels as a binary PPM (P6) image.
pub fn ppm(buf: &[u32], w: u32, h: u32) -> Vec<u8> {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.reserve(buf.len() * 3);
    for p in &buf[..(w * h) as usize] {
        out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts what reaches it and turns the input method on while it has the focus.
    #[derive(Default)]
    struct Probe {
        size: (u32, u32),
        scale: f32,
        messages: Vec<u32>,
        frames: u32,
    }

    impl App for Probe {
        type Msg = u32;

        fn set_scale(&mut self, scale: f32) {
            self.scale = scale;
        }

        fn resize(&mut self, w: u32, h: u32) {
            self.size = (w, h);
        }

        fn draw(&mut self, c: &mut Canvas) {
            self.frames += 1;
            c.fill(Rect::new(0, 0, c.width(), c.height()), 0x102030);
            c.fill(Rect::new(1, 1, 2, 1), 0xff0000);
        }

        fn event(&mut self, cx: &mut Context, ev: Event) -> bool {
            match ev {
                Event::Focused(f) => {
                    cx.set_ime_allowed(f);
                    if f {
                        cx.set_ime_cursor_area(Rect::new(10, 20, 2, 18));
                    }
                }
                Event::CloseRequested => cx.exit(),
                _ => return false,
            }
            true
        }

        fn message(&mut self, _cx: &mut Context, msg: u32) -> bool {
            self.messages.push(msg);
            true
        }
    }

    fn assert_send<T: Send>() {}

    /// Offscreen: scale and size first, messages from other threads on `pump`, the input
    /// method state as the app set it, and frames as pixels.
    #[test]
    fn offscreen_runs_an_app() {
        assert_send::<Waker<u32>>();
        let mut off = Offscreen::<u32>::new(4, 3, 2.0);
        let mut app = Probe::default();
        off.start(&mut app);
        assert_eq!((app.size, app.scale), ((4, 3), 2.0));
        let waker = off.waker();
        std::thread::spawn(move || {
            assert!(waker.send(7));
            assert!(waker.clone().send(8));
        })
        .join()
        .unwrap();
        assert!(off.pump(&mut app));
        assert_eq!(app.messages, [7, 8]);
        assert!(!off.pump(&mut app), "nothing more");
        off.event(&mut app, Event::Focused(true));
        assert_eq!(off.ime(), (true, Some(Rect::new(10, 20, 2, 18))));
        off.event(&mut app, Event::Focused(false));
        assert_eq!(off.ime(), (false, None));
        let px = off.frame(&mut app, Instant::now()).to_vec();
        assert_eq!((px.len(), px[0], px[4 + 1]), (12, 0x102030, 0xff0000));
        assert_eq!(&off.ppm()[..11], b"P6\n4 3\n255\n");
        assert_eq!(off.ppm().len(), 11 + 12 * 3);
        assert!(!off.exited());
        off.event(&mut app, Event::CloseRequested);
        assert!(off.exited());
    }
}
