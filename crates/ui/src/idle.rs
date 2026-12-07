//! Giving the window's pixel buffers back while it is not drawn: after a
//! few seconds without a frame, the buffers the compositor is done with give their memory back
//! (on Wayland and Windows, through the patched softbuffer's `forget_released`), and so do the
//! app (its glyphs and shaping scratch, see `window::App::release_memory`) and the heap.

use std::time::{Duration, Instant};

/// How long the window's pixel buffers are kept after the last frame, without and with the
/// keyboard focus. Then those the compositor is done with give their memory back (on Wayland
/// and Windows), until the next frame: drawing into one again costs its page faults, ~4 ms for
/// a 1080p window and ~17 ms for 4K, so the window in use keeps them through a pause.
pub const BUFFERS_KEPT: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];

/// How many times BUFFERS_KEPT may double for a window drawn again soon after each time it gave
/// its buffers back (see `Idle::drawn`): up to 40 s, or 4 min with the focus.
pub const BUFFERS_KEPT_DOUBLINGS: u32 = 3;

/// Giving the pixel buffers' memory back while the window isn't drawn.
#[derive(Default, Debug)]
pub struct Idle {
    /// When the last frame was shown, until its buffers' memory is given back.
    drawn: Option<Instant>,
    /// When it was and how long they had been kept, until the next frame.
    forgot: Option<(Instant, Duration)>,
    /// The compositor still held one then, which gives its memory back once released.
    held: bool,
    /// Times BUFFERS_KEPT is doubled.
    doubled: u32,
}

/// What `Idle` gives the memory back from: the window's surface. A trait so the timing can be
/// tested without a window.
pub trait Buffers {
    /// Gives the memory of the buffers the compositor is done with back; false while it still
    /// holds one.
    fn forget_released(&mut self) -> bool;
}

impl<D: winit::raw_window_handle::HasDisplayHandle, W: winit::raw_window_handle::HasWindowHandle> Buffers for softbuffer::Surface<D, W> {
    fn forget_released(&mut self) -> bool {
        softbuffer::Surface::forget_released(self)
    }
}

impl Idle {
    fn kept(&self, focused: bool) -> Duration {
        BUFFERS_KEPT[focused as usize] * (1 << self.doubled)
    }

    /// When the buffers are to give their memory back.
    pub fn due(&self, focused: bool) -> Option<Instant> {
        self.drawn.map(|t| t + self.kept(focused))
    }

    /// A frame was shown.
    pub fn drawn(&mut self) {
        // Drawn again sooner than the buffers had been kept, as a result that keeps streaming
        // in or the pointer passing over the window may do every few seconds: they would be
        // given back and taken again each time, so they are kept twice as long. After a longer
        // pause, as long as BUFFERS_KEPT says again.
        if let Some((t, kept)) = self.forgot.take() {
            self.doubled = if t.elapsed() < kept { (self.doubled + 1).min(BUFFERS_KEPT_DOUBLINGS) } else { 0 };
        }
        self.held = false;
        self.drawn = Some(Instant::now());
    }

    /// Before the loop sleeps with no frame coming, which would take the memory straight back:
    /// gives it back once the buffers were kept long enough, and that of one the compositor
    /// held then once it lets it go (a release is traffic on the connection, which wakes the
    /// loop: see `about_to_wait` in `window`). `release` gives back the app's own memory at
    /// that time (glyphs, scratch), before the heap is trimmed.
    pub fn give_back(&mut self, surface: &mut impl Buffers, focused: bool, release: impl FnOnce()) {
        let kept = self.kept(focused);
        if self.drawn.is_some_and(|t| t.elapsed() >= kept) {
            self.held = !surface.forget_released();
            release();
            kvero_platform::memory::trim();
            self.drawn = None;
            self.forgot = Some((Instant::now(), kept));
        } else if self.held {
            self.held = !surface.forget_released();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Counts the calls and says whether the compositor still holds a buffer.
    struct Fake {
        calls: u32,
        holds: bool,
    }

    impl Buffers for Fake {
        fn forget_released(&mut self) -> bool {
            self.calls += 1;
            !self.holds
        }
    }

    /// Kept for BUFFERS_KEPT after a frame, then given back once, the app's memory with them; a
    /// held buffer is asked for again until it is released; a frame soon after doubles the time.
    #[test]
    fn gives_back_after_the_pause_and_doubles_when_drawn_soon() {
        let mut idle = Idle::default();
        let mut s = Fake { calls: 0, holds: false };
        let mut released = 0;
        assert_eq!(idle.due(false), None);
        idle.drawn();
        let due = idle.due(false).unwrap();
        assert!(due > Instant::now() + BUFFERS_KEPT[0] - Duration::from_millis(100));
        assert_eq!(idle.due(true).unwrap() - due, BUFFERS_KEPT[1] - BUFFERS_KEPT[0]);
        idle.give_back(&mut s, false, || released += 1);
        assert_eq!((s.calls, released), (0, 0), "not yet");
        // As if the frame was shown long ago, with the compositor still holding one buffer.
        idle.drawn = Some(Instant::now() - BUFFERS_KEPT[0]);
        s.holds = true;
        idle.give_back(&mut s, false, || released += 1);
        assert_eq!((s.calls, idle.held, idle.due(false), released), (1, true, None, 1));
        s.holds = false;
        idle.give_back(&mut s, false, || released += 1);
        assert_eq!((s.calls, idle.held, released), (2, false, 1), "the app gave its memory back already");
        idle.give_back(&mut s, false, || released += 1);
        assert_eq!(s.calls, 2, "nothing left to give back");
        // Drawn again right away: kept twice as long, up to the limit.
        for n in 1..=BUFFERS_KEPT_DOUBLINGS + 1 {
            idle.drawn();
            assert_eq!(idle.kept(false), BUFFERS_KEPT[0] * (1 << n.min(BUFFERS_KEPT_DOUBLINGS)));
            idle.drawn = Some(Instant::now() - idle.kept(false));
            idle.give_back(&mut s, false, || {});
        }
    }
}
