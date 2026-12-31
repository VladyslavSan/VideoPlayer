//! The window's size and place, kept across runs: saved once the viewer
//! has moved or resized it, and opened there next time if a display still
//! shows it. Test windows always open at the first size.

use std::time::Duration;

use gpui::{App, Bounds, Pixels, Size, Window, WindowBounds, point, px, size};
use serde::{Deserialize, Serialize};

use crate::library::{Db, Paths};

const KEY: &str = "window_place";
/// The size the window opens at the first time.
const FIRST_SIZE: (f32, f32) = (1280.0, 800.0);
/// A smaller saved size is a slip, not a choice: the first size instead.
const SMALLEST: (f32, f32) = (640.0, 400.0);
/// How much of the window's top edge must be on a display, wide and high,
/// for it to open there: enough to grab it by its title bar.
const GRABBABLE: (f32, f32) = (160.0, 24.0);
/// Height of the top strip considered the title bar (allows for Windows'
/// maximized-window `-8px` frame overhang).
const TITLE_BAR: f32 = 40.0;
/// Saved this long after the last move, so a drag is written once.
pub(super) const SETTLE: Duration = Duration::from_millis(500);

/// Where the window was: its bounds as last windowed, and whether it was
/// maximized over them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Placement {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    maximized: bool,
}

impl Placement {
    /// None in fullscreen (the video's, not the viewer's choice of window).
    fn of(bounds: WindowBounds) -> Option<Self> {
        let (at, maximized) = match bounds {
            WindowBounds::Windowed(at) => (at, false),
            WindowBounds::Maximized(at) => (at, true),
            WindowBounds::Fullscreen(_) => return None,
        };
        Some(Self {
            x: at.origin.x.into(),
            y: at.origin.y.into(),
            width: at.size.width.into(),
            height: at.size.height.into(),
            maximized,
        })
    }

    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(self.x), px(self.y)),
            size: size(px(self.width), px(self.height)),
        }
    }
}

/// The saved place, and the database it's kept in.
pub struct WindowPlace {
    /// None for a test window, or if the database couldn't be opened.
    db: Option<Db>,
    saved: Option<Placement>,
    /// Counts the moves, so only the last of a drag is saved.
    moves: u64,
}

impl WindowPlace {
    /// Reads where the window was, from the library database.
    pub fn open(paths: &Paths) -> Self {
        let db = (!crate::test_window::enabled())
            .then(|| Db::open(&paths.db))
            .and_then(|db| db.map_err(|e| eprintln!("[window] {e:#}")).ok());
        let saved = db.as_ref().and_then(|db| {
            let json = db.setting(KEY).ok().flatten()?;
            serde_json::from_str(&json).ok()
        });
        Self {
            db,
            saved,
            moves: 0,
        }
    }

    /// Where the window opens: where it was, or centred at its size (if
    /// the display it was on is gone), or at the first size.
    pub fn bounds(&self, cx: &App) -> WindowBounds {
        let displays: Vec<_> = cx.displays().iter().map(|d| d.bounds()).collect();
        let first = size(px(FIRST_SIZE.0), px(FIRST_SIZE.1));
        let saved = self.saved.filter(big_enough);
        let Some(placement) = saved else {
            return WindowBounds::Windowed(Bounds::centered(None, first, cx));
        };
        let bounds = if shows(&placement.bounds(), &displays) {
            placement.bounds()
        } else {
            let main = cx.primary_display().map(|d| d.bounds().size);
            Bounds::centered(None, fitted(placement.bounds().size, main), cx)
        };
        match placement.maximized {
            true => WindowBounds::Maximized(bounds),
            false => WindowBounds::Windowed(bounds),
        }
    }

    /// The window moved or changed size: returns the move to save once
    /// it settles, if it's one to keep.
    pub(super) fn moved(&mut self, bounds: WindowBounds) -> Option<u64> {
        self.db.as_ref()?;
        let placement = Placement::of(bounds)?;
        if self.saved == Some(placement) {
            return None;
        }
        self.saved = Some(placement);
        self.moves += 1;
        Some(self.moves)
    }

    /// Saves where the window is, unless it moved again since `moves`.
    pub(super) fn settled(&self, moves: u64) {
        let (Some(db), Some(placement)) = (&self.db, self.saved) else {
            return;
        };
        if moves != self.moves {
            return;
        }
        let json = serde_json::to_string(&placement).unwrap_or_default();
        if let Err(e) = db.set_setting(KEY, &json) {
            eprintln!("[window] saving its place: {e:#}");
        }
    }
}

/// Whether the window is minimized: its bounds then still say where it
/// was, but not whether it was maximized.
pub(super) fn minimized(window: &Window) -> bool {
    #[cfg(windows)]
    if let Some(hwnd) = crate::test_window::handle(window) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        return unsafe { IsIconic(HWND(hwnd as *mut _)) }.as_bool();
    }
    let _ = window;
    false
}

fn big_enough(placement: &Placement) -> bool {
    placement.x.is_finite()
        && placement.y.is_finite()
        && placement.width.is_finite()
        && placement.height.is_finite()
        && placement.width >= SMALLEST.0
        && placement.height >= SMALLEST.1
}

/// Whether enough of the window's top edge is on one of the displays to
/// grab it there.
fn shows(window: &Bounds<Pixels>, displays: &[Bounds<Pixels>]) -> bool {
    let top = Bounds {
        origin: window.origin,
        size: size(window.size.width, px(TITLE_BAR)),
    };
    let wide = px(GRABBABLE.0).min(window.size.width);
    displays.iter().any(|display| {
        let seen = display.intersect(&top);
        seen.size.width >= wide && seen.size.height >= px(GRABBABLE.1)
    })
}

/// A size no bigger than the display's, if it's known.
fn fitted(wanted: Size<Pixels>, display: Option<Size<Pixels>>) -> Size<Pixels> {
    match display {
        Some(display) => size(
            wanted.width.min(display.width),
            wanted.height.min(display.height),
        ),
        None => wanted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        }
    }

    #[test]
    fn a_window_opens_where_it_can_be_grabbed() {
        let screens = [rect(0.0, 0.0, 2560.0, 1440.0)];
        assert!(shows(&rect(100.0, 100.0, 1500.0, 900.0), &screens));
        // Hanging off the right edge, its left part still showing.
        assert!(shows(&rect(2300.0, 50.0, 1500.0, 900.0), &screens));
        // Its title bar above the screen, or on a monitor that's gone.
        assert!(!shows(&rect(100.0, -500.0, 1500.0, 400.0), &screens));
        assert!(!shows(&rect(2600.0, 100.0, 1500.0, 900.0), &screens));
        // A second monitor to the left counts.
        let two = [screens[0], rect(-1920.0, 0.0, 1920.0, 1080.0)];
        assert!(shows(&rect(-1800.0, 100.0, 1500.0, 900.0), &two));
        // Maximized window on Windows starts at (-8, -8); its title bar is still grabbable.
        assert!(shows(&rect(-8.0, -8.0, 2576.0, 1456.0), &screens));
        // Non-finite saved coordinates or sizes are rejected.
        let nan = Placement {
            x: f32::NAN,
            y: 0.0,
            width: 1280.0,
            height: 800.0,
            maximized: false,
        };
        assert!(!big_enough(&nan));
        let inf = Placement {
            x: 0.0,
            y: 0.0,
            width: f32::INFINITY,
            height: 800.0,
            maximized: false,
        };
        assert!(!big_enough(&inf));
    }

    #[test]
    fn a_window_too_big_for_the_display_is_made_to_fit() {
        let big = size(px(3000.0), px(1000.0));
        let fits = fitted(big, Some(size(px(2560.0), px(1440.0))));
        assert_eq!(fits, size(px(2560.0), px(1000.0)));
        assert_eq!(fitted(big, None), big);
    }

    #[test]
    fn fullscreen_is_not_where_the_window_was() {
        let at = rect(10.0, 20.0, 1400.0, 900.0);
        assert_eq!(Placement::of(WindowBounds::Fullscreen(at)), None);
        let maximized = Placement::of(WindowBounds::Maximized(at)).unwrap();
        assert!(maximized.maximized);
        assert_eq!(maximized.bounds(), at);
        let windowed = Placement::of(WindowBounds::Windowed(at)).unwrap();
        assert!(!windowed.maximized && big_enough(&windowed));
    }

    #[test]
    fn only_the_last_move_of_a_drag_is_saved() -> anyhow::Result<()> {
        let mut place = WindowPlace {
            db: Some(Db::open_in_memory()?),
            saved: None,
            moves: 0,
        };
        let first = place.moved(WindowBounds::Windowed(rect(0.0, 0.0, 1300.0, 820.0)));
        let last = place.moved(WindowBounds::Windowed(rect(0.0, 0.0, 1400.0, 880.0)));
        // The same place again isn't a move.
        let same = place.moved(WindowBounds::Windowed(rect(0.0, 0.0, 1400.0, 880.0)));
        assert_eq!((first, last, same), (Some(1), Some(2), None));
        place.settled(1);
        assert_eq!(place.db.as_ref().unwrap().setting(KEY)?, None);
        place.settled(2);
        let json = place.db.as_ref().unwrap().setting(KEY)?.unwrap();
        let saved: Placement = serde_json::from_str(&json)?;
        assert_eq!(saved.width, 1400.0);
        Ok(())
    }
}
