//! The window's minimize, maximize and close buttons, drawn by the app on
//! Windows, where the window has no title bar: small round ones in a bar's
//! row, as on a Mac. Windows itself handles their clicks (and Snap Layouts
//! on Maximize) through GPUI's window control areas.

use gpui::{
    Animation, AnimationExt as _, AnyElement, Div, Rgba, SharedString, Window, WindowControlArea,
    div, prelude::*, px, rgb, rgba,
};

use super::icons::{Icon, icon};
use crate::motion::{self, APPEAR};

/// Whether the app draws the window's buttons (and has no title bar).
pub const DRAWN: bool = cfg!(windows);
/// A button's diameter.
const BUTTON: f32 = 28.0;
const GLYPH: f32 = 9.0;
/// The window's top edge, this many pixels high, resizes it rather than
/// dragging it, as with a title bar Windows draws.
const RESIZE_EDGE: f32 = 6.0;
const TEXT: u32 = 0xf4f5f7;
const HOVER: u32 = 0xffffff26;
/// Close lights up red, as everywhere on Windows.
const CLOSE_HOVER: u32 = 0xc42b1cff;
/// Over video, a faint dark disc keeps a glyph readable on a bright scene.
const OVER_VIDEO: u32 = 0x00000052;

/// What the buttons sit on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// A bar of the app's own: nothing behind them until hovered.
    Bar,
    /// The video: each on a faint see-through disc.
    Video,
}

/// Minimize, Maximize (or Restore) and Close, for the right end of a bar's
/// row; none in fullscreen, or where the system draws them.
pub fn window_controls(window: &Window, backdrop: Backdrop) -> Option<AnyElement> {
    if !DRAWN || window.is_fullscreen() {
        return None;
    }
    let maximize = match window.is_maximized() {
        true => Icon::WindowRestore,
        false => Icon::WindowMaximize,
    };
    let buttons = [
        (WindowControlArea::Min, Icon::WindowMinimize),
        (WindowControlArea::Max, maximize),
        (WindowControlArea::Close, Icon::WindowClose),
    ];
    let buttons = buttons
        .into_iter()
        .map(|(area, glyph)| button(area, glyph, backdrop));
    let row = div().flex_none().flex().items_center().gap_1p5();
    Some(row.children(buttons).into_any_element())
}

fn button(area: WindowControlArea, glyph: Icon, backdrop: Backdrop) -> impl IntoElement {
    let hover: Rgba = match area {
        WindowControlArea::Close => rgba(CLOSE_HOVER),
        _ => rgba(HOVER),
    };
    div()
        .id(SharedString::from(format!("window-{area:?}")))
        .size(px(BUTTON))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .when(backdrop == Backdrop::Video, |b| b.bg(rgba(OVER_VIDEO)))
        // Over a place the window is dragged by: this, not the drag.
        .occlude()
        .window_control_area(area)
        .hover(move |style| style.bg(hover))
        .child(glyph_shown(glyph))
}

/// A button's glyph. Maximize's turns into Restore and back as the window
/// is maximized and restored: the new one fades in.
fn glyph_shown(glyph: Icon) -> AnyElement {
    let drawn = icon(glyph).size(px(GLYPH)).text_color(rgb(TEXT));
    if !motion::enabled() || !matches!(glyph, Icon::WindowMaximize | Icon::WindowRestore) {
        return drawn.into_any_element();
    }
    let fade = Animation::new(APPEAR.time()).with_easing(motion::ease_in_out);
    drawn
        .with_animation(
            SharedString::from(format!("window-glyph-{glyph:?}")),
            fade,
            |glyph, shown| glyph.opacity(shown),
        )
        .into_any_element()
}

/// Moves the window with the mouse, its left button held, as a title bar
/// would (on Windows; the Mac's title bar does it there).
pub fn drag_window(window: &Window) {
    #[cfg(windows)]
    if let Some(hwnd) = crate::test_window::handle(window) {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_SYSCOMMAND};
        /// `SC_MOVE` by the mouse, held down already.
        const SC_DRAGMOVE: usize = 0xF012;
        // Posted, so Windows' move runs after GPUI has handled this event.
        unsafe {
            let _ = ReleaseCapture();
            let _ = PostMessageW(
                Some(HWND(hwnd as *mut _)),
                WM_SYSCOMMAND,
                WPARAM(SC_DRAGMOVE),
                LPARAM(0),
            );
        }
    }
    let _ = window;
}

/// The window is dragged by this, laid under a bar's (occluding) controls;
/// its top edge is left for resizing unless the window is maximized.
pub fn drag_area(window: &Window) -> Option<Div> {
    if !DRAWN || window.is_fullscreen() {
        return None;
    }
    let edge = match window.is_maximized() {
        true => 0.0,
        false => RESIZE_EDGE,
    };
    Some(
        div()
            .absolute()
            .top(px(edge))
            .left_0()
            .right_0()
            .bottom_0()
            .window_control_area(WindowControlArea::Drag),
    )
}
