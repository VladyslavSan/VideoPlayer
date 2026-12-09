//! What a page draws of the watched seasons: a season's Notify When
//! Complete button and its watch under the row (what's known, and which
//! indexers to wait for), and Waiting For's list of every watch.

use std::time::Instant;

use gpui::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div, prelude::*, rgb};

use super::releases::{Chip, ChipWas, chip_row, note};
use super::watch::SeasonWatch;
use super::{Drawing, SeasonKey, release_order};
use crate::arr::SeasonSummary;
use crate::motion::APPEAR;
use crate::shell::page_motion::Motion;
use crate::shell::{MUTED, TEXT, widgets};

/// A watch as drawn: going on, or just stopped and fading out.
struct Shown<'a> {
    watch: &'a SeasonWatch,
    /// When it was stopped, if it was.
    stopped: Option<Instant>,
}

impl Drawing {
    /// The season's watch, or the one just stopped while it fades.
    fn shown_watch(&self, key: &SeasonKey) -> Option<Shown<'_>> {
        if let Some(watch) = self.state.watch(key) {
            return Some(Shown {
                watch,
                stopped: None,
            });
        }
        let unwatched = self.state.unwatched.get(key)?;
        Some(Shown {
            watch: &unwatched.watch,
            stopped: Some(unwatched.at),
        })
    }

    /// Whether the season is watched, or was until it was stopped on the
    /// page open.
    pub(super) fn has_watch(&self, key: &SeasonKey) -> bool {
        self.shown_watch(key).is_some() || self.state.kept.contains(key)
    }

    /// Notify When Complete, or Stop Watching, for a season with episodes
    /// to air or to get, or a watch.
    pub(super) fn watch_button<V: 'static>(
        &self,
        key: &SeasonKey,
        season: &SeasonSummary,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        let shown = self.shown_watch(key);
        let settled = season.upcoming == 0 && season.missing == 0;
        if settled && shown.is_none() && !self.state.kept.contains(key) {
            return None;
        }
        let watching = shown.as_ref().is_some_and(|s| s.stopped.is_none());
        let (show, number) = (key.show.clone(), key.season);
        let label = if watching {
            "Stop Watching"
        } else {
            "Notify When Complete"
        };
        let label = motion.changing_text(format!("watch-label-{show}-{number}"), label, |text| {
            div().whitespace_nowrap().child(text)
        });
        // As wide as the longer label, so the button keeps its width.
        let label = div()
            .relative()
            .child(div().opacity(0.0).child("Notify When Complete"))
            .child(div().absolute().top_0().left_0().child(label));
        let shows = self.shows.clone();
        let button = widgets::button_with(
            SharedString::from(format!("sonarr-watch-{number}")),
            label,
            cx,
            move |_, _, cx| {
                let show = show.clone();
                shows.update(cx, |shows, cx| {
                    if watching {
                        shows.stop_watching(show, number, cx);
                    } else {
                        shows.watch_season(show, number, cx);
                    }
                });
            },
        );
        Some(button)
    }

    /// The watch under a season's row: what's known, and which indexers'
    /// packs to wait for. It fades in, and out when stopped.
    pub(super) fn watch_panel<V: 'static>(
        &self,
        key: &SeasonKey,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        let shown = self.shown_watch(key)?;
        // Faded out: gone, so the row's fold eases shut at once.
        if shown
            .stopped
            .is_some_and(|at| at.elapsed() >= APPEAR.time())
        {
            return None;
        }
        let watch = shown.watch;
        let (show, number) = (&key.show, key.season);
        let status = motion.changing_text(
            format!("watch-status-{show}-{number}"),
            watch.status(),
            |text| note(text.to_string(), MUTED),
        );
        let panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(status)
            .children(self.preferred_chips(key, watch, motion, cx));
        let panel = motion.arriving(format!("watch-panel-{show}-{number}"), panel);
        Some(motion.fading_out(shown.stopped, div().child(panel)))
    }

    /// A chip for each of the server's indexers, on for those preferred;
    /// the row fades in once Sonarr has listed them.
    fn preferred_chips<V: 'static>(
        &self,
        key: &SeasonKey,
        watch: &SeasonWatch,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        let listed = self.state.indexers.get(&watch.server);
        let mut names: Vec<String> = listed.filter(|l| !l.is_empty())?.clone();
        // Preferred ones Sonarr no longer lists still show, to be turned off.
        for name in &watch.preferred {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        let fading = self.state.preferred_changes.iter();
        let fading: Vec<_> = fading
            .filter(|c| c.key == *key && c.at.elapsed() < APPEAR.time())
            .collect();
        let chips = names
            .into_iter()
            .map(|name| {
                let id = format!("watch-prefer-{}-{}-{name}", key.show, key.season);
                let last = fading.iter().rev().find(|c| c.indexer == name);
                let was = last.map(|c| ChipWas {
                    on: c.was,
                    change: c.change,
                });
                let chip = Chip {
                    id: id.clone().into(),
                    content: div()
                        .px_3()
                        .py_1()
                        .child(release_order::short_indexer(&name).to_string())
                        .into_any_element(),
                    on: watch.preferred.contains(&name),
                    was,
                };
                let (shows, key) = (self.shows.clone(), key.clone());
                chip.draw(motion)
                    .id(SharedString::from(id))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let (key, name) = (key.clone(), name.clone());
                        shows.update(cx, |shows, cx| shows.toggle_preferred(key, name, cx));
                    }))
                    .into_any_element()
            })
            .collect();
        let row = div().child(chip_row("Wait for", chips));
        let id = format!("watch-chips-{}-{}", key.show, key.season);
        Some(motion.arriving(id, row))
    }

    /// Waiting For's list of watched seasons: each one's show and season (`open`
    /// shows its page), what's known, and a button to stop watching.
    pub(in crate::shell) fn watch_list<V: 'static>(
        &self,
        motion: &Motion,
        open: fn(&mut V, String, &mut Context<V>),
        cx: &mut Context<V>,
    ) -> Vec<AnyElement> {
        let watches = self.state.watches.iter().map(|watch| Shown {
            watch,
            stopped: None,
        });
        let unwatched = self.state.unwatched.values().map(|u| Shown {
            watch: &u.watch,
            stopped: Some(u.at),
        });
        let mut shown: Vec<Shown> = watches.chain(unwatched).collect();
        shown.sort_by(|a, b| {
            (&a.watch.title, a.watch.season).cmp(&(&b.watch.title, b.watch.season))
        });
        shown
            .into_iter()
            .map(|shown| self.watch_line(&shown, motion, open, cx))
            .collect()
    }

    /// When the last watch was stopped, if every one has been and they're
    /// still fading out.
    pub(in crate::shell) fn all_unwatched_at(&self) -> Option<Instant> {
        if !self.state.watches.is_empty() {
            return None;
        }
        self.state.unwatched.values().map(|u| u.at).max()
    }

    /// One watched season on Waiting For.
    fn watch_line<V: 'static>(
        &self,
        shown: &Shown,
        motion: &Motion,
        open: fn(&mut V, String, &mut Context<V>),
        cx: &mut Context<V>,
    ) -> AnyElement {
        let watch = shown.watch;
        let (show, season) = (watch.show.clone(), watch.season);
        let id = format!("home-watch-{show}-{season}");
        let heading = div()
            .id(SharedString::from(format!("{id}-open")))
            .cursor_pointer()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(TEXT))
            .child(format!("{} · Season {season}", watch.title))
            .on_click(cx.listener({
                let show = show.clone();
                move |view, _: &ClickEvent, _, cx| open(view, show.clone(), cx)
            }));
        let status = motion.changing_text(format!("{id}-status"), watch.status(), |text| {
            note(text.to_string(), MUTED)
        });
        let shows = self.shows.clone();
        let stop = widgets::button(
            SharedString::from(format!("{id}-stop")),
            "Stop Watching",
            cx,
            move |_, _, cx| {
                let show = show.clone();
                shows.update(cx, |shows, cx| shows.stop_watching(show, season, cx));
            },
        );
        let line = div()
            .flex()
            .items_center()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(heading)
                    .child(status),
            )
            .child(stop);
        let fold = format!("{id}-fold");
        let line = motion.arriving(id, line);
        // Faded out: gone, while the fold around it eases shut.
        let faded = shown
            .stopped
            .is_some_and(|at| at.elapsed() >= APPEAR.time());
        let line = (!faded).then(|| motion.fading_out(shown.stopped, div().child(line)));
        motion.resizing(fold, div().children(line).into_any_element())
    }
}
