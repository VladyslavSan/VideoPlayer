//! Choosing a release yourself, like Sonarr's and Radarr's interactive
//! search: what the indexers offer for a season or a movie, sorted as
//! picked (starred indexers first), the app's own pick marked, its rejects
//! listed or not, and a Download each. Picked for something already
//! downloaded, a release replaces it once it has finished downloading
//! (`replacing`). `Releases` keeps the open lists; a page draws them from
//! a `Drawing`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use gpui::{Context, Entity, EventEmitter, SharedString};

use super::preferences::Preferences;
use super::replacing::Replacements;
use crate::arr::{
    Client, DiskAvailability, DownloadedVersion, GrabOutcome, Release, Replacement, Target,
};
use crate::library::{Db, Library};
use crate::motion::{self, APPEAR};

mod drawing;
mod order;

pub(super) use drawing::{Chip, ChipWas, Drawing, chip_row, note};
use order::SortBy;
pub(super) use order::{ReleaseChoices, short_indexer};

/// An open list: a season of a show (by the show's name here), or a movie
/// in a server's Radarr.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum ListKey {
    Season { show: String, season: u32 },
    Movie { server: i64, movie: i64 },
}

impl ListKey {
    /// Ends the ids of the list's chips, so two lists on a page don't share
    /// any.
    fn slug(&self) -> String {
        match self {
            ListKey::Season { season, .. } => format!("season-{season}"),
            ListKey::Movie { server, movie } => format!("movie-{server}-{movie}"),
        }
    }
}

/// What a list is of, and the app it's searched in.
#[derive(Clone)]
pub(super) struct Source {
    pub client: Client,
    pub server: i64,
    pub target: Target,
    /// What notices call it: "Weathering with You", "Frieren · Season 1".
    pub title: String,
    /// Some of it is downloaded: a release picked replaces that.
    pub replaces: bool,
}

impl Source {
    /// "Sonarr" or "Radarr".
    fn app(&self) -> &'static str {
        self.client.kind().name()
    }
}

/// A release was sent to the download client from a list, or an existing
/// version was switched/imported directly.
pub(super) struct Sent {
    pub key: ListKey,
    pub switched: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelMode {
    Releases,
    Versions,
}

#[derive(Clone)]
enum ReleaseList {
    Idle,
    Searching,
    Ready(Vec<Release>),
    Failed(SharedString),
}

/// One remembered version paired with its live disk availability check.
#[derive(Clone)]
struct VersionEntry {
    version: DownloadedVersion,
    availability: DiskAvailability,
}

/// Switching to a downloaded version: under way, or how it ended. Followed
/// whether or not its panel is open.
#[derive(Clone)]
struct Switch {
    version_key: String,
    /// What to say of it, once it has ended.
    ended: Option<Result<SharedString, SharedString>>,
    /// The panel was open to say so.
    told: bool,
}

/// An open release list.
#[derive(Clone)]
struct ReleasePanel {
    source: Source,
    mode: PanelMode,
    list: ReleaseList,
    /// Only this indexer's releases are listed.
    indexer: Option<String>,
    /// Which opening of a list this is, to key its fades.
    opened: u64,
    /// Fading away since then, once closed.
    closing: Option<Instant>,
    /// The release being sent, and the ones sent.
    grabbing: Option<String>,
    grabbed: Vec<String>,
    error: Option<SharedString>,
    /// Remembered downloaded versions for this season/movie.
    versions: Vec<VersionEntry>,
    /// Whether discovery from Sonarr/Radarr history is still running.
    versions_loading: bool,
}

impl ReleasePanel {
    /// The releases listed, in order; empty while there are none.
    fn arranged<'a>(&'a self, choices: &ReleaseChoices) -> Vec<&'a Release> {
        match &self.list {
            ReleaseList::Ready(releases) => {
                order::arrange(releases, choices, self.indexer.as_deref())
            }
            _ => Vec::new(),
        }
    }
}

/// How the release lists were arranged before a change: they fade from
/// that to how they are now.
#[derive(Clone)]
struct Rearranged {
    at: Instant,
    /// Which change this was, to key its fades.
    change: u64,
    choices: ReleaseChoices,
    panels: HashMap<ListKey, Before>,
}

/// An open list as it was before a change.
#[derive(Clone)]
struct Before {
    indexer: Option<String>,
    /// The releases listed, in order.
    listed: Vec<String>,
}

impl Rearranged {
    /// The change, while its fades are running.
    fn recent(rearranged: Option<&Rearranged>) -> Option<&Rearranged> {
        rearranged.filter(|r| r.at.elapsed() < APPEAR.time())
    }
}

/// The open lists, as a page draws them.
#[derive(Clone, Default)]
struct State {
    panels: HashMap<ListKey, ReleasePanel>,
    /// Targets with at least one remembered version in `library.db`.
    known_targets: HashSet<(i64, Target)>,
    /// The last switch of each movie or season.
    switches: HashMap<(i64, Target), Switch>,
    /// How the lists are arranged.
    choices: ReleaseChoices,
    /// The last time they were arranged anew, and how they were before.
    rearranged: Option<Rearranged>,
}

/// The open release lists.
pub(super) struct Releases {
    /// Where the lists' arrangement is saved.
    db: Rc<Db>,
    /// Where a release picked to replace what's downloaded goes.
    replacements: Entity<Replacements>,
    /// Jellyfin library model, used to trigger a scan and reload after switching.
    library: Entity<Library>,
    /// Shared with the page being drawn; copied only if changed meanwhile.
    state: Rc<State>,
    /// Counts lists opened and rearranged, to key their fades.
    changes: u64,
}

impl EventEmitter<Sent> for Releases {}

impl Releases {
    pub(super) fn new(
        db: Rc<Db>,
        replacements: Entity<Replacements>,
        library: Entity<Library>,
    ) -> Self {
        let state = State {
            known_targets: db.downloaded_version_targets().unwrap_or_default(),
            choices: Preferences::of(&db).release_choices(),
            ..State::default()
        };
        Self {
            db,
            replacements,
            library,
            state: Rc::new(state),
            changes: 0,
        }
    }

    fn state_mut(&mut self) -> &mut State {
        Rc::make_mut(&mut self.state)
    }

    /// Where the replacements are followed.
    pub(super) fn replacements(&self) -> &Entity<Replacements> {
        &self.replacements
    }

    /// True when `library.db` remembers at least one downloaded version for
    /// `(server, target)`, even if Sonarr/Radarr currently has 0 active files.
    pub(in crate::shell) fn has_versions(&self, server: i64, target: Target) -> bool {
        self.state.known_targets.contains(&(server, target))
    }

    /// A new number for something opened or changed, to key its fade.
    fn next_change(&mut self) -> u64 {
        self.changes += 1;
        self.changes
    }

    /// Opens the release search panel (searching the indexers), or closes it
    /// if it's already open in release-search mode.
    pub(super) fn toggle(&mut self, key: ListKey, source: Source, cx: &mut Context<Self>) {
        if let Some(panel) = self.state_mut().panels.get_mut(&key)
            && panel.closing.is_none()
            && panel.mode == PanelMode::Releases
        {
            if motion::enabled() {
                panel.closing = Some(Instant::now());
                self.remove_once_faded(key, cx);
            } else {
                self.state_mut().panels.remove(&key);
            }
            cx.notify();
            return;
        }
        let (client, target) = (source.client.clone(), source.target);
        let opened = self.next_change();
        let cached_versions = self.cached_version_entries(source.server, source.target);
        self.state_mut().panels.insert(
            key.clone(),
            ReleasePanel {
                source,
                mode: PanelMode::Releases,
                list: ReleaseList::Searching,
                indexer: None,
                opened,
                closing: None,
                grabbing: None,
                grabbed: Vec::new(),
                error: None,
                versions: cached_versions,
                versions_loading: false,
            },
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.releases(target) })
                .await;
            this.update(cx, |this, cx| {
                // Closed (or reopened) while searching: nothing to show.
                let Some(panel) = this.state_mut().panels.get_mut(&key) else {
                    return;
                };
                if panel.opened != opened {
                    return;
                }
                panel.list = match result {
                    Ok(releases) => ReleaseList::Ready(releases),
                    Err(e) => {
                        eprintln!("[releases] {}: {e:#}", panel.source.title);
                        ReleaseList::Failed(format!("Couldn't search: {e:#}").into())
                    }
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the Downloaded Versions panel (without searching indexers), or
    /// closes it if it's already open in versions mode.
    pub(super) fn toggle_versions(&mut self, key: ListKey, source: Source, cx: &mut Context<Self>) {
        if let Some(panel) = self.state_mut().panels.get_mut(&key)
            && panel.closing.is_none()
            && panel.mode == PanelMode::Versions
        {
            if motion::enabled() {
                panel.closing = Some(Instant::now());
                self.remove_once_faded(key, cx);
            } else {
                self.state_mut().panels.remove(&key);
            }
            cx.notify();
            return;
        }
        let version_source = source.clone();
        let opened = self.next_change();
        // How the last switch ended is said once.
        self.state_mut().switches.retain(|of, switch| {
            *of != (source.server, source.target) || switch.ended.is_none() || !switch.told
        });
        if let Some(switch) = (self.state_mut().switches).get_mut(&(source.server, source.target)) {
            switch.told = true;
        }
        let cached_versions = self.cached_version_entries(source.server, source.target);
        self.state_mut().panels.insert(
            key.clone(),
            ReleasePanel {
                source,
                mode: PanelMode::Versions,
                list: ReleaseList::Idle,
                indexer: None,
                opened,
                closing: None,
                grabbing: None,
                grabbed: Vec::new(),
                error: None,
                versions: cached_versions,
                versions_loading: true,
            },
        );
        self.refresh_versions(key, opened, version_source, cx);
        cx.notify();
    }

    fn cached_version_entries(&self, server: i64, target: Target) -> Vec<VersionEntry> {
        self.db
            .downloaded_versions(server, target)
            .unwrap_or_default()
            .into_iter()
            .map(|version| VersionEntry {
                availability: DiskAvailability::Checking,
                version,
            })
            .collect()
    }

    /// Forgets a closed list once it has faded away, unless it was opened
    /// again meanwhile.
    fn remove_once_faded(&mut self, key: ListKey, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(APPEAR.time()).await;
            this.update(cx, |this, cx| {
                let panels = &this.state.panels;
                if panels.get(&key).is_some_and(|p| p.closing.is_some()) {
                    this.state_mut().panels.remove(&key);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sends the release with this `guid`, from the open list, to the
    /// download client. When it replaces what's downloaded, the files it
    /// replaces are noted first, and the replacement followed from then on.
    fn grab(&mut self, key: ListKey, guid: String, cx: &mut Context<Self>) {
        let Some(panel) = self.state_mut().panels.get_mut(&key) else {
            return;
        };
        let ReleaseList::Ready(releases) = &panel.list else {
            return;
        };
        let Some(release) = releases.iter().find(|r| r.guid == guid).cloned() else {
            return;
        };
        let opened = panel.opened;
        let source = panel.source.clone();
        panel.grabbing = Some(guid.clone());
        panel.error = None;
        cx.notify();
        let (client, sent) = (source.client.clone(), release.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (old, prior_downloads) = match source.replaces {
                        true => (
                            client.files(source.target)?,
                            client
                                .downloads_of(source.target)
                                .ok()
                                .map(|ds| ds.into_iter().map(|d| d.id).collect()),
                        ),
                        false => (Vec::new(), None),
                    };
                    let outcome = client.grab_for(source.target, &sent)?;
                    anyhow::Ok((old, prior_downloads, outcome))
                })
                .await;
            this.update(cx, |this, cx| {
                let mut sent_old = None;
                let mut prior = None;
                if let Some(panel) = this.state_mut().panels.get_mut(&key)
                    && panel.opened == opened
                {
                    panel.grabbing = None;
                    match result {
                        Ok((old, prior_downloads, GrabOutcome::Sent { guid: sent_guid, refreshed })) => {
                            if let Some(fresh) = refreshed {
                                if panel
                                    .indexer
                                    .as_deref()
                                    .is_some_and(|i| !fresh.iter().any(|r| r.indexer == i))
                                {
                                    panel.indexer = None;
                                }
                                panel.list = ReleaseList::Ready(fresh);
                            }
                            panel.grabbed.push(sent_guid);
                            sent_old = Some(old);
                            prior = prior_downloads;
                        }
                        Ok((_, _, GrabOutcome::Gone { refreshed })) => {
                            if panel
                                .indexer
                                .as_deref()
                                .is_some_and(|i| !refreshed.iter().any(|r| r.indexer == i))
                            {
                                panel.indexer = None;
                            }
                            panel.list = ReleaseList::Ready(refreshed);
                            eprintln!(
                                "[releases] {}: release no longer offered after refresh",
                                source.title
                            );
                            panel.error = Some(
                                "That release is no longer offered by the indexer; the list has been refreshed.".into(),
                            );
                        }
                        Err(e) => {
                            let app = source.app();
                            eprintln!("[releases] {}: {app} couldn't send it: {e:#}", source.title);
                            panel.error = Some(format!("{app} couldn't send it: {e:#}").into());
                        }
                    }
                } else if let Ok((old, prior_downloads, GrabOutcome::Sent { .. })) = result {
                    sent_old = Some(old);
                    prior = prior_downloads;
                }
                if let Some(old) = sent_old {
                    eprintln!("[releases] {}: sent a chosen release", source.title);
                    let now = crate::library::now();
                    let grabbed = DownloadedVersion::from_grabbed_release(
                        source.server,
                        source.target,
                        &release,
                        now,
                    );
                    if let Err(e) = this.db.upsert_downloaded_version(&grabbed) {
                        eprintln!("[releases] saving grabbed version: {e:#}");
                    } else {
                        this.state_mut()
                            .known_targets
                            .insert((source.server, source.target));
                        if let Some(panel) = this.state_mut().panels.get_mut(&key)
                            && panel.opened == opened
                        {
                            this.reload_panel_versions(&key, source.server, source.target);
                        }
                    }
                    if !old.is_empty() {
                        let replacement = Replacement {
                            server: source.server,
                            target: source.target,
                            title: source.title.clone(),
                            release: release.title.clone(),
                            old_files: old,
                            sent: now,
                            seen: false,
                            swapped: None,
                            prior_downloads: prior,
                            manual_import_attempted: false,
                            matched_download: None,
                            importing: None,
                        };
                        this.replacements
                            .update(cx, |replacements, cx| replacements.start(replacement, cx));
                    }
                    cx.emit(Sent {
                        key,
                        switched: false,
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Discovers versions from Sonarr/Radarr history + queue, merges them into
    /// `library.db`, and checks disk availability for non-current versions.
    fn refresh_versions(
        &mut self,
        key: ListKey,
        opened: u64,
        source: Source,
        cx: &mut Context<Self>,
    ) {
        let (client, server, target) = (source.client.clone(), source.server, source.target);
        cx.spawn(async move |this, cx| {
            let discovered = cx
                .background_executor()
                .spawn(async move { client.discover_versions(server, target) })
                .await;
            let to_check: Vec<DownloadedVersion> = this
                .update(cx, |this, cx| {
                    match discovered {
                        Ok(list) => {
                            let saved = this.db.sync_downloaded_versions(server, target, &list);
                            if let Err(e) = saved {
                                eprintln!("[versions] saving versions: {e:#}");
                            } else if !list.is_empty() {
                                this.state_mut().known_targets.insert((server, target));
                            }
                        }
                        Err(e) => {
                            eprintln!("[versions] {}: {e:#}", source.title);
                        }
                    }
                    if this
                        .state
                        .panels
                        .get(&key)
                        .is_none_or(|p| p.opened != opened)
                    {
                        return Vec::new();
                    }
                    this.reload_panel_versions(&key, server, target);
                    if let Some(panel) = this.state_mut().panels.get_mut(&key)
                        && panel.opened == opened
                    {
                        panel.versions_loading = false;
                    }
                    cx.notify();
                    this.state
                        .panels
                        .get(&key)
                        .map(|p| p.versions.iter().map(|e| e.version.clone()).collect())
                        .unwrap_or_default()
                })
                .unwrap_or_default();

            for version in to_check {
                let client = source.client.clone();
                let vkey = version.version_key.clone();
                let check = cx
                    .background_executor()
                    .spawn(async move { client.check_version_on_disk(target, &version) })
                    .await;
                let availability = match check {
                    Ok(true) => DiskAvailability::OnDisk,
                    Ok(false) => DiskAvailability::Missing,
                    Err(e) => {
                        eprintln!("[versions] disk check ({}): {e:#}", source.title);
                        DiskAvailability::Unknown
                    }
                };
                let alive = this.update(cx, |this, cx| {
                    let Some(panel) = this.state_mut().panels.get_mut(&key) else {
                        return;
                    };
                    if panel.opened != opened {
                        return;
                    }
                    if let Some(entry) = panel
                        .versions
                        .iter_mut()
                        .find(|e| e.version.version_key == vkey)
                    {
                        entry.availability = availability;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn reload_panel_versions(&mut self, key: &ListKey, server: i64, target: Target) {
        let saved = self
            .db
            .downloaded_versions(server, target)
            .unwrap_or_default();
        let Some(panel) = self.state_mut().panels.get_mut(key) else {
            return;
        };
        let old_avail: HashMap<String, DiskAvailability> = panel
            .versions
            .iter()
            .map(|e| (e.version.version_key.clone(), e.availability))
            .collect();
        panel.versions = saved
            .into_iter()
            .map(|version| {
                let availability = old_avail
                    .get(&version.version_key)
                    .copied()
                    .unwrap_or(DiskAvailability::Checking);
                VersionEntry {
                    version,
                    availability,
                }
            })
            .collect();
    }

    /// Puts an already-downloaded version in the library. One at a time for
    /// each movie or season; it's followed to its end even if the panel is
    /// closed meanwhile.
    pub(super) fn switch_version(
        &mut self,
        key: ListKey,
        version_key: String,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.state.panels.get(&key) else {
            return;
        };
        let source = panel.source.clone();
        let (client, server, target) = (source.client.clone(), source.server, source.target);
        let under_way = self.state.switches.get(&(server, target));
        if under_way.is_some_and(|switch| switch.ended.is_none()) {
            return;
        }
        let Some(version) = panel
            .versions
            .iter()
            .find(|e| e.version.version_key == version_key)
            .map(|e| e.version.clone())
        else {
            return;
        };
        let switch = Switch {
            version_key,
            ended: None,
            told: false,
        };
        self.state_mut().switches.insert((server, target), switch);
        cx.notify();

        let jellyfin = self.library.read(cx).jellyfin_client(server);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let result = client.switch_to_version(target, &version);
                    // Even one that failed may have replaced some files.
                    if let Some(jellyfin) = jellyfin
                        && let Err(e) = jellyfin.refresh_library()
                    {
                        eprintln!("[versions] jellyfin library refresh: {e:#}");
                    }
                    result
                })
                .await;
            match &result {
                Ok(said) => eprintln!("[versions] {}: {said}", source.title),
                Err(e) => eprintln!("[versions] {}: couldn't switch: {e:#}", source.title),
            }
            this.update(cx, |this, cx| {
                let open = (this.state.panels.get(&key))
                    .filter(|p| p.mode == PanelMode::Versions && p.closing.is_none())
                    .map(|p| p.opened);
                if let Some(switch) = this.state_mut().switches.get_mut(&(server, target)) {
                    switch.ended =
                        Some(result.map(Into::into).map_err(|e| format!("{e:#}").into()));
                    switch.told = open.is_some();
                }
                if let Some(opened) = open {
                    this.refresh_versions(key.clone(), opened, source, cx);
                }
                cx.emit(Sent {
                    key,
                    switched: true,
                });
                cx.notify();
            })
            .ok();
            // Jellyfin finds the new files in its own time.
            for wait in [2, 4] {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(wait))
                    .await;
                this.update(cx, |this, cx| {
                    (this.library).update(cx, |library, cx| library.refresh_server(server, cx));
                })
                .ok();
            }
        })
        .detach();
    }

    /// Takes a version off the list.
    pub(super) fn forget_version(
        &mut self,
        key: ListKey,
        version_key: String,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.state.panels.get(&key) else {
            return;
        };
        let (server, target) = (panel.source.server, panel.source.target);
        if let Err(e) =
            self.db
                .forget_downloaded_version(server, target, &version_key, crate::library::now())
        {
            eprintln!("[versions] deleting version: {e:#}");
            return;
        }
        if let Some(panel) = self.state_mut().panels.get_mut(&key) {
            panel
                .versions
                .retain(|e| e.version.version_key != version_key);
        }
        if self
            .db
            .downloaded_versions(server, target)
            .unwrap_or_default()
            .is_empty()
        {
            self.state_mut().known_targets.remove(&(server, target));
        }
        cx.notify();
    }

    /// Changes how the lists are arranged, so they fade from how they were
    /// to how they are now; saves the choices if they changed.
    fn rearrange(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut State)) {
        let choices = self.state.choices.clone();
        let panels = self
            .state
            .panels
            .iter()
            .map(|(key, panel)| {
                let listed = panel.arranged(&choices);
                let before = Before {
                    indexer: panel.indexer.clone(),
                    listed: listed.iter().map(|r| r.guid.clone()).collect(),
                };
                (key.clone(), before)
            })
            .collect();
        let change_number = self.next_change();
        let state = self.state_mut();
        change(state);
        if state.choices != choices {
            Preferences::of(&self.db).set_release_choices(&self.state.choices);
        }
        self.state_mut().rearranged = Some(Rearranged {
            at: Instant::now(),
            change: change_number,
            choices,
            panels,
        });
        cx.notify();
    }

    fn pick_sort(&mut self, sort: SortBy, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| state.choices.pick_sort(sort));
    }

    fn toggle_star(&mut self, indexer: String, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| state.choices.toggle_star(&indexer));
    }

    fn toggle_rejected(&mut self, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| {
            let choices = &mut state.choices;
            choices.show_rejected = !choices.show_rejected;
        });
    }

    /// Lists only `indexer`'s releases in a list (None: all).
    fn pick_indexer(&mut self, key: ListKey, indexer: Option<String>, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| {
            if let Some(panel) = state.panels.get_mut(&key) {
                panel.indexer = indexer;
            }
        });
    }
}
