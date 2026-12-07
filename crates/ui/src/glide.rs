//! Eased scrolling for the wheel and the keyboard: the offset a widget
//! shows (and the pointer hits) moves to where a step put it over a few frames. Frames run only
//! while a glide is under way; touchpad scrolling and scrollbar drags stay immediate.

use std::time::{Duration, Instant};

/// How long a glide takes, from wherever the view is when a step comes.
pub const GLIDE: Duration = Duration::from_millis(120);

/// An offset on its way from `from` to `to`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glide {
    pub from: i64,
    pub to: i64,
    pub start: Instant,
    /// The offset last shown: when the widget's differs, something else moved it.
    pub shown: i64,
}

impl Glide {
    pub fn new(from: i64, to: i64, start: Instant) -> Glide {
        Glide { from, to, start, shown: from }
    }

    /// The offset at `now`, and whether it arrived. Eases out (cubic): fast at first, so a step
    /// starts to show at once, and slowing down into place.
    pub fn at(&self, now: Instant) -> (i64, bool) {
        let t = (now.saturating_duration_since(self.start).as_secs_f64() / GLIDE.as_secs_f64()).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        (self.from + ((self.to - self.from) as f64 * eased).round() as i64, t >= 1.0)
    }
}

/// One scrolled axis: the offset shown and the glide moving it, if any.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Axis {
    pub pos: i64,
    pub glide: Option<Glide>,
}

impl Axis {
    /// Where the axis is going: a glide's end, else where it is.
    pub fn goal(&self) -> i64 {
        self.glide.filter(|g| g.shown == self.pos).map_or(self.pos, |g| g.to)
    }

    /// Moves to `to` (clamped to `0..=max`): glides there from the offset shown when `animate`,
    /// else jumps. A new step during a glide sets off from where it shows. Whether the goal
    /// changed.
    pub fn go(&mut self, to: i64, max: i64, animate: bool, now: Instant) -> bool {
        let to = to.clamp(0, max.max(0));
        let goal = self.goal();
        if animate && to != self.pos {
            self.glide = Some(Glide::new(self.pos, to, now));
        } else {
            self.pos = to;
            self.glide = None;
        }
        to != goal
    }

    /// Moves at once, ending a glide: touchpads and scrollbars.
    pub fn jump(&mut self, to: i64, max: i64) -> bool {
        let to = to.clamp(0, max.max(0));
        self.glide = None;
        let moved = to != self.pos;
        self.pos = to;
        moved
    }

    /// The glide at `now`, within `0..=max`; whether the offset moved. Over once arrived, or
    /// when something else moved the offset meanwhile.
    pub fn step(&mut self, now: Instant, max: i64) -> bool {
        let Some(mut g) = self.glide.take() else { return false };
        if self.pos != g.shown {
            return false;
        }
        g.to = g.to.clamp(0, max.max(0));
        let (at, done) = g.at(now);
        let before = self.pos;
        self.pos = at.clamp(0, max.max(0));
        g.shown = self.pos;
        if !done {
            self.glide = Some(g);
        }
        before != self.pos
    }

    /// Puts a glide at its end.
    pub fn finish(&mut self, max: i64) {
        if let Some(g) = self.glide.take() {
            self.pos = g.to.clamp(0, max.max(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn eases_out_and_arrives() {
        let t0 = Instant::now();
        let g = Glide::new(100, 400, t0);
        assert_eq!(g.at(t0), (100, false));
        let mut last = 100;
        for n in (10..120).step_by(10) {
            let (y, done) = g.at(t0 + ms(n));
            // The last few pixels round to the end, but the glide still runs.
            assert!(y > last || y == 400, "moves on at {n} ms: {y}");
            assert!(!done);
            last = y;
        }
        // Fast first: more than half the way after a quarter of the time.
        assert!(g.at(t0 + GLIDE / 4).0 > 250);
        assert_eq!(g.at(t0 + GLIDE), (400, true));
        assert_eq!(g.at(t0 + GLIDE * 3), (400, true));
        // Backwards just the same, and a clock behind the start is the start.
        let up = Glide::new(400, 100, t0 + ms(5));
        assert_eq!(up.at(t0), (400, false));
        assert!(up.at(t0 + ms(35)).0 < 250);
    }

    /// Steps add up from the offset shown, a jump ends a glide, and the end is clamped.
    #[test]
    fn steps_add_up_and_jumps_stop_a_glide() {
        let t0 = Instant::now();
        let mut a = Axis::default();
        assert!(a.go(60, 1000, true, t0));
        assert_eq!((a.pos, a.goal()), (0, 60));
        assert!(a.step(t0 + ms(40), 1000));
        let mid = a.pos;
        assert!(mid > 0 && mid < 60);
        a.go(a.goal() + 60, 1000, true, t0 + ms(40));
        assert_eq!((a.pos, a.glide.unwrap().from, a.goal()), (mid, mid, 120));
        a.step(t0 + ms(40) + GLIDE, 1000);
        assert_eq!((a.pos, a.glide), (120, None));
        a.go(5000, 1000, true, t0);
        assert_eq!(a.goal(), 1000);
        assert!(a.jump(10, 1000));
        assert_eq!((a.pos, a.glide), (10, None));
        a.go(500, 1000, false, t0);
        assert_eq!((a.pos, a.glide), (500, None));
        // The end shrinking meanwhile (a narrower window) ends the glide at the new end.
        a.go(900, 1000, true, t0);
        a.step(t0 + GLIDE, 700);
        assert_eq!(a.pos, 700);
    }
}
