//! Small pieces every page is built from: buttons, a labelled text field, a
//! titled section, a wrapping grid of cards. They hold no state; a button
//! calls back into the view that draws it.

use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, ElementId, Entity, FontWeight,
    SharedString, Window, div, prelude::*, rgb, rgba,
};

use super::{ACCENT, MUTED, TEXT};
use crate::motion::{self, APPEAR};
use crate::ui::text_input::TextInput;

/// A small button, as on the bars and in Settings.
pub(super) fn button<V: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &mut Context<V>,
    action: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    button_with(id, label.into(), cx, action)
}

/// A small button showing `content` (text that changes in place, say).
pub(super) fn button_with<V: 'static>(
    id: impl Into<ElementId>,
    content: impl IntoElement,
    cx: &mut Context<V>,
    action: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    div()
        .id(id.into())
        .flex_none()
        .px_3()
        .py_1p5()
        .rounded_md()
        .text_sm()
        .bg(rgba(0xffffff14))
        .hover(|s| s.bg(rgba(0xffffff26)))
        .cursor_pointer()
        .child(content)
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| action(view, window, cx)))
        .into_any_element()
}

/// How an action button stands out.
#[derive(Clone, Copy)]
enum Weight {
    /// The page's main action (Play): light on the dark page.
    Primary,
    Plain,
}

/// The main action on a details page, as a light pill.
pub(super) fn primary_action_button<V: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &mut Context<V>,
    action: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    pill(id.into(), label.into(), Weight::Primary)
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| action(view, window, cx)))
        .into_any_element()
}

/// Another action on a details page, as a dim pill.
pub(super) fn action_button<V: 'static>(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &mut Context<V>,
    action: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    pill(id.into(), label.into(), Weight::Plain)
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| action(view, window, cx)))
        .into_any_element()
}

/// A page's plain button showing `content` (text that changes in place,
/// say).
pub(super) fn action_button_with<V: 'static>(
    id: impl Into<ElementId>,
    content: impl IntoElement,
    cx: &mut Context<V>,
    action: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> AnyElement {
    pill(id.into(), content, Weight::Plain)
        .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| action(view, window, cx)))
        .into_any_element()
}

fn pill(id: ElementId, content: impl IntoElement, weight: Weight) -> gpui::Stateful<gpui::Div> {
    let (background, text) = match weight {
        Weight::Primary => (0xf4f5f7ff, 0x101218),
        Weight::Plain => (0xffffff1f, TEXT),
    };
    div()
        .id(id)
        .px_5()
        .py_2()
        .rounded_full()
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .bg(rgba(background))
        .text_color(rgb(text))
        .hover(|s| s.opacity(0.85))
        .child(content)
}

/// A text input under its label.
pub(super) fn field(label: &str, input: &Entity<TextInput>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(label.to_string()),
        )
        .child(input.clone())
        .into_any_element()
}

/// A row of choices under its title, one of them picked.
pub(super) struct Choices<'a> {
    pub id: &'a str,
    pub title: &'a str,
    /// Each choice's label, and whether it's the one picked.
    pub options: Vec<(String, bool)>,
    /// The pick before the last one, while that change fades.
    pub was: Option<Repicked>,
}

/// Which choice was picked before a change, and which change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Repicked {
    pub index: Option<usize>,
    pub change: u64,
}

/// A row of choices; the picked one's accent fades in as the last one's
/// fades out. `pick` gets the index of the one clicked.
pub(super) fn chips<V: 'static>(
    choices: Choices,
    cx: &mut Context<V>,
    pick: impl Fn(&mut V, usize) + Clone + 'static,
) -> AnyElement {
    let Choices {
        id,
        title,
        options,
        was,
    } = choices;
    let shown = |on: bool| if on { 1.0 } else { 0.0 };
    let chips = options.into_iter().enumerate().map(|(i, (label, on))| {
        let pick = pick.clone();
        let accent = div().absolute().inset_0().rounded_md().bg(rgb(ACCENT));
        let before = was.map(|was| (was.index == Some(i), was.change));
        let accent = match before.filter(|(before, _)| *before != on && motion::enabled()) {
            Some((before, change)) => accent
                .with_animation(
                    SharedString::from(format!("{id}-{i}-accent-{change}")),
                    Animation::new(APPEAR.time()).with_easing(motion::ease_in_out),
                    move |accent, t| {
                        accent.opacity(shown(before) + (shown(on) - shown(before)) * t)
                    },
                )
                .into_any_element(),
            None => accent.opacity(shown(on)).into_any_element(),
        };
        div()
            .id(SharedString::from(format!("{id}-{i}")))
            .relative()
            .px_3()
            .py_1()
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .bg(rgba(0xffffff12))
            .when(!on, |d| d.hover(|s| s.bg(rgba(0xffffff26))))
            .child(accent)
            .child(div().relative().child(label))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                pick(this, i);
                cx.notify();
            }))
    });
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(
            div()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(title.to_string()),
        )
        .child(div().flex().flex_wrap().gap_2().children(chips))
        .into_any_element()
}

/// A part of a page under its title.
pub(super) fn section(title: &str, body: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .pt_6()
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_string()),
        )
        .child(body)
        .into_any_element()
}

/// Cards side by side, wrapping onto as many rows as they need.
pub(super) fn grid(cards: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .gap_5()
        .children(cards)
        .into_any_element()
}
