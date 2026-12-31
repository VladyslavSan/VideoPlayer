//! `Shows` keeping watch: checking the watched seasons as often as chosen,
//! telling of news by notification, and starting, stopping and tuning
//! watches; a watch ends by itself once its season is downloaded.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui::{Context, EventEmitter};

use super::watch::{self, CheckEvery, Heard, News, SeasonWatch, Stage};
use super::{Answer, PreferredChange, SeasonKey, Shows, Unwatched};
use crate::arr::connections::Id;
use crate::arr::{self, Client, Kind};
use crate::motion::APPEAR;
use crate::notify;
use crate::shell::preferences::Preferences;

/// How long after starting the watched seasons are first looked at.
const FIRST_CHECK: Duration = Duration::from_secs(15);
/// How often they're looked at to see which are due a check.
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);

/// A notification about a watched season was clicked: show its show.
pub(in crate::shell) struct WatchOpened {
    pub show: String,
}

impl EventEmitter<WatchOpened> for Shows {}

impl Shows {
    /// Starts checking the watched seasons: soon, then as often as chosen.
    pub(in crate::shell) fn keep_watch(&mut self, cx: &mut Context<Self>) {
        let (clicks, mut clicked) = unbounded::<String>();
        self.clicks = Some(clicks);
        cx.spawn(async move |this, cx| {
            while let Some(show) = clicked.next().await {
                let opened = WatchOpened { show };
                if this.update(cx, |_, cx| cx.emit(opened)).is_err() {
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

    /// Checks the watched seasons that are due.
    fn check_watches(&mut self, cx: &mut Context<Self>) {
        let (now, every) = (crate::library::now(), self.check_every());
        let due = self
            .state
            .watches
            .iter()
            .filter(|w| w.check_due(now, every));
        for watch in due.cloned().collect::<Vec<_>>() {
            self.check_watch(watch, cx);
        }
        self.load_watch_indexers(cx);
    }

    /// Asks Sonarr whether the season is over and, if it is and they're
    /// due, searches its indexers for packs.
    fn check_watch(&mut self, watch: SeasonWatch, cx: &mut Context<Self>) {
        let sonarr = Id {
            server: watch.server,
            kind: Kind::Sonarr,
        };
        let Some(client) = self.connections.read(cx).apps().client(sonarr) else {
            return;
        };
        let key = watch.key();
        if !self.checking.insert(key.clone()) {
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
                    Ok(news) => this.hear(&key, news, cx),
                    Err(e) => {
                        let (show, season) = (&key.show, key.season);
                        eprintln!("[sonarr] watching {show} season {season}: {e:#}");
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Takes in what a check found, telling of it if there's news.
    fn hear(&mut self, key: &SeasonKey, news: News, cx: &mut Context<Self>) {
        let now = crate::library::now();
        let watches = &mut self.state_mut().watches;
        // Stopped meanwhile: nothing to tell.
        let Some(watch) = watches.iter_mut().find(|w| w.key() == *key) else {
            return;
        };
        if news.downloaded {
            let notice = watch.done_notice();
            self.tell(&notice, key);
            self.end_watch(key.clone(), cx);
            return;
        }
        let notice = watch.hear(news, now);
        self.save_watches();
        if let Some(notice) = notice {
            self.tell(&notice, key);
        }
        cx.notify();
    }

    /// Shows a notification about a season; a click on it opens its show.
    fn tell(&self, notice: &notify::Notice, key: &SeasonKey) {
        let (clicks, show) = (self.clicks.clone(), key.show.clone());
        notify::show(notice, move || {
            if let Some(clicks) = &clicks {
                clicks.unbounded_send(show.clone()).ok();
            }
        });
    }

    fn check_every(&self) -> CheckEvery {
        Preferences::of(&self.db).watch_checks()
    }

    fn save_watches(&self) {
        Preferences::of(&self.db).set_season_watches(&self.state.watches);
    }

    /// Watches a season until it's complete, preferring the indexers
    /// starred in release lists.
    pub(in crate::shell) fn watch_season(
        &mut self,
        show: String,
        season: u32,
        cx: &mut Context<Self>,
    ) {
        let Some((server, _)) = self.state.series(&show) else {
            return;
        };
        let Some(Answer::Ready(found)) = self.state.answers.get(&show) else {
            return;
        };
        let watch = SeasonWatch {
            show,
            title: found.title.clone(),
            server,
            series: found.series,
            season,
            preferred: Preferences::of(&self.db).release_choices().starred,
            heard: Heard {
                last_airs: found.last_airs.get(&season).copied(),
                ..Heard::default()
            },
            told: None,
            checked: None,
        };
        let state = self.state_mut();
        let key = watch.key();
        if !insert_unique_watch(&mut state.watches, watch.clone()) {
            return;
        }
        state.unwatched.remove(&key);
        self.save_watches();
        self.load_indexers(server, cx);
        self.check_watch(watch, cx);
        cx.notify();
    }

    /// Stops watching a season; what showed of the watch fades out.
    pub(in crate::shell) fn stop_watching(
        &mut self,
        show: String,
        season: u32,
        cx: &mut Context<Self>,
    ) {
        self.end_watch(SeasonKey { show, season }, cx);
    }

    /// Ends a season's watch; what showed of it fades out, then folds.
    fn end_watch(&mut self, key: SeasonKey, cx: &mut Context<Self>) {
        let state = self.state_mut();
        let Some(index) = state.watches.iter().position(|w| w.key() == key) else {
            return;
        };
        let watch = state.watches.remove(index);
        let at = Instant::now();
        state.unwatched.insert(key.clone(), Unwatched { at, watch });
        state.kept.insert(key.clone());
        self.save_watches();
        cx.notify();
        // Faded out, then folded away.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(APPEAR.time()).await;
            this.update(cx, |_, cx| cx.notify()).ok();
            cx.background_executor().timer(APPEAR.time()).await;
            this.update(cx, |this, cx| {
                let faded = this.state.unwatched.get(&key).is_some_and(|u| u.at == at);
                if faded {
                    this.state_mut().unwatched.remove(&key);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Prefers an indexer's packs for a watched season, or no longer.
    pub(super) fn toggle_preferred(
        &mut self,
        key: SeasonKey,
        indexer: String,
        cx: &mut Context<Self>,
    ) {
        let change = self.next_change();
        let state = self.state_mut();
        let Some(watch) = state.watches.iter_mut().find(|w| w.key() == key) else {
            return;
        };
        let was = !watch.preferred.insert(indexer.clone());
        if was {
            watch.preferred.remove(&indexer);
        }
        // Preferring an indexer the season is already out on isn't news.
        if watch.stage() == Stage::Wanted {
            watch.told.get_or_insert(crate::library::now());
        }
        state
            .preferred_changes
            .retain(|c| c.at.elapsed() < APPEAR.time());
        state.preferred_changes.push(PreferredChange {
            at: Instant::now(),
            change,
            key,
            indexer,
            was,
        });
        self.save_watches();
        cx.notify();
    }

    /// Asks a server's Sonarr which indexers it searches, once.
    pub(super) fn load_indexers(&mut self, server: i64, cx: &mut Context<Self>) {
        if self.state.indexers.contains_key(&server) {
            return;
        }
        let sonarr = Id {
            server,
            kind: Kind::Sonarr,
        };
        let Some(client) = self.connections.read(cx).apps().client(sonarr) else {
            return;
        };
        self.state_mut().indexers.insert(server, Vec::new());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.indexers() })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(names) => {
                    this.state_mut().indexers.insert(server, names);
                    cx.notify();
                }
                Err(e) => {
                    this.state_mut().indexers.remove(&server);
                    eprintln!("[sonarr] listing indexers: {e:#}");
                }
            })
            .ok();
        })
        .detach();
    }

    /// Lists the indexers of the watched seasons' servers.
    fn load_watch_indexers(&mut self, cx: &mut Context<Self>) {
        let servers: HashSet<i64> = self.state.watches.iter().map(|w| w.server).collect();
        for server in servers {
            self.load_indexers(server, cx);
        }
    }
}

fn insert_unique_watch(watches: &mut Vec<SeasonWatch>, watch: SeasonWatch) -> bool {
    let key = watch.key();
    if watches.iter().any(|w| w.key() == key) {
        return false;
    }
    watches.push(watch);
    true
}

/// What Sonarr says of a watched season now: whether it's over and, once
/// it is, the indexers with a pack.
fn look(client: &Client, watch: &SeasonWatch) -> anyhow::Result<News> {
    let now = crate::library::now();
    let episodes = client.episodes(watch.series)?;
    let end = arr::season_end(&episodes, watch.season, now);
    let finished = end.finished;
    let season: Vec<_> = episodes
        .iter()
        .filter(|e| e.season_number == watch.season)
        .collect();
    let all_files = !season.is_empty() && season.iter().all(|e| e.has_file);
    let downloaded = finished.or(watch.heard.finished).is_some() && all_files;
    let mut as_now = watch.clone();
    as_now.heard.finished = as_now.heard.finished.or(finished);
    let packs = if as_now.needs_search() && !downloaded {
        let releases = client.season_releases(watch.series, watch.season)?;
        Some(watch::pack_indexers(&releases))
    } else {
        None
    };
    Ok(News {
        downloaded,
        last_airs: end.last_airs,
        finished,
        packs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_watch(show: &str, season: u32) -> SeasonWatch {
        SeasonWatch {
            show: show.into(),
            title: show.into(),
            server: 1,
            series: 10,
            season,
            preferred: std::collections::BTreeSet::new(),
            heard: Heard::default(),
            told: None,
            checked: None,
        }
    }

    #[test]
    fn duplicate_season_watch_is_ignored() {
        let mut watches = Vec::new();
        assert!(insert_unique_watch(&mut watches, sample_watch("Dark", 1)));
        assert!(!insert_unique_watch(&mut watches, sample_watch("Dark", 1)));
        assert!(insert_unique_watch(&mut watches, sample_watch("Dark", 2)));
        assert_eq!(watches.len(), 2);
    }
}
