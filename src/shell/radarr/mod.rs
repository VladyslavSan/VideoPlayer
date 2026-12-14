//! Movies watched in Radarr until they're out: checked as often as chosen,
//! news told by notification, and watches started, stopped and tuned; a
//! watch ends by itself once its movie is downloaded. `Movies` asks Radarr
//! and keeps the watches; the pages draw them (`drawing`).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{App, Context, Entity, EventEmitter};

use super::preferences::Preferences;
use crate::arr::connections::{Connections, Id};
use crate::arr::{Client, Kind};
use crate::library::Db;
use crate::motion::APPEAR;
use crate::notify;

pub(super) mod choosing;
pub(super) mod drawing;
mod watch;

pub(super) use watch::MovieWatch;
use watch::{News, Stage};

/// How long after starting the watched movies are first looked at.
const FIRST_CHECK: Duration = Duration::from_secs(20);
/// How often they're looked at to see which are due a check.
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);

/// A movie in a server's Radarr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct MovieKey {
    pub server: i64,
    /// Its Radarr id.
    pub movie: i64,
}

/// Where a library movie is in its server's Radarr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Found {
    Asking,
    /// Radarr doesn't have it.
    Absent,
    /// Its Radarr id, and whether Radarr has its file.
    Ready {
        movie: i64,
        file: bool,
    },
}

/// A notification about a watched movie was clicked: show its page.
pub(super) struct WatchOpened {
    pub key: MovieKey,
}

/// A watch just stopped, fading out.
#[derive(Clone)]
struct Unwatched {
    at: Instant,
    watch: MovieWatch,
}

/// An indexer just preferred for a watch, or no longer.
#[derive(Clone)]
struct PreferredChange {
    at: Instant,
    change: u64,
    key: MovieKey,
    indexer: String,
    was: bool,
}

impl MovieWatch {
    fn key(&self) -> MovieKey {
        MovieKey {
            server: self.server,
            movie: self.movie,
        }
    }
}

/// The movies watched until they're out.
pub(super) struct Movies {
    connections: Entity<Connections>,
    /// Where the watches are saved.
    db: Rc<Db>,
    watches: Vec<MovieWatch>,
    /// Watches just stopped, while they fade out.
    unwatched: HashMap<MovieKey, Unwatched>,
    /// Each server's Radarr indexers, by name, once asked for.
    indexers: HashMap<i64, Vec<String>>,
    /// Indexers just preferred or not, while their chips fade.
    preferred_changes: Vec<PreferredChange>,
    /// Counts preference changes, to key their fades.
    changes: u64,
    /// The watched movies being checked.
    checking: HashSet<MovieKey>,
    /// Where a click on a watch's notification goes.
    clicks: Option<UnboundedSender<MovieKey>>,
    /// Where library movies are in Radarr, by server and TMDB id.
    found: HashMap<(i64, String), Found>,
}

impl EventEmitter<WatchOpened> for Movies {}

impl Movies {
    pub(super) fn new(connections: Entity<Connections>, db: Rc<Db>) -> Self {
        let watches = Preferences::of(&db).movie_watches();
        Self {
            connections,
            db,
            watches,
            unwatched: HashMap::new(),
            indexers: HashMap::new(),
            preferred_changes: Vec::new(),
            changes: 0,
            checking: HashSet::new(),
            clicks: None,
            found: HashMap::new(),
        }
    }

    /// The server's Radarr, if it has one.
    pub(super) fn radarr(&self, server: i64, cx: &App) -> Option<Client> {
        let radarr = Id {
            server,
            kind: Kind::Radarr,
        };
        self.connections.read(cx).apps().client(radarr)
    }

    /// Where a library movie is in Radarr, once asked.
    pub(super) fn found(&self, server: i64, tmdb: &str) -> Option<Found> {
        self.found.get(&(server, tmdb.to_string())).copied()
    }

    /// Asks the server's Radarr (again) for the movie with this TMDB id;
    /// what was known stays meanwhile.
    pub(super) fn find(&mut self, server: i64, tmdb: String, cx: &mut Context<Self>) {
        let Some(client) = self.radarr(server, cx) else {
            return;
        };
        let key = (server, tmdb);
        if self.found.get(&key) == Some(&Found::Asking) {
            return;
        }
        self.found.entry(key.clone()).or_insert(Found::Asking);
        cx.spawn(async move |this, cx| {
            let tmdb = key.1.clone();
            let result = cx
                .background_executor()
                .spawn(async move { client.movie_by_tmdb(&tmdb) })
                .await;
            this.update(cx, |this, cx| {
                let found = match result {
                    Ok(Some((movie, file))) => Found::Ready { movie, file },
                    Ok(None) => Found::Absent,
                    Err(e) => {
                        eprintln!("[radarr] finding TMDB {}: {e:#}", key.1);
                        Found::Absent
                    }
                };
                this.found.insert(key, found);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Starts checking the watched movies: soon, then as often as chosen.
    pub(super) fn keep_watch(&mut self, cx: &mut Context<Self>) {
        let (clicks, mut clicked) = unbounded::<MovieKey>();
        self.clicks = Some(clicks);
        cx.spawn(async move |this, cx| {
            while let Some(key) = clicked.next().await {
                if this
                    .update(cx, |_, cx| cx.emit(WatchOpened { key }))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_CHECK).await;
            while this.update(cx, |this, cx| this.check_watches(cx)).is_ok() {
                cx.background_executor().timer(LOOK_EVERY).await;
            }
        })
        .detach();
    }

    /// The movie's watch, if it's watched.
    pub(super) fn watch(&self, key: MovieKey) -> Option<&MovieWatch> {
        self.watches.iter().find(|w| w.key() == key)
    }

    /// The movie's watch, or the one just stopped while it fades (and
    /// when it was stopped).
    pub(super) fn shown_watch(&self, key: MovieKey) -> Option<(&MovieWatch, Option<Instant>)> {
        if let Some(watch) = self.watch(key) {
            return Some((watch, None));
        }
        let unwatched = self.unwatched.get(&key)?;
        Some((&unwatched.watch, Some(unwatched.at)))
    }

    /// Every watch, and those just stopped (with when), by title.
    pub(super) fn shown_watches(&self) -> Vec<(MovieWatch, Option<Instant>)> {
        let watches = self.watches.iter().map(|w| (w.clone(), None));
        let unwatched = self.unwatched.values();
        let unwatched = unwatched.map(|u| (u.watch.clone(), Some(u.at)));
        let mut shown: Vec<_> = watches.chain(unwatched).collect();
        shown.sort_by(|(a, _), (b, _)| a.title.cmp(&b.title).then(a.movie.cmp(&b.movie)));
        shown
    }

    /// When the last watch was stopped, if every one has been and they're
    /// still fading out.
    pub(super) fn all_unwatched_at(&self) -> Option<Instant> {
        if !self.watches.is_empty() {
            return None;
        }
        self.unwatched.values().map(|u| u.at).max()
    }

    /// Checks the watched movies that are due.
    fn check_watches(&mut self, cx: &mut Context<Self>) {
        let (now, every) = (
            crate::library::now(),
            Preferences::of(&self.db).watch_checks(),
        );
        let due = self.watches.iter().filter(|w| w.check_due(now, every));
        for watch in due.cloned().collect::<Vec<_>>() {
            self.check_watch(watch, cx);
        }
        let servers: HashSet<i64> = self.watches.iter().map(|w| w.server).collect();
        for server in servers {
            self.load_indexers(server, cx);
        }
    }

    /// Asks Radarr whether the movie is out and, if it is (or it's in
    /// cinemas), searches its indexers for releases.
    fn check_watch(&mut self, watch: MovieWatch, cx: &mut Context<Self>) {
        let Some(client) = self.radarr(watch.server, cx) else {
            return;
        };
        let key = watch.key();
        if !self.checking.insert(key) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { look(&client, &watch) })
                .await;
            this.update(cx, |this, cx| {
                this.checking.remove(&key);
                match result {
                    Ok(news) => this.hear(key, news, cx),
                    Err(e) => eprintln!("[radarr] watching movie {}: {e:#}", key.movie),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Takes in what a check found, telling of it if there's news.
    fn hear(&mut self, key: MovieKey, news: News, cx: &mut Context<Self>) {
        let now = crate::library::now();
        // Stopped meanwhile: nothing to tell.
        let Some(watch) = self.watches.iter_mut().find(|w| w.key() == key) else {
            return;
        };
        if news.downloaded {
            let notice = watch.done_notice();
            self.tell(&notice, key);
            self.stop_watching(key, cx);
            return;
        }
        let notice = watch.hear(news, now);
        self.save();
        if let Some(notice) = notice {
            self.tell(&notice, key);
        }
        cx.notify();
    }

    /// Shows a notification about a movie; a click on it opens its page.
    fn tell(&self, notice: &notify::Notice, key: MovieKey) {
        let clicks = self.clicks.clone();
        notify::show(notice, move || {
            if let Some(clicks) = &clicks {
                clicks.unbounded_send(key).ok();
            }
        });
    }

    fn save(&self) {
        Preferences::of(&self.db).set_movie_watches(&self.watches);
    }

    /// Watches a movie until it's out, preferring the indexers starred in
    /// release lists.
    pub(super) fn watch_movie(&mut self, key: MovieKey, title: String, cx: &mut Context<Self>) {
        if self.watch(key).is_some() {
            return;
        }
        let watch = MovieWatch {
            title,
            server: key.server,
            movie: key.movie,
            preferred: Preferences::of(&self.db).release_choices().starred,
            heard: watch::Heard::default(),
            told: None,
            checked: None,
        };
        self.unwatched.remove(&key);
        self.watches.push(watch.clone());
        self.save();
        self.load_indexers(key.server, cx);
        self.check_watch(watch, cx);
        cx.notify();
    }

    /// Stops watching a movie; what showed of the watch fades out, then
    /// folds.
    pub(super) fn stop_watching(&mut self, key: MovieKey, cx: &mut Context<Self>) {
        let Some(index) = self.watches.iter().position(|w| w.key() == key) else {
            return;
        };
        let watch = self.watches.remove(index);
        let at = Instant::now();
        self.unwatched.insert(key, Unwatched { at, watch });
        self.save();
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(APPEAR.time()).await;
            this.update(cx, |_, cx| cx.notify()).ok();
            cx.background_executor().timer(APPEAR.time()).await;
            this.update(cx, |this, cx| {
                if this.unwatched.get(&key).is_some_and(|u| u.at == at) {
                    this.unwatched.remove(&key);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Prefers an indexer's releases for a watched movie, or no longer.
    pub(super) fn toggle_preferred(
        &mut self,
        key: MovieKey,
        indexer: String,
        cx: &mut Context<Self>,
    ) {
        self.changes += 1;
        let change = self.changes;
        let Some(watch) = self.watches.iter_mut().find(|w| w.key() == key) else {
            return;
        };
        let was = !watch.preferred.insert(indexer.clone());
        if was {
            watch.preferred.remove(&indexer);
        }
        // Preferring an indexer the movie is already out on isn't news.
        if watch.stage() == Stage::Wanted {
            watch.told.get_or_insert(crate::library::now());
        }
        self.preferred_changes
            .retain(|c| c.at.elapsed() < APPEAR.time());
        self.preferred_changes.push(PreferredChange {
            at: Instant::now(),
            change,
            key,
            indexer,
            was,
        });
        self.save();
        cx.notify();
    }

    /// Asks a server's Radarr which indexers it searches, once.
    pub(super) fn load_indexers(&mut self, server: i64, cx: &mut Context<Self>) {
        if self.indexers.contains_key(&server) {
            return;
        }
        let Some(client) = self.radarr(server, cx) else {
            return;
        };
        self.indexers.insert(server, Vec::new());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.indexers() })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(names) => {
                    this.indexers.insert(server, names);
                    cx.notify();
                }
                Err(e) => {
                    this.indexers.remove(&server);
                    eprintln!("[radarr] listing indexers: {e:#}");
                }
            })
            .ok();
        })
        .detach();
    }
}

/// What Radarr says of a watched movie now: whether it's out and, once it
/// is (or it's in cinemas), the indexers with a release made for home.
fn look(client: &Client, watch: &MovieWatch) -> anyhow::Result<News> {
    let now = crate::library::now();
    let state = client.movie_state(watch.movie)?;
    // Out on its date, if that's passed; Radarr may count it out sooner.
    let out = state
        .released
        .then(|| state.home_release.filter(|at| *at <= now).unwrap_or(now));
    let mut as_now = watch.clone();
    as_now.heard.in_cinemas = state.in_cinemas.or(as_now.heard.in_cinemas);
    as_now.heard.out = as_now.heard.out.or(out);
    let releases = if !state.file && as_now.needs_search(now) {
        let releases = client.movie_releases(watch.movie)?;
        Some(watch::release_indexers(&releases))
    } else {
        None
    };
    Ok(News {
        downloaded: state.file,
        in_cinemas: state.in_cinemas,
        home_release: state.home_release,
        out,
        releases,
    })
}
