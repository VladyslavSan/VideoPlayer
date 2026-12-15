//! The subtitles panel: OpenSubtitles' subtitles for the video in one
//! language, best first. A click downloads one and turns it on. The panel
//! keeps one height whatever it shows, and its contents dissolve from one
//! state to the next.

use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, Div, FontWeight, MouseDownEvent,
    SharedString, Stateful, Window, div, prelude::*, px, rgb, rgba,
};

use super::{ACCENT, MUTED};
use crate::motion::{self, OVERLAY, ease_in_out};
use crate::opensubtitles::{Found, LANGUAGES};
use crate::player::Player;
use crate::player::finding::{ListShown, Outcome};
use crate::ui::icons::{Icon, icon};
use crate::ui::menu;

/// The height of the part under the header, whatever it shows.
const BODY_HEIGHT: f32 = 300.0;
/// What lies under the mouse on a row.
const ROW_HOVER: u32 = 0xffffff14;
const PROBLEM: u32 = 0xff8a80;
/// "Searching…" waits this long, so a quick answer never flashes it.
const SEARCHING_SHOWN_AFTER: f32 = 0.35;

/// What a result's row says under its name.
fn details(found: &Found) -> String {
    let mut parts = Vec::new();
    if found.matches_file {
        parts.push("Made for your file".to_string());
    }
    parts.push(match found.downloads {
        1 => "1 download".to_string(),
        n => format!("{n} downloads"),
    });
    if found.hearing_impaired {
        parts.push("For the hard of hearing".into());
    }
    if found.foreign_parts_only {
        parts.push("Foreign parts only".into());
    }
    if found.ai_translated {
        parts.push("AI translated".into());
    } else if found.machine_translated {
        parts.push("Machine translated".into());
    }
    if found.trusted {
        parts.push("Trusted uploader".into());
    }
    parts.join(" · ")
}

/// What the body says when it isn't listing results.
fn status_text(cannot: Option<&str>, outcome: Option<&Outcome>, language: &str) -> String {
    if let Some(cannot) = cannot {
        return cannot.to_string();
    }
    match outcome {
        None => String::new(),
        Some(Outcome::Searching { since })
            if since.elapsed().as_secs_f32() >= SEARCHING_SHOWN_AFTER =>
        {
            "Searching OpenSubtitles…".into()
        }
        Some(Outcome::Searching { .. }) => String::new(),
        Some(Outcome::Found(found)) if found.is_empty() => {
            format!("OpenSubtitles has no {language} subtitles for this video.")
        }
        Some(Outcome::Found(_)) => String::new(),
        Some(Outcome::Failed(why)) => why.clone(),
    }
}

impl Player {
    pub(super) fn subtitle_search(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let finding = &self.finding;
        let language = finding.language;
        let outcome = finding.outcome();
        let listed = match outcome {
            Some(Outcome::Found(found)) if !found.is_empty() => Some(language.code),
            _ => None,
        };
        let status = status_text(finding.cannot_search(), outcome, language.name);
        let failed = matches!(outcome, Some(Outcome::Failed(_)));
        let note = finding.note.clone();
        Self::panel_frame("subtitles-panel")
            .flex()
            .flex_col()
            .gap_2()
            .child(self.finding_header(window, cx))
            .child(
                div()
                    .relative()
                    .h(px(BODY_HEIGHT))
                    .children(self.finding_lists(listed, cx))
                    .child(self.finding_status(status, failed, cx)),
            )
            .child(self.fades.swaps.draw(
                "finding-note",
                note.as_ref().map_or(String::new(), |n| n.text.clone()),
                move |text| {
                    let problem = note.as_ref().is_some_and(|n| n.problem);
                    div()
                        .w_full()
                        .min_h(px(18.0))
                        .px_2()
                        .text_xs()
                        .text_color(rgb(if problem { PROBLEM } else { MUTED }))
                        .child(text)
                },
            ))
    }

    /// Back, the panel's name, and the language menu.
    fn finding_header(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let back = self.icon_button("finding-back", Icon::Back, 18.0, cx, |this, _, _| {
            this.close_finding()
        });
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(back.size(px(32.0)))
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Subtitles from OpenSubtitles"),
            )
            .child(self.finding_language_picker(window, cx))
    }

    fn finding_language_picker(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let finding = &self.finding;
        let lit = finding.menu.lit(|_| true);
        let mut picker = div().relative().flex().child(
            menu::trigger(
                "finding-language",
                self.fades
                    .swaps
                    .draw("finding-language", finding.language.name, |name| {
                        div().child(name)
                    }),
                lit,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.finding.toggle_menu();
                this.poke(cx);
            })),
        );
        for shown in finding.menu.drawn() {
            let items = LANGUAGES
                .iter()
                .enumerate()
                .map(|(i, language)| {
                    menu::item(
                        ("finding-language-choice", i),
                        language.name,
                        language == *shown.value,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.pick_finding_language(language, cx);
                        this.poke(cx);
                    }))
                    .into_any_element()
                })
                .collect();
            picker = picker.child(menu::popup(
                &shown,
                false,
                items,
                window,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.finding.menu.close();
                    this.poke(cx);
                }),
            ));
        }
        picker.into_any_element()
    }

    /// The results listed, and the list before them fading out for a
    /// moment after the language changes.
    fn finding_lists(
        &self,
        listed: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let ListShown { key, before, at } = self.finding.list_shown(listed);
        let progress = at.elapsed().as_secs_f32() / OVERLAY.time().as_secs_f32();
        let changing = motion::enabled() && progress < 1.0;
        let mut lists = Vec::new();
        if changing && let Some(before) = before {
            let results = self.finding.results(before);
            let shown = 1.0 - ease_in_out(progress);
            lists.push(
                self.result_list(before, results, false, cx)
                    .absolute()
                    .inset_0()
                    .opacity(shown)
                    .into_any_element(),
            );
        }
        if let Some(key) = key {
            let results = self.finding.results(key);
            let list = self
                .result_list(key, results, true, cx)
                .absolute()
                .inset_0();
            lists.push(if changing {
                list.with_animation(
                    SharedString::from(format!("finding-list-{key}-{at:?}")),
                    Animation::new(OVERLAY.time()).with_easing(ease_in_out),
                    |list, t| list.opacity(t),
                )
                .into_any_element()
            } else {
                list.into_any_element()
            });
        }
        lists
    }

    fn result_list(
        &self,
        key: &str,
        results: &[Found],
        live: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let rows: Vec<AnyElement> = results
            .iter()
            .map(|found| self.found_row(key, found, live, cx))
            .collect();
        div()
            .id(SharedString::from(format!("finding-list-{key}-{live}")))
            .flex()
            .flex_col()
            .gap_0p5()
            .overflow_y_scroll()
            .children(rows)
    }

    /// A result: its release and details, and how its download is going.
    fn found_row(
        &self,
        key: &str,
        found: &Found,
        live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = found.file_id;
        let state = if self.finding.downloading == Some(id) {
            "downloading"
        } else if self.finding.loaded.contains(&id) {
            "loaded"
        } else {
            "idle"
        };
        let state = self
            .fades
            .swaps
            .draw(format!("found-state-{key}-{id}"), state, |state| {
                let look = div().flex_none().text_xs().text_color(rgb(MUTED));
                match state.as_ref() {
                    "downloading" => look.child("Downloading…"),
                    "loaded" => {
                        look.child(icon(Icon::Check).size(px(16.0)).text_color(rgb(ACCENT)))
                    }
                    _ => look,
                }
            });
        let row = div()
            .id(SharedString::from(format!("found-{key}-{id}-{live}")))
            .flex()
            .items_center()
            .gap_3()
            .px_2()
            .py_1p5()
            .rounded_lg()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(div().text_sm().truncate().child(found.name().to_string()))
                    .child(
                        div()
                            .text_xs()
                            .truncate()
                            .text_color(rgb(if found.matches_file { ACCENT } else { MUTED }))
                            .child(details(found)),
                    ),
            )
            .child(state);
        if !live {
            return row.into_any_element();
        }
        let found = found.clone();
        row.cursor_pointer()
            .hover(|s| s.bg(rgba(ROW_HOVER)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.load_found(found.clone(), cx);
                this.poke(cx);
            }))
            .into_any_element()
    }

    /// The body's words when it isn't listing results: searching, nothing
    /// found, or what went wrong (a click on which tries again).
    fn finding_status(&self, status: String, failed: bool, cx: &mut Context<Self>) -> AnyElement {
        let text = self
            .fades
            .swaps
            .draw("finding-status", status, move |text| {
                div()
                    .max_w(px(460.0))
                    .text_sm()
                    .text_center()
                    .text_color(rgb(if failed { PROBLEM } else { MUTED }))
                    .child(text)
            });
        div()
            .id("finding-status")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .px_6()
            .child(text)
            .when(failed, |d| {
                d.cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.retry_subtitle_search(cx);
                        this.poke(cx);
                    }))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn found() -> Found {
        Found {
            file_id: 1,
            release: "Movie.2019.1080p".into(),
            file_name: "movie.srt".into(),
            language: "en".into(),
            downloads: 1200,
            matches_file: true,
            hearing_impaired: true,
            machine_translated: false,
            ai_translated: false,
            trusted: true,
            foreign_parts_only: false,
        }
    }

    #[test]
    fn a_row_says_what_sets_it_apart() {
        assert_eq!(
            details(&found()),
            "Made for your file · 1200 downloads · For the hard of hearing · Trusted uploader"
        );
        let plain = Found {
            matches_file: false,
            hearing_impaired: false,
            trusted: false,
            downloads: 1,
            ai_translated: true,
            ..found()
        };
        assert_eq!(details(&plain), "1 download · AI translated");
    }

    #[test]
    fn searching_waits_before_it_shows() {
        let just = Outcome::Searching {
            since: Instant::now(),
        };
        assert_eq!(status_text(None, Some(&just), "English"), "");
        let none = Outcome::Found(Vec::new());
        assert_eq!(
            status_text(None, Some(&none), "English"),
            "OpenSubtitles has no English subtitles for this video."
        );
        assert_eq!(
            status_text(Some("Add an account."), None, "English"),
            "Add an account."
        );
    }
}
