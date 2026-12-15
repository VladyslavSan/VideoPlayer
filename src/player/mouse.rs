//! The mouse over the video: clicks show or hide the controls, a press and
//! drag moves the window, moves bring the controls back and carry slider
//! drags (`seek_bar` has the sliders themselves).

use std::time::Instant;

use gpui::{Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window};

use super::Player;
use crate::ui::window_controls;

impl Player {
    pub(super) fn on_stage_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A click never pauses (too easy by accident): it shows or hides the
        // controls once released (it may yet drag); a double one, fullscreen.
        if self.panels.open().is_some() {
            // A click outside the panel just closes it.
            self.panels.close();
        } else if event.click_count == 2 {
            window.toggle_fullscreen();
        } else {
            return self.activity.press(event.position);
        }
        self.poke(cx);
    }

    /// A click on the video: shows the controls, or hides them.
    fn clicked(&mut self, cx: &mut Context<Self>) {
        if self.controls_visible() {
            // They stay up while paused or while a panel or countdown shows.
            self.activity.hide_controls();
            return cx.notify();
        }
        self.poke(cx);
    }

    pub(super) fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = event.pressed_button == Some(MouseButton::Left);
        if held && !window.is_fullscreen() && self.activity.starts_drag(event.position) {
            return window_controls::drag_window(window);
        }
        if !self.controls_visible() && !self.activity.reveals(event.position, Instant::now()) {
            return;
        }
        let button_held = event.pressed_button == Some(MouseButton::Left);
        self.drag_to(event.position, button_held, cx);
        self.poke(cx);
    }

    pub(super) fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.activity.release() {
            return self.clicked(cx);
        }
        // Only the end of a slider drag counts as activity otherwise.
        if self.sliders.is_dragging() {
            self.finish_drag(cx);
            self.poke(cx);
        }
    }
}
