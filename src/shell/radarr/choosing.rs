//! Choosing a movie's release on its page, the library's or Radarr's: the
//! Choose Release button, and under the buttons where replacing the movie
//! is at and the list of releases.

use gpui::{AnyElement, Context, Entity, div, prelude::*};

use super::{MovieKey, Movies};
use crate::arr::Target;
use crate::shell::page_motion::Motion;
use crate::shell::releases::{self, ListKey, Releases, Source};

/// The movie, as the release lists know it.
fn list_key(key: MovieKey) -> ListKey {
    ListKey::Movie {
        server: key.server,
        movie: key.movie,
    }
}

/// Choose Release, opening the movie's release list; or Hide Releases.
/// `file`: Radarr has the movie's file, so a release picked replaces it.
pub(in crate::shell) fn choose_button<V: 'static>(
    movies: &Entity<Movies>,
    releases: &Entity<Releases>,
    key: MovieKey,
    title: &str,
    file: bool,
    motion: &Motion,
    cx: &mut Context<V>,
) -> AnyElement {
    let lists = releases::Drawing::of(releases, cx);
    let (movies, releases, title) = (movies.clone(), releases.clone(), title.to_string());
    lists.choose_button(&list_key(key), true, motion, cx, move |_, _, cx| {
        let Some(client) = movies.read(cx).radarr(key.server, cx) else {
            return;
        };
        let source = Source {
            client,
            server: key.server,
            target: Target::Movie { movie: key.movie },
            title: title.clone(),
            replaces: file,
        };
        releases.update(cx, |releases, cx| {
            releases.toggle(list_key(key), source, cx)
        });
    })
}

/// Versions, opening the movie's Downloaded Versions panel without searching
/// indexers; or Hide Versions.
pub(in crate::shell) fn versions_button<V: 'static>(
    movies: &Entity<Movies>,
    releases: &Entity<Releases>,
    key: MovieKey,
    title: &str,
    file: bool,
    motion: &Motion,
    cx: &mut Context<V>,
) -> AnyElement {
    let lists = releases::Drawing::of(releases, cx);
    let (movies, releases, title) = (movies.clone(), releases.clone(), title.to_string());
    lists.versions_button(&list_key(key), true, motion, cx, move |_, _, cx| {
        let Some(client) = movies.read(cx).radarr(key.server, cx) else {
            return;
        };
        let source = Source {
            client,
            server: key.server,
            target: Target::Movie { movie: key.movie },
            title: title.clone(),
            replaces: file,
        };
        releases.update(cx, |releases, cx| {
            releases.toggle_versions(list_key(key), source, cx)
        });
    })
}

/// Under the movie's buttons: where replacing it is at, and its release
/// list while open. Its height eases as they come and go.
pub(in crate::shell) fn release_area<V: 'static>(
    releases: &Entity<Releases>,
    key: MovieKey,
    motion: &Motion,
    cx: &mut Context<V>,
) -> AnyElement {
    let target = Target::Movie { movie: key.movie };
    let replacements = releases.read(cx).replacements().clone();
    let note = replacements.read(cx).note(key.server, target, motion);
    let panel = releases::Drawing::of(releases, cx).panel(&list_key(key), motion, cx);
    let shown = note.is_some() || panel.is_some();
    let content = div()
        .flex()
        .flex_col()
        .gap_4()
        .pt_4()
        .children(note)
        .children(panel);
    motion.resizing(
        format!("movie-releases-{}-{}", key.server, key.movie),
        div().when(shown, |d| d.child(content)).into_any_element(),
    )
}
