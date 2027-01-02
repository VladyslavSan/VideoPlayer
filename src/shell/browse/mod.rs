//! The library's own pages: Home and each source's page, the Movies and TV
//! Shows grids, search results, a show's page and a movie's. `Pages` holds
//! what they show. The shell asks it for a page's elements, and changes
//! screen or plays a video when it says so (`Event`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Context, Entity, EventEmitter};

use super::cards::Cards;
use super::navigation::Screen;
use super::page_motion::Motion;
use super::playback::StartAt;
use super::releases::Releases;
use super::seasons::Seasons;
use super::{radarr, sonarr};
use crate::arr::downloads::Target;
use crate::jellyfin::Client;
use crate::library::{Catalog, Item, Library, Profile};
use crate::ui::menu;

mod card_menu;
mod details_page;
mod grid;
mod home;
mod item_cards;
mod search;
mod shelves;
mod show_page;

pub(super) use grid::{SIDEBAR_WIDTH, SORT_BAR_HEIGHT, columns};
pub(super) use home::Scope;
pub(super) use search::nothing_matches;
pub(super) use shelves::{Grid, Origin, Shelf, SourceEntry, sources};

use shelves::{ShowSummary, Sort};

/// Cached sorted/grouped views of the current `Catalog` snapshot. Invalidated
/// automatically whenever `Arc::ptr_eq(&self.catalog, catalog)` becomes false.
struct BrowseCache {
    catalog: Arc<Catalog>,
    movies: HashMap<(Grid, Sort), Arc<Vec<usize>>>,
    shows: HashMap<(Grid, Sort), Arc<Vec<ShowSummary>>>,
    home_continue: HashMap<Scope, Arc<Vec<usize>>>,
    sources: Option<Rc<Vec<SourceEntry>>>,
}

impl BrowseCache {
    fn new(catalog: Arc<Catalog>) -> Self {
        Self {
            catalog,
            movies: HashMap::new(),
            shows: HashMap::new(),
            home_continue: HashMap::new(),
            sources: None,
        }
    }
}

/// What the pages ask of the shell.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Event {
    /// Show a library tab (a row's "See all").
    TabOpened { screen: Screen },
    /// Show a show's page; `episode`: at this episode (its key), ringed.
    ShowOpened {
        name: String,
        episode: Option<String>,
    },
    /// Show a movie's page, by its key.
    DetailsOpened { key: String },
    /// Play an item, by its key.
    Played { key: String, start_at: StartAt },
    /// Show the Jellyfin sign-in form.
    ConnectAsked,
}

/// What the pages are made with: the shell's models, and what it shares
/// with every view that draws on its page.
pub(super) struct Shared {
    pub profile: Profile,
    pub library: Entity<Library>,
    pub shows: Entity<sonarr::Shows>,
    pub movies: Entity<radarr::Movies>,
    pub releases: Entity<Releases>,
    pub motion: Rc<Motion>,
    pub cards: Rc<Cards>,
}

/// The order each kind of grid is in (and its matches in a search).
struct Sorts {
    movies: Sort,
    shows: Sort,
}

/// The library's own pages.
pub(super) struct Pages {
    profile: Profile,
    library: Entity<Library>,
    /// What the library holds, as of its last change: what's drawn.
    catalog: Arc<Catalog>,
    /// Derived lists for `catalog`, kept across frames.
    cache: RefCell<BrowseCache>,
    /// What Sonarr says about shows, and what was asked of it for them.
    shows: Entity<sonarr::Shows>,
    /// Where movies are in Radarr.
    movies: Entity<radarr::Movies>,
    /// The movies' release lists.
    releases: Entity<Releases>,
    motion: Rc<Motion>,
    cards: Rc<Cards>,
    /// The seasons open on show pages, and their folding.
    seasons: Seasons,
    sorts: Sorts,
    /// What the servers know beyond the library, for show and movie pages.
    details: details_page::Fetched,
    /// A card's right-click menu, when open.
    card_menu: menu::Shown<card_menu::CardMenu>,
}

impl EventEmitter<Event> for Pages {}

impl Pages {
    pub(super) fn new(shared: Shared, cx: &mut Context<Self>) -> Self {
        let Shared {
            profile,
            library,
            shows,
            movies,
            releases,
            motion,
            cards,
        } = shared;
        let catalog = library.read(cx).catalog();
        cx.observe(&library, |this, library, cx| {
            this.catalog = library.read(cx).catalog();
            cx.notify();
        })
        .detach();
        cx.observe(&shows, |_, _, cx| cx.notify()).detach();
        cx.observe(&movies, |_, _, cx| cx.notify()).detach();
        cx.observe(&releases, |_, _, cx| cx.notify()).detach();
        let replacements = releases.read(cx).replacements().clone();
        cx.observe(&replacements, |_, _, cx| cx.notify()).detach();
        Self {
            profile,
            cache: RefCell::new(BrowseCache::new(catalog.clone())),
            catalog,
            library,
            shows,
            movies,
            releases,
            motion,
            cards,
            seasons: Seasons::new(),
            sorts: Sorts {
                movies: Sort::Title,
                shows: Sort::RecentlyWatched,
            },
            details: details_page::Fetched::default(),
            card_menu: menu::Shown::default(),
        }
    }

    fn items(&self) -> impl Iterator<Item = &Item> {
        self.catalog.items()
    }

    /// Returns the item at a flat index across `catalog.local()` then
    /// `catalog.remote()`.
    fn item_at(&self, index: usize) -> &Item {
        let local = self.catalog.local();
        if index < local.len() {
            &local[index]
        } else {
            &self.catalog.remote()[index - local.len()]
        }
    }

    /// Runs `f` with a `BrowseCache` matching `self.catalog`, clearing it
    /// first if the catalog snapshot changed.
    fn with_cache<R>(&self, f: impl FnOnce(&mut BrowseCache) -> R) -> R {
        let mut cache = self.cache.borrow_mut();
        if !Arc::ptr_eq(&cache.catalog, &self.catalog) {
            *cache = BrowseCache::new(self.catalog.clone());
        }
        f(&mut cache)
    }

    fn cached_movies(&self, grid: &Grid, sort: Sort) -> Arc<Vec<usize>> {
        self.with_cache(|cache| {
            let key = (grid.clone(), sort);
            if let Some(hit) = cache.movies.get(&key) {
                return hit.clone();
            }
            let mut movies: Vec<(usize, &Item)> = self
                .catalog
                .items()
                .enumerate()
                .filter(|(_, item)| grid.contains(item))
                .collect();
            let mut refs: Vec<&Item> = movies.iter().map(|(_, item)| *item).collect();
            // Sort indices using the same order as `shelves::sort_movies`.
            let mut by_key: HashMap<*const Item, usize> = movies
                .iter()
                .map(|(i, item)| (*item as *const Item, *i))
                .collect();
            shelves::sort_movies(&mut refs, sort);
            let ordered: Arc<Vec<usize>> = Arc::new(
                refs.into_iter()
                    .map(|item| by_key[&(item as *const Item)])
                    .collect(),
            );
            movies.clear();
            by_key.clear();
            cache.movies.insert(key, ordered.clone());
            ordered
        })
    }

    fn cached_shows(&self, grid: &Grid, sort: Sort) -> Arc<Vec<ShowSummary>> {
        self.with_cache(|cache| {
            let key = (grid.clone(), sort);
            if let Some(hit) = cache.shows.get(&key) {
                return hit.clone();
            }
            let mut shows =
                shelves::show_summaries(self.catalog.items().filter(|i| grid.contains(i)));
            shelves::sort_shows(&mut shows, sort);
            let ordered = Arc::new(shows);
            cache.shows.insert(key, ordered.clone());
            ordered
        })
    }

    fn cached_sources(&self) -> Rc<Vec<SourceEntry>> {
        self.with_cache(|cache| {
            if let Some(hit) = &cache.sources {
                return hit.clone();
            }
            let built = Rc::new(shelves::sources(&self.catalog));
            cache.sources = Some(built.clone());
            built
        })
    }

    fn client(&self, server: i64) -> Option<Client> {
        self.catalog.client(server, &self.profile.device_id)
    }

    /// Asks the shell to play an item.
    fn play(&mut self, key: &str, start_at: StartAt, cx: &mut Context<Self>) {
        cx.emit(Event::Played {
            key: key.to_string(),
            start_at,
        });
    }

    /// Opens a show's page (at the season, if one is meant) or a movie's.
    pub(super) fn open_target(&mut self, target: &Target, cx: &mut Context<Self>) {
        match target {
            Target::Show { name, season } => {
                self.open_show(name.clone(), cx);
                if let Some(season) = season {
                    self.seasons.open_too(name, *season as u16);
                }
            }
            Target::Movie { key } => self.open_details(key.clone(), cx),
            Target::Tracked { .. } => {}
        }
    }

    /// Marks items watched or unwatched, here and on their servers.
    fn mark_watched(&mut self, keys: &[String], watched: bool, cx: &mut Context<Self>) {
        self.library
            .update(cx, |library, cx| library.mark_watched(keys, watched, cx));
        // The cards change at once.
        self.catalog = self.library.read(cx).catalog();
        cx.notify();
    }
}
