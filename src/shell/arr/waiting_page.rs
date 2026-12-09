//! Waiting For: what's watched until it's out. Each watched season and
//! movie, with what's known of it, its page a click away, and Stop
//! Watching.

use std::time::Instant;

use gpui::{AnyElement, Context, FontWeight, div, prelude::*, rgb};

use super::{Event, Pages};
use crate::arr::Kind;
use crate::arr::connections::Id;
use crate::motion::APPEAR;
use crate::shell::radarr::{self, MovieKey};
use crate::shell::{MUTED, sonarr, widgets};

impl Pages {
    /// The page: its title, then the watched seasons and movies, or how to
    /// watch one.
    pub(in crate::shell) fn waiting_page(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let title = div()
            .pt_6()
            .text_2xl()
            .font_weight(FontWeight::BOLD)
            .child("Waiting For");
        let seasons = self.watched_seasons(cx);
        let movies = self.watched_movies(cx);
        let empty = seasons.is_none() && movies.is_none();
        // Always there, so their height eases as watches come and go.
        let seasons = div().children(seasons).into_any_element();
        let movies = div().children(movies).into_any_element();
        let mut page = vec![
            title.into_any_element(),
            self.motion.resizing("waiting-seasons", seasons),
            self.motion.resizing("waiting-movies", movies),
        ];
        if empty {
            let note = div().pt_6().text_color(rgb(MUTED)).child(
                "Nothing yet. Notify When Complete on a season (on its show's page) or Notify \
                 When Out on a movie (on its Radarr page) puts it here: you'll hear when it's \
                 out, then when a release is on your indexers.",
            );
            page.push(self.motion.arriving("waiting-empty", note));
        }
        page
    }

    /// The watched seasons, if any: what's known of each.
    fn watched_seasons(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let drawing = sonarr::Drawing::of(&self.shows, cx);
        let open = |_: &mut Self, show: String, cx: &mut Context<Self>| {
            cx.emit(Event::WatchOpened { show });
        };
        let lines = drawing.watch_list(&self.motion, open, cx);
        self.watch_section("Seasons", lines, drawing.all_unwatched_at())
    }

    /// The watched movies, if any: what's known of each.
    fn watched_movies(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = |this: &mut Self, key: MovieKey, cx: &mut Context<Self>| {
            let app = Id {
                server: key.server,
                kind: Kind::Radarr,
            };
            this.open_tracked(app, key.movie, cx);
        };
        let lines = radarr::drawing::watch_list(&self.movies, &self.motion, open, cx);
        let stopped = self.movies.read(cx).all_unwatched_at();
        self.watch_section("Movies", lines, stopped)
    }

    /// A titled list of watches, fading out once its last one was
    /// `stopped`; none once that has faded, or if there are none.
    fn watch_section(
        &self,
        title: &str,
        lines: Vec<AnyElement>,
        stopped: Option<Instant>,
    ) -> Option<AnyElement> {
        // The last one faded out: the heading goes with it, in one fold.
        let all_faded = stopped.is_some_and(|at| at.elapsed() >= APPEAR.time());
        if lines.is_empty() || all_faded {
            return None;
        }
        let list = div().flex().flex_col().gap_3().children(lines);
        let section = div().child(widgets::section(title, list));
        Some(self.motion.fading_out(stopped, section))
    }
}
