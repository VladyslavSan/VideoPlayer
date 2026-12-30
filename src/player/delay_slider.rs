//! The subtitle delay slider. It spans a few seconds either side of a
//! centre and, let go, re-centres on the delay (its scale gliding under
//! it), so any delay is in reach however far off the subtitles are. Held
//! at an end while dragging, it keeps going that way, faster the longer
//! it's held.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{Bounds, Pixels};

use crate::motion;

/// How far the slider reaches either side of its centre, in seconds.
pub(super) const SPAN: f64 = 5.0;
/// How fast the delay runs at an end when first held there (seconds a
/// second), how much faster each second held, and the fastest.
const EDGE_START: f64 = 2.0;
const EDGE_GROWTH: f64 = 6.0;
const EDGE_MOST: f64 = 30.0;

/// The slider held at one end.
#[derive(Debug, Clone, Copy)]
struct Edge {
    /// -1 at the left (earlier), 1 at the right (later).
    way: f64,
    since: Instant,
    last: Instant,
}

/// A mark on the slider's scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Tick {
    /// Across the slider, 0 to 1 (a little beyond, at the ends, to slide
    /// in from out of sight).
    pub(super) at: f32,
    /// Every 5 seconds.
    pub(super) major: bool,
    /// No delay.
    pub(super) zero: bool,
}

pub(super) struct DelaySlider {
    /// The slider's laid-out bounds: written as it's painted.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The delay at the slider's middle.
    centre: f64,
    /// Re-centring: the centre it glides from, and since when.
    glide: Option<(f64, Instant)>,
    edge: Option<Edge>,
    dragging: bool,
}

/// `seconds` to the nearest tenth, as the delay is kept.
fn tenths(seconds: f64) -> f64 {
    (seconds * 10.0).round() / 10.0
}

impl DelaySlider {
    pub(super) fn new() -> Self {
        Self {
            bounds: Rc::default(),
            centre: 0.0,
            glide: None,
            edge: None,
            dragging: false,
        }
    }

    pub(super) fn bounds_cell(&self) -> Rc<Cell<Bounds<Pixels>>> {
        self.bounds.clone()
    }

    /// The centre as drawn: on its way to the new one while re-centring.
    fn drawn_centre(&self) -> f64 {
        match self.glide {
            Some((from, at)) => {
                let t = (at.elapsed().as_secs_f32() / motion::OVERLAY.time().as_secs_f32())
                    .clamp(0.0, 1.0);
                from + (self.centre - from) * f64::from(motion::ease_in_out(t))
            }
            None => self.centre,
        }
    }

    /// Whether it's still moving by itself (re-centring, or running at an
    /// end), to keep drawing.
    pub(super) fn moving(&self) -> bool {
        self.edge.is_some()
            || self
                .glide
                .is_some_and(|(_, at)| at.elapsed() < motion::OVERLAY.time())
    }

    /// Where the knob is for `delay`, 0 to 1 across.
    pub(super) fn knob(&self, delay: f64) -> f32 {
        (((delay - self.drawn_centre()) / SPAN + 1.0) / 2.0).clamp(0.0, 1.0) as f32
    }

    /// The scale's marks, one a second, where they are now.
    pub(super) fn ticks(&self) -> Vec<Tick> {
        let centre = self.drawn_centre();
        let first = (centre - SPAN - 1.0).ceil() as i64;
        let last = (centre + SPAN + 1.0).floor() as i64;
        (first..=last)
            .map(|second| Tick {
                at: (((second as f64 - centre) / SPAN + 1.0) / 2.0) as f32,
                major: second % 5 == 0,
                zero: second == 0,
            })
            .collect()
    }

    /// The slider is pressed or dragged at `x`: the delay there, or past
    /// an end, the delay at that end (and it starts running that way).
    pub(super) fn drag(&mut self, x: Pixels) -> f64 {
        self.dragging = true;
        let bounds = self.bounds.get();
        let width = f32::from(bounds.size.width);
        let across = if width > 0.0 {
            f64::from(f32::from(x - bounds.origin.x) / width)
        } else {
            0.5
        };
        let way = if across <= 0.0 {
            Some(-1.0)
        } else if across >= 1.0 {
            Some(1.0)
        } else {
            None
        };
        match (way, self.edge) {
            (Some(way), Some(edge)) if edge.way == way => {}
            (Some(way), _) => {
                let now = Instant::now();
                self.edge = Some(Edge {
                    way,
                    since: now,
                    last: now,
                });
            }
            (None, _) => self.edge = None,
        }
        // A drag starting mid-glide carries on from where it's drawn.
        self.centre = self.drawn_centre();
        self.glide = None;
        tenths(self.centre + (across.clamp(0.0, 1.0) * 2.0 - 1.0) * SPAN)
    }

    /// Held at an end: the delay it has run to by now, if it is.
    pub(super) fn run(&mut self) -> Option<f64> {
        let edge = self.edge.as_mut()?;
        let now = Instant::now();
        let held = now.duration_since(edge.since).as_secs_f64();
        let speed = (EDGE_START + EDGE_GROWTH * held).min(EDGE_MOST);
        self.centre += edge.way * speed * now.duration_since(edge.last).as_secs_f64();
        edge.last = now;
        Some(tenths(self.centre + edge.way * SPAN))
    }

    /// Let go: it re-centres on `delay`.
    pub(super) fn release(&mut self, delay: f64) {
        self.dragging = false;
        self.edge = None;
        self.recentre(delay);
    }

    /// Keeps `delay` (changed with the buttons or keys) on the slider.
    pub(super) fn keep_in_view(&mut self, delay: f64) {
        if !self.dragging && (delay - self.centre).abs() > SPAN {
            self.recentre(delay);
        }
    }

    fn recentre(&mut self, delay: f64) {
        if (delay - self.centre).abs() < 1e-9 {
            return;
        }
        let from = self.drawn_centre();
        self.centre = delay;
        self.glide = motion::enabled().then(|| (from, Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use gpui::{point, px, size};

    use super::*;

    fn slider() -> DelaySlider {
        let slider = DelaySlider::new();
        // 200 px wide, from x = 100: 20 px a second.
        slider.bounds.set(Bounds::new(
            point(px(100.0), px(0.0)),
            size(px(200.0), px(28.0)),
        ));
        slider
    }

    #[test]
    fn the_middle_is_the_centre_and_the_ends_are_five_seconds_off() {
        let mut slider = slider();
        assert_eq!(slider.drag(px(200.0)), 0.0);
        assert_eq!(slider.drag(px(260.0)), 3.0);
        assert_eq!(slider.drag(px(106.0)), -4.7);
    }

    #[test]
    fn let_go_it_centres_on_the_delay() {
        let mut slider = slider();
        let delay = slider.drag(px(280.0));
        assert_eq!(delay, 4.0);
        slider.release(delay);
        assert_eq!(slider.centre, 4.0);
        // Once it's glided there, the next drag reaches 5 seconds further.
        slider.glide = None;
        assert_eq!(slider.drag(px(300.0)), 9.0);
    }

    #[test]
    fn grabbed_while_re_centring_it_carries_on_from_where_it_is_drawn() {
        let mut slider = slider();
        let delay = slider.drag(px(280.0));
        slider.release(delay);
        // On headless CI runners OS animations are off, so release() skips the glide.
        if motion::enabled() {
            assert!(slider.glide.is_some());
        }
        slider.glide = Some((0.0, Instant::now()));
        // Grabbed again at once, the scale hasn't moved yet: the middle is
        // still about 0.
        assert!(slider.drag(px(200.0)).abs() < 0.2);
    }

    #[test]
    fn held_at_an_end_it_keeps_going() {
        let mut slider = slider();
        assert_eq!(slider.drag(px(400.0)), 5.0);
        let edge = slider.edge.as_mut().unwrap();
        // As if held there for a second.
        edge.since -= std::time::Duration::from_secs(1);
        edge.last -= std::time::Duration::from_secs(1);
        let ran = slider.run().unwrap();
        assert!(ran > 7.0, "{ran}");
        // Back off the end, it stops running.
        slider.drag(px(200.0));
        assert!(slider.run().is_none());
    }

    #[test]
    fn a_delay_set_elsewhere_stays_on_the_slider() {
        let mut slider = slider();
        slider.keep_in_view(3.0);
        assert_eq!(slider.centre, 0.0);
        slider.keep_in_view(12.0);
        assert_eq!(slider.centre, 12.0);
    }

    #[test]
    fn the_scale_has_a_mark_a_second() {
        let slider = slider();
        let ticks = slider.ticks();
        assert_eq!(ticks.len(), 13);
        let zero = ticks.iter().find(|t| t.zero).unwrap();
        assert_eq!(zero.at, 0.5);
        assert!(zero.major);
        assert_eq!(ticks.iter().filter(|t| t.major).count(), 3);
    }
}
