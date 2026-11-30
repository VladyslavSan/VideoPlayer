//! What keeps the controls on screen: recent mouse or key activity, the mouse
//! resting on the bar, and how far the mouse must move to bring them back;
//! and whether a press on the video is a click or the start of a drag.

use std::time::{Duration, Instant};

use gpui::{Pixels, Point};

/// How long the controls stay after the last activity.
const CONTROLS_TIMEOUT: Duration = Duration::from_millis(2500);
/// While the controls are hidden, the mouse has to travel this far within
/// `REVEAL_WINDOW` to bring them back, so small nudges don't.
const REVEAL_DISTANCE: f32 = 40.0;
const REVEAL_WINDOW: Duration = Duration::from_millis(500);
/// A press on the video that moves this far is a drag of the window, not a
/// click.
const DRAG_START: f32 = 5.0;

/// Where and when the mouse started moving while the controls were hidden.
#[derive(Debug, Clone, Copy)]
struct RevealStart {
    origin: Point<Pixels>,
    since: Instant,
}

/// The viewer's recent activity.
pub(super) struct Activity {
    last: Instant,
    /// The controls come back once the mouse has moved far enough from here.
    reveal_from: Option<RevealStart>,
    bar_hovered: bool,
    /// Where the left button went down on the video, till a click or drag.
    pressed_at: Option<Point<Pixels>>,
}

impl Activity {
    pub(super) fn new() -> Self {
        Self {
            last: Instant::now(),
            reveal_from: None,
            bar_hovered: false,
            pressed_at: None,
        }
    }

    /// The left button went down on the video, at `position`.
    pub(super) fn press(&mut self, position: Point<Pixels>) {
        self.pressed_at = Some(position);
    }

    /// The button came up: whether that made a click (not a drag).
    pub(super) fn release(&mut self) -> bool {
        self.pressed_at.take().is_some()
    }

    /// Whether a move to `position`, the button held, starts a drag of the
    /// window: once, when it has gone far enough from the press.
    pub(super) fn starts_drag(&mut self, position: Point<Pixels>) -> bool {
        let Some(from) = self.pressed_at else {
            return false;
        };
        let (dx, dy) = (
            f32::from(position.x - from.x),
            f32::from(position.y - from.y),
        );
        let far = dx.hypot(dy) >= DRAG_START;
        if far {
            self.pressed_at = None;
        }
        far
    }

    /// The viewer did something: the controls stay a while longer.
    pub(super) fn poke(&mut self) {
        self.last = Instant::now();
    }

    pub(super) fn set_bar_hovered(&mut self, hovered: bool) {
        self.bar_hovered = hovered;
    }

    /// Whether activity alone keeps the controls up: the mouse rests on the
    /// bar, or something happened a moment ago.
    pub(super) fn keeps_controls(&self) -> bool {
        self.bar_hovered || self.last.elapsed() < CONTROLS_TIMEOUT
    }

    /// Hides the controls now, as if the mouse had been idle.
    pub(super) fn hide_controls(&mut self) {
        self.bar_hovered = false;
        self.last = Instant::now()
            .checked_sub(CONTROLS_TIMEOUT)
            .unwrap_or_else(Instant::now);
    }

    /// Whether a mouse move to `position` should bring hidden controls back:
    /// only a deliberate one, not a nudge or jitter.
    pub(super) fn reveals(&mut self, position: Point<Pixels>, now: Instant) -> bool {
        match self.reveal_from {
            Some(start) if now.duration_since(start.since) < REVEAL_WINDOW => {
                let (dx, dy) = (
                    f32::from(position.x - start.origin.x),
                    f32::from(position.y - start.origin.y),
                );
                if dx.hypot(dy) >= REVEAL_DISTANCE {
                    self.reveal_from = None;
                    true
                } else {
                    false
                }
            }
            // Start measuring from here (also after a pause, so slow drift
            // never adds up).
            _ => {
                self.reveal_from = Some(RevealStart {
                    origin: position,
                    since: now,
                });
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px};

    use super::*;

    fn at(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    #[test]
    fn a_nudge_does_not_bring_the_controls_back() {
        let mut activity = Activity::new();
        let now = Instant::now();
        assert!(!activity.reveals(at(100.0, 100.0), now));
        assert!(!activity.reveals(at(120.0, 110.0), now + Duration::from_millis(100)));
    }

    #[test]
    fn a_deliberate_move_brings_the_controls_back() {
        let mut activity = Activity::new();
        let now = Instant::now();
        assert!(!activity.reveals(at(100.0, 100.0), now));
        // 30 across and 40 down is 50 away.
        assert!(activity.reveals(at(130.0, 140.0), now + Duration::from_millis(200)));
        // Measuring starts over after that.
        assert!(!activity.reveals(at(400.0, 400.0), now + Duration::from_millis(250)));
    }

    #[test]
    fn slow_drift_never_adds_up() {
        let mut activity = Activity::new();
        let now = Instant::now();
        assert!(!activity.reveals(at(100.0, 100.0), now));
        assert!(!activity.reveals(at(130.0, 100.0), now + Duration::from_millis(600)));
        assert!(!activity.reveals(at(160.0, 100.0), now + Duration::from_millis(1200)));
    }

    #[test]
    fn a_press_that_moves_drags_and_one_that_does_not_clicks() {
        let mut activity = Activity::new();
        activity.press(at(100.0, 100.0));
        assert!(!activity.starts_drag(at(102.0, 101.0)));
        assert!(activity.release());
        // Nothing was pressed since.
        assert!(!activity.release());
        activity.press(at(100.0, 100.0));
        assert!(activity.starts_drag(at(104.0, 104.0)));
        // Once only, and its release isn't a click.
        assert!(!activity.starts_drag(at(150.0, 150.0)));
        assert!(!activity.release());
    }

    #[test]
    fn hiding_the_controls_ends_what_kept_them_up() {
        let mut activity = Activity::new();
        activity.set_bar_hovered(true);
        assert!(activity.keeps_controls());
        activity.hide_controls();
        assert!(!activity.keeps_controls());
        activity.poke();
        assert!(activity.keeps_controls());
    }
}
