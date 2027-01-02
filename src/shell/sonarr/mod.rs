//! What Sonarr says about shows: the seasons a show is missing, a Download
//! for each, their download progress, the next air date, and the seasons
//! watched until complete. For shows on Jellyfin servers with Sonarr, and
//! shows Sonarr keeps that Jellyfin lacks. `Shows` asks Sonarr and keeps
//! the answers; a page draws them from a `Drawing`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use gpui::{Context, Entity, SharedString};

use super::episode_list::EpisodeLine;
use super::preferences::Preferences;
use super::releases::{ListKey, Releases, Sent, Source};
use crate::arr::connections::{Connections, Id};
use crate::arr::{self, Client, Kind, SeasonSummary};
use crate::library::Db;

mod drawing;
mod status;
mod watch;
mod watch_drawing;
mod watching;

pub(super) use drawing::Drawing;
use status::Request;
pub(super) use watch::{CheckEvery, SeasonWatch, indexer_names};
pub(super) use watching::WatchOpened;

/// How often an open show page asks again while something downloads.
const POLL: Duration = Duration::from_secs(10);

/// What Sonarr answered about a show.
#[derive(Clone)]
enum Answer {
    Loading,
    /// Sonarr doesn't have the show.
    Absent,
    Failed(SharedString),
    Ready(SonarrShow),
}

/// A show as Sonarr has it.
#[derive(Clone)]
struct SonarrShow {
    series: i64,
    title: String,
    seasons: Vec<SeasonSummary>,
    /// When each season's last episode airs or aired, if dated.
    last_airs: BTreeMap<u32, i64>,
    next: Option<NextEpisode>,
    /// Every episode, by season.
    episodes: BTreeMap<u32, Vec<EpisodeLine>>,
}

/// The next episode to air.
#[derive(Clone)]
struct NextEpisode {
    /// "S12E3 · Title".
    label: String,
    /// When it airs, in Unix seconds.
    airs: i64,
}

/// Where a library show is in Sonarr: its server's Sonarr, by TVDB id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    pub server: i64,
    pub tvdb: String,
}

/// How a show is found in its server's Sonarr.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SeriesRef {
    Tvdb(String),
    Id(i64),
}

/// A season of a show, by the show's name here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SeasonKey {
    show: String,
    season: u32,
}

/// Starts the names of shows from Sonarr's list (not in Jellyfin), which
/// key the same maps as shows in the library; no show's name has it.
const TRACKED: &str = "\u{1}sonarr:";

/// The name a show from Sonarr's list goes by here.
pub(super) fn tracked_show(server: i64, id: i64) -> String {
    format!("{TRACKED}{server}:{id}")
}

/// The server and Sonarr id in a name from [`tracked_show`].
pub(super) fn parse_tracked_show(show: &str) -> Option<(i64, i64)> {
    let (server, id) = show.strip_prefix(TRACKED)?.split_once(':')?;
    Some((server.parse().ok()?, id.parse().ok()?))
}

/// Everything known about the shows, as a page draws it.
#[derive(Clone, Default)]
struct State {
    answers: HashMap<String, Answer>,
    /// Where each library show asked about is in Sonarr.
    places: HashMap<String, Place>,
    /// The Download buttons pressed.
    requests: HashMap<SeasonKey, Request>,
    /// The seasons watched until complete.
    watches: Vec<SeasonWatch>,
    /// Watches just stopped, while they fade out.
    unwatched: HashMap<SeasonKey, Unwatched>,
    /// Each server's Sonarr indexers, by name, once asked for.
    indexers: HashMap<i64, Vec<String>>,
    /// Indexers just preferred or not, while their chips fade.
    preferred_changes: Vec<PreferredChange>,
    /// Seasons whose watch was stopped here; their rows stay until reopened.
    kept: HashSet<SeasonKey>,
}

/// A watch just stopped, fading out.
#[derive(Clone)]
struct Unwatched {
    at: Instant,
    watch: SeasonWatch,
}

/// An indexer just preferred for a watch, or no longer.
#[derive(Clone)]
struct PreferredChange {
    at: Instant,
    change: u64,
    key: SeasonKey,
    indexer: String,
    was: bool,
}

impl SeasonWatch {
    fn key(&self) -> SeasonKey {
        SeasonKey {
            show: self.show.clone(),
            season: self.season,
        }
    }
}

impl State {
    /// The server whose Sonarr has (or would have) the show, and how the
    /// show is found there.
    fn series(&self, show: &str) -> Option<(i64, SeriesRef)> {
        if let Some((server, id)) = parse_tracked_show(show) {
            return Some((server, SeriesRef::Id(id)));
        }
        let place = self.places.get(show)?;
        Some((place.server, SeriesRef::Tvdb(place.tvdb.clone())))
    }

    /// The season's watch, if it's watched.
    fn watch(&self, key: &SeasonKey) -> Option<&SeasonWatch> {
        self.watches.iter().find(|w| w.key() == *key)
    }

    /// The requests made on a show's seasons.
    fn requests_on<'a>(&'a self, show: &'a str) -> impl Iterator<Item = &'a Request> {
        let requests = self.requests.iter();
        requests
            .filter(move |(key, _)| key.show == show)
            .map(|(_, request)| request)
    }
}

/// What Sonarr says about shows, and what was asked of it here.
pub(super) struct Shows {
    connections: Entity<Connections>,
    /// Where the watches are saved.
    db: Rc<Db>,
    /// The seasons' release lists.
    releases: Entity<Releases>,
    /// Shared with the page being drawn; copied only if changed meanwhile.
    state: Rc<State>,
    /// The shows being asked about.
    asking: HashSet<String>,
    /// The show whose page is open, while no video plays: it's asked
    /// about again as long as something downloads.
    open: Option<String>,
    /// Counts preference changes, to key their fades.
    changes: u64,
    /// The watched seasons being checked.
    checking: HashSet<SeasonKey>,
    /// Where a click on a watch's notification goes: its show's name.
    clicks: Option<UnboundedSender<String>>,
}

impl Shows {
    pub(super) fn new(
        connections: Entity<Connections>,
        db: Rc<Db>,
        releases: Entity<Releases>,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = State {
            watches: Preferences::of(&db).season_watches(),
            ..State::default()
        };
        cx.subscribe(&releases, |this, _, sent: &Sent, cx| {
            this.release_sent(sent, cx)
        })
        .detach();
        Self {
            connections,
            db,
            releases,
            state: Rc::new(state),
            asking: HashSet::new(),
            open: None,
            changes: 0,
            checking: HashSet::new(),
            clicks: None,
        }
    }

    /// A new number for something opened or changed, to key its fade.
    fn next_change(&mut self) -> u64 {
        self.changes += 1;
        self.changes
    }

    fn state_mut(&mut self) -> &mut State {
        Rc::make_mut(&mut self.state)
    }

    /// Says which show's page is open, if one is and no video plays.
    pub(super) fn set_open(&mut self, show: Option<String>) {
        self.open = show;
    }

    /// Asks Sonarr about a library show (again), `place` being where it is
    /// there. See [`Self::ask`].
    pub(super) fn load(&mut self, show: String, place: Place, cx: &mut Context<Self>) {
        let state = self.state_mut();
        state.places.insert(show.clone(), place);
        state.kept.retain(|key| key.show != show);
        self.ask(show, cx);
    }

    /// Asks Sonarr about a show from its own list (again).
    pub(super) fn load_tracked(&mut self, server: i64, id: i64, cx: &mut Context<Self>) {
        let show = tracked_show(server, id);
        self.state_mut().kept.retain(|key| key.show != show);
        self.ask(show, cx);
    }

    /// The Sonarr for a show's server, and how to find the show there.
    fn sonarr_for(&self, show: &str, cx: &Context<Self>) -> Option<(Client, SeriesRef)> {
        let (server, series) = self.state.series(show)?;
        let sonarr = Id {
            server,
            kind: Kind::Sonarr,
        };
        Some((self.connections.read(cx).apps().client(sonarr)?, series))
    }

    /// Asks Sonarr about the show, if it has Sonarr. Keeps asking every
    /// few seconds while its page is open and something downloads.
    fn ask(&mut self, show: String, cx: &mut Context<Self>) {
        let Some((client, series)) = self.sonarr_for(&show, cx) else {
            return;
        };
        if !self.asking.insert(show.clone()) {
            return;
        }
        let answers = &mut self.state_mut().answers;
        answers.entry(show.clone()).or_insert(Answer::Loading);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { fetch(&client, series) })
                .await;
            this.update(cx, |this, cx| {
                this.asking.remove(&show);
                let answer = match result {
                    Ok(Some(found)) => Answer::Ready(found),
                    Ok(None) => Answer::Absent,
                    Err(e) => {
                        eprintln!("[sonarr] {show}: {e:#}");
                        Answer::Failed(format!("Couldn't ask Sonarr: {e:#}").into())
                    }
                };
                let busy = match &answer {
                    Answer::Ready(found) => {
                        let requests = this.state.requests_on(&show);
                        status::is_busy(&found.seasons, requests, Instant::now())
                    }
                    _ => false,
                };
                this.state_mut().answers.insert(show.clone(), answer);
                // A watched season's page lists the indexers to wait for.
                let watched = this.state.watches.iter().find(|w| w.show == show);
                if let Some(server) = watched.map(|w| w.server) {
                    this.load_indexers(server, cx);
                }
                cx.notify();
                if busy {
                    this.ask_again_soon(show, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Asks about the show once more in a few seconds, if its page is
    /// still the one open then.
    fn ask_again_soon(&mut self, show: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POLL).await;
            this.update(cx, |this, cx| {
                if this.open.as_deref() == Some(show.as_str()) {
                    this.ask(show, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the season's release list (searching the indexers), or
    /// closes it.
    fn season_source(&self, show: &str, season: u32, cx: &Context<Self>) -> Option<Source> {
        let (client, _) = self.sonarr_for(show, cx)?;
        let (server, _) = self.state.series(show)?;
        let Answer::Ready(found) = self.state.answers.get(show)? else {
            return None;
        };
        let downloaded = found.seasons.iter().find(|s| s.number == season);
        Some(Source {
            client,
            server,
            target: arr::Target::Season {
                series: found.series,
                season,
            },
            title: format!("{} · Season {season}", found.title),
            replaces: downloaded.is_some_and(|s| s.downloaded > 0),
        })
    }

    pub(super) fn toggle_releases(&mut self, show: String, season: u32, cx: &mut Context<Self>) {
        let Some(source) = self.season_source(&show, season, cx) else {
            return;
        };
        let key = ListKey::Season { show, season };
        self.releases
            .update(cx, |releases, cx| releases.toggle(key, source, cx));
    }

    pub(super) fn toggle_versions(&mut self, show: String, season: u32, cx: &mut Context<Self>) {
        let Some(source) = self.season_source(&show, season, cx) else {
            return;
        };
        let key = ListKey::Season { show, season };
        self.releases
            .update(cx, |releases, cx| releases.toggle_versions(key, source, cx));
    }

    /// A release picked from a season's list was sent: its download is
    /// followed from Sonarr's queue.
    fn release_sent(&mut self, sent: &Sent, cx: &mut Context<Self>) {
        let ListKey::Season { show, season } = &sent.key else {
            return;
        };
        if !sent.switched {
            let key = SeasonKey {
                show: show.clone(),
                season: *season,
            };
            let grabbed = Request::Grabbed(Instant::now());
            self.state_mut().requests.insert(key, grabbed);
        }
        self.ask(show.clone(), cx);
        cx.notify();
    }

    /// Asks Sonarr to search for a season's episodes.
    pub(super) fn download_season(&mut self, show: String, season: u32, cx: &mut Context<Self>) {
        let Some((client, _)) = self.sonarr_for(&show, cx) else {
            return;
        };
        let Some(Answer::Ready(found)) = self.state.answers.get(&show) else {
            return;
        };
        let series = found.series;
        let episodes = found
            .seasons
            .iter()
            .find(|s| s.number == season)
            .map(|s| s.episode_ids.clone())
            .unwrap_or_default();
        let key = SeasonKey { show, season };
        self.state_mut()
            .requests
            .insert(key.clone(), Request::Sending);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.download_season(series, season, &episodes) })
                .await;
            this.update(cx, |this, cx| {
                let show = key.show.clone();
                let request = match result {
                    Ok(()) => {
                        eprintln!("[sonarr] {show}: searching for season {season}");
                        Request::Sent(Instant::now())
                    }
                    Err(e) => {
                        eprintln!("[sonarr] {show} season {season}: {e:#}");
                        Request::Failed(format!("Sonarr said no: {e:#}").into())
                    }
                };
                this.state_mut().requests.insert(key, request);
                cx.notify();
                // Picks up the monitoring and, soon, the downloads.
                this.ask(show, cx);
            })
            .ok();
        })
        .detach();
    }
}

/// Asks Sonarr for the show, its episodes and its queue. None: Sonarr
/// doesn't have it.
fn fetch(client: &Client, series: SeriesRef) -> anyhow::Result<Option<SonarrShow>> {
    let series = match series {
        SeriesRef::Tvdb(tvdb) => match client.series_by_tvdb(&tvdb)? {
            Some(series) => series,
            None => return Ok(None),
        },
        SeriesRef::Id(id) => client.series(id)?,
    };
    let episodes = client.episodes(series.id)?;
    let queue = client.queue(series.id)?;
    let now = crate::library::now();
    let seasons = arr::summarize(&series, &episodes, &queue, now);
    let last_airs = seasons
        .iter()
        .filter_map(|s| {
            Some((
                s.number,
                arr::season_end(&episodes, s.number, now).last_airs?,
            ))
        })
        .collect();
    let next = arr::next_airing(&episodes, now).map(|(e, at)| {
        let label = format!("S{}E{}", e.season_number, e.episode_number);
        let label = match e.title.as_deref().filter(|t| !t.is_empty()) {
            Some(title) => format!("{label} · {title}"),
            None => label,
        };
        NextEpisode { label, airs: at }
    });
    let mut by_season: BTreeMap<u32, Vec<_>> = BTreeMap::new();
    for e in &episodes {
        by_season
            .entry(e.season_number)
            .or_default()
            .push(EpisodeLine::from_sonarr(e));
    }
    for list in by_season.values_mut() {
        list.sort_by_key(|e| e.number);
    }
    Ok(Some(SonarrShow {
        series: series.id,
        title: series.title,
        seasons,
        last_airs,
        next,
        episodes: by_season,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tracked_show_s_name_holds_its_server_and_sonarr_id() {
        let name = tracked_show(3, 115);
        assert_eq!(parse_tracked_show(&name), Some((3, 115)));
        assert_eq!(parse_tracked_show("Dark"), None);
        assert_eq!(parse_tracked_show("\u{1}sonarr:3"), None);
    }

    #[test]
    fn a_tracked_show_is_found_by_id_and_a_library_show_by_its_place() {
        let mut state = State::default();
        assert_eq!(
            state.series(&tracked_show(3, 115)),
            Some((3, SeriesRef::Id(115)))
        );
        // A library show isn't in Sonarr until its TVDB id is known.
        assert_eq!(state.series("Dark"), None);
        let place = Place {
            server: 2,
            tvdb: "334824".into(),
        };
        state.places.insert("Dark".into(), place);
        assert_eq!(
            state.series("Dark"),
            Some((2, SeriesRef::Tvdb("334824".into())))
        );
    }

    #[test]
    fn requests_are_told_apart_by_show() {
        let mut state = State::default();
        let key = |show: &str, season| SeasonKey {
            show: show.into(),
            season,
        };
        state.requests.insert(key("Dark", 1), Request::Sending);
        state.requests.insert(key("Dark", 2), Request::Sending);
        state.requests.insert(key("Another", 1), Request::Sending);
        assert_eq!(state.requests_on("Dark").count(), 2);
        assert_eq!(state.requests_on("Missing").count(), 0);
    }
}
