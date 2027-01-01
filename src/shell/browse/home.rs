//! Home and each source's page: what to continue watching, then the newest
//! in each library, in rows that scroll sideways. An empty library says how
//! to fill it.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, ClickEvent, Context, ElementId, FontWeight, ScrollHandle, SharedString, div,
    prelude::*, px, rgb,
};

use super::item_cards::Titled;
use super::shelves::{self, Grid, Origin, Sort};
use super::{Event, Pages};
use crate::library::{self, Item};
use crate::shell::navigation::{Navigation, Screen};
use crate::shell::{MUTED, TEXT, widgets};

/// Cards in each row.
const ROW_LIMIT: usize = 20;
/// Cards in the Continue Watching row.
const CONTINUE_LIMIT: usize = 12;

/// Which sources a page of rows covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(in crate::shell) enum Scope {
    /// Home: every source together.
    Everything,
    /// One source's page.
    Source(Origin),
}

impl Scope {
    fn holds(self, item: &Item) -> bool {
        match self {
            Scope::Everything => true,
            Scope::Source(origin) => shelves::origin(item) == origin,
        }
    }

    /// What the ids of the page's rows and cards start with.
    fn prefix(self) -> String {
        match self {
            Scope::Everything => "home".to_string(),
            Scope::Source(origin) => {
                format!(
                    "source-{}",
                    origin.map_or("local".into(), |s| s.to_string())
                )
            }
        }
    }
}

/// A titled row of cards that scrolls sideways.
struct Row {
    id: SharedString,
    title: String,
    cards: Vec<AnyElement>,
    /// The library tab "See all" leads to, if the row has one.
    see_all: Option<Screen>,
    scroll: ScrollHandle,
}

impl Pages {
    /// Home or one source's page: what to continue, then the newest in
    /// each library.
    pub(in crate::shell) fn home(
        &self,
        scope: Scope,
        navigation: &Navigation,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        if let Scope::Source(origin) = scope {
            rows.push(
                div()
                    .pt_6()
                    .text_2xl()
                    .font_weight(FontWeight::BOLD)
                    .child(shelves::source_name(&self.catalog, origin))
                    .into_any_element(),
            );
        }
        if !self.items().any(|i| scope.holds(i)) {
            rows.push(self.nothing_here(scope, cx));
            return rows;
        }
        rows.extend(self.continue_row(scope, navigation, cx));
        rows.extend(self.latest_rows(scope, navigation, cx));
        rows
    }

    /// What a page with nothing on it says instead.
    fn nothing_here(&self, scope: Scope, cx: &mut Context<Self>) -> AnyElement {
        if scope == Scope::Everything {
            return self.empty_state(cx);
        }
        let note = div().pt_10().text_color(rgb(MUTED));
        if !self.library.read(cx).is_fetching() {
            self.motion
                .arriving("nothing-here", note.child("Nothing here yet."))
        } else {
            self.motion
                .waiting("library-loading", note.child("Loading…"))
        }
    }

    /// Half-watched videos, and the next episode of shows being watched,
    /// most recently watched first.
    fn continue_row(
        &self,
        scope: Scope,
        navigation: &Navigation,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let prefix = scope.prefix();
        let continuing = self.with_cache(|cache| {
            if let Some(hit) = cache.home_continue.get(&scope) {
                return hit.clone();
            }
            let by_ptr: HashMap<*const Item, usize> = self
                .catalog
                .items()
                .enumerate()
                .map(|(i, item)| (item as *const Item, i))
                .collect();
            let mut list: Vec<(Option<i64>, &Item)> = self
                .catalog
                .items()
                .filter(|i| scope.holds(i))
                .filter(|i| i.progress().is_some())
                .map(|i| (i.last_played, i))
                .collect();
            list.extend(library::next_up(
                self.catalog.items().filter(|i| scope.holds(i)),
            ));
            list.sort_by_key(|(played, _)| Reverse(*played));
            let ordered: Arc<Vec<usize>> = Arc::new(
                list.into_iter()
                    .take(CONTINUE_LIMIT)
                    .map(|(_, item)| by_ptr[&(item as *const Item)])
                    .collect(),
            );
            cache.home_continue.insert(scope, ordered.clone());
            ordered
        });
        if continuing.is_empty() {
            return None;
        }
        let cards = continuing
            .iter()
            .map(|&idx| {
                self.item_card(
                    &format!("{prefix}-continue"),
                    self.item_at(idx),
                    Titled::WithShow,
                    cx,
                )
            })
            .collect();
        let id: SharedString = format!("{prefix}-continue-row").into();
        let row = Row {
            scroll: navigation.row_scroll(&id),
            id,
            title: "Continue Watching".to_string(),
            cards,
            see_all: None,
        };
        Some(self.row(row, cx))
    }

    /// The newest in each library, like Jellyfin's "Latest ..." rows.
    fn latest_rows(
        &self,
        scope: Scope,
        navigation: &Navigation,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let prefix = scope.prefix();
        let all_sources = self.cached_sources();
        let sources: Vec<_> = all_sources
            .iter()
            .filter(|s| match scope {
                Scope::Everything => true,
                Scope::Source(origin) => s.origin == origin,
            })
            .collect();
        // On Home with several sources, rows say which one they're from.
        let several = scope == Scope::Everything && sources.len() > 1;
        let libraries = sources.iter().flat_map(|source| {
            source
                .libraries
                .iter()
                .map(move |(label, screen)| (source, label, screen.clone()))
        });
        let mut rows = Vec::new();
        for (source, label, screen) in libraries {
            let Some(grid) = Grid::of(&screen) else {
                continue;
            };
            let mut title = match (&grid.shelf.library, grid.shows) {
                (Some(_), _) => format!("Latest {label}"),
                (None, false) => format!("Recently Added {label}"),
                (None, true) => format!("Recently Updated {label}"),
            };
            if several {
                title = format!("{title} · {}", source.name);
            }
            let id: SharedString = format!("{prefix}-{}", grid.id()).into();
            let cards = self.latest_cards(&grid, &format!("recent-{id}"), cx);
            if !cards.is_empty() {
                let row = Row {
                    scroll: navigation.row_scroll(&id),
                    id,
                    title,
                    cards,
                    see_all: Some(screen),
                };
                rows.push(self.row(row, cx));
            }
        }
        rows
    }

    /// The newest of a library, as cards whose ids start with `prefix`.
    fn latest_cards(&self, grid: &Grid, prefix: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if grid.shows {
            let shows = self.cached_shows(grid, Sort::RecentlyAdded);
            shows
                .iter()
                .take(ROW_LIMIT)
                .map(|s| self.show_card(prefix, s, cx))
                .collect()
        } else {
            let movies = self.cached_movies(grid, Sort::RecentlyAdded);
            movies
                .iter()
                .take(ROW_LIMIT)
                .map(|&idx| self.item_card(prefix, self.item_at(idx), Titled::WithShow, cx))
                .collect()
        }
    }

    /// A titled, sideways-scrolling row, optionally with "See all".
    fn row(&self, row: Row, cx: &mut Context<Self>) -> AnyElement {
        let Row {
            id,
            title,
            cards,
            see_all,
            scroll,
        } = row;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .pt_6()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_4()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(see_all.map(|screen| {
                        div()
                            .id(ElementId::Name(format!("{id}-all").into()))
                            .text_sm()
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(TEXT)))
                            .child("See all ›")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.open_tab(screen.clone(), cx)
                            }))
                    })),
            )
            .child({
                let mut row = div()
                    .id(id)
                    .flex()
                    .gap_5()
                    .pb_2()
                    .overflow_x_scroll()
                    .track_scroll(&scroll)
                    .children(cards);
                // The mouse wheel scrolls the page, not the row under the
                // pointer; rows move with shift+wheel, a trackpad or the arrows.
                row.style().restrict_scroll_to_axis = Some(true);
                row
            })
            .into_any_element()
    }

    /// Asks the shell for a library tab.
    fn open_tab(&mut self, screen: Screen, cx: &mut Context<Self>) {
        cx.emit(Event::TabOpened { screen });
    }

    fn empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.library.read(cx).is_loading() {
            let note = div()
                .flex()
                .flex_col()
                .items_center()
                .pt(px(160.0))
                .text_color(rgb(MUTED))
                .child("Loading your library…");
            return self.motion.waiting("library-loading", note);
        }
        let message = if !self.catalog.has_sources() {
            "Connect a Jellyfin server or add a folder with movies or TV shows."
        } else {
            "No videos found yet."
        };
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap_4()
            .pt(px(160.0))
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Your library is empty"),
            )
            .child(div().text_color(rgb(MUTED)).child(message))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(widgets::button(
                        "jellyfin-empty",
                        "Connect Jellyfin",
                        cx,
                        |_, _, cx| cx.emit(Event::ConnectAsked),
                    ))
                    .child(widgets::button(
                        "add-empty",
                        "Add Folder",
                        cx,
                        |this, _, cx| crate::shell::pick_folders(this.library.clone(), cx),
                    )),
            )
            .into_any_element()
    }
}
