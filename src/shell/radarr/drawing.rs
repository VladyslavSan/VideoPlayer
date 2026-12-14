//! What a page draws of the watched movies: a movie's Notify When Out
//! button and its watch under it (what's known, and which indexers to
//! wait for), and Waiting For's list of every watch.

use std::time::Instant;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FontWeight, SharedString, div, prelude::*, rgb,
};

use super::{MovieKey, MovieWatch, Movies};
use crate::motion::APPEAR;
use crate::shell::page_motion::Motion;
use crate::shell::releases::{Chip, ChipWas, chip_row, note, short_indexer};
use crate::shell::{MUTED, TEXT, widgets};

/// Whether something stopped at `at` has faded out.
fn faded(stopped: Option<Instant>) -> bool {
    stopped.is_some_and(|at| at.elapsed() >= APPEAR.time())
}

/// Notify When Out, or Stop Watching.
pub(in crate::shell) fn watch_button<V: 'static>(
    movies: &Entity<Movies>,
    key: MovieKey,
    title: &str,
    motion: &Motion,
    cx: &mut Context<V>,
) -> AnyElement {
    let watching = movies.read(cx).watch(key).is_some();
    let label = if watching {
        "Stop Watching"
    } else {
        "Notify When Out"
    };
    let label = motion.changing_text(format!("movie-watch-label-{}", key.movie), label, |text| {
        div().whitespace_nowrap().child(text)
    });
    // As wide as the longer label, so the button keeps its width.
    let label = div()
        .relative()
        .child(div().opacity(0.0).child("Notify When Out"))
        .child(div().absolute().top_0().left_0().child(label));
    let (movies, title) = (movies.clone(), title.to_string());
    widgets::button_with("movie-watch", label, cx, move |_, _, cx| {
        let title = title.clone();
        movies.update(cx, |movies, cx| {
            if watching {
                movies.stop_watching(key, cx);
            } else {
                movies.watch_movie(key, title, cx);
            }
        });
    })
}

/// The watch under a movie's buttons: what's known, and which indexers'
/// releases to wait for. It fades in, and out when stopped.
pub(in crate::shell) fn watch_panel<V: 'static>(
    movies: &Entity<Movies>,
    key: MovieKey,
    motion: &Motion,
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    let (watch, stopped) = movies.read(cx).shown_watch(key)?;
    if faded(stopped) {
        return None;
    }
    let watch = watch.clone();
    let id = format!("movie-watch-{}-{}", key.server, key.movie);
    let status = motion.changing_text(format!("{id}-status"), watch.status(), |text| {
        note(text.to_string(), MUTED)
    });
    let panel = div()
        .flex()
        .flex_col()
        .gap_2()
        .child(status)
        .children(preferred_chips(movies, &watch, motion, cx));
    let panel = motion.arriving(format!("{id}-panel"), panel);
    Some(motion.fading_out(stopped, div().child(panel)))
}

/// A chip for each of the server's indexers, on for those preferred; the
/// row fades in once Radarr has listed them.
fn preferred_chips<V: 'static>(
    movies: &Entity<Movies>,
    watch: &MovieWatch,
    motion: &Motion,
    cx: &mut Context<V>,
) -> Option<AnyElement> {
    let key = watch.key();
    let model = movies.read(cx);
    let listed = model.indexers.get(&watch.server);
    let mut names: Vec<String> = listed.filter(|l| !l.is_empty())?.clone();
    // Preferred ones Radarr no longer lists still show, to be turned off.
    for name in &watch.preferred {
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    let fading: Vec<_> = model
        .preferred_changes
        .iter()
        .filter(|c| c.key == key && c.at.elapsed() < APPEAR.time())
        .map(|c| {
            (
                c.indexer.clone(),
                ChipWas {
                    on: c.was,
                    change: c.change,
                },
            )
        })
        .collect();
    let chips = names
        .into_iter()
        .map(|name| {
            let id = format!("movie-prefer-{}-{}-{name}", key.server, key.movie);
            let was = fading
                .iter()
                .rev()
                .find(|(i, _)| *i == name)
                .map(|(_, w)| *w);
            let chip = Chip {
                id: id.clone().into(),
                content: div()
                    .px_3()
                    .py_1()
                    .child(short_indexer(&name).to_string())
                    .into_any_element(),
                on: watch.preferred.contains(&name),
                was,
            };
            let movies = movies.clone();
            chip.draw(motion)
                .id(SharedString::from(id))
                .cursor_pointer()
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    let name = name.clone();
                    movies.update(cx, |movies, cx| movies.toggle_preferred(key, name, cx));
                }))
                .into_any_element()
        })
        .collect();
    let row = div().child(chip_row("Wait for", chips));
    Some(motion.arriving(format!("movie-chips-{}-{}", key.server, key.movie), row))
}

/// Waiting For's list of watched movies: each one's title (`open` shows
/// its page), what's known, and a button to stop watching.
pub(in crate::shell) fn watch_list<V: 'static>(
    movies: &Entity<Movies>,
    motion: &Motion,
    open: fn(&mut V, MovieKey, &mut Context<V>),
    cx: &mut Context<V>,
) -> Vec<AnyElement> {
    let shown = movies.read(cx).shown_watches();
    shown
        .into_iter()
        .map(|(watch, stopped)| {
            let key = watch.key();
            let id = format!("waiting-movie-{}-{}", key.server, key.movie);
            let heading = div()
                .id(SharedString::from(format!("{id}-open")))
                .cursor_pointer()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(TEXT))
                .child(watch.title.clone())
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| open(view, key, cx)));
            let status = motion.changing_text(format!("{id}-status"), watch.status(), |text| {
                note(text.to_string(), MUTED)
            });
            let movies = movies.clone();
            let stop = widgets::button(
                SharedString::from(format!("{id}-stop")),
                "Stop Watching",
                cx,
                move |_, _, cx| movies.update(cx, |movies, cx| movies.stop_watching(key, cx)),
            );
            let text = div().flex_1().flex().flex_col().gap_1();
            let line = div()
                .flex()
                .items_center()
                .gap_4()
                .child(text.child(heading).child(status))
                .child(stop);
            let fold = format!("{id}-fold");
            let line = motion.arriving(id, line);
            // Faded out: gone, while the fold around it eases shut.
            let line = (!faded(stopped)).then(|| motion.fading_out(stopped, div().child(line)));
            motion.resizing(fold, div().children(line).into_any_element())
        })
        .collect()
}
