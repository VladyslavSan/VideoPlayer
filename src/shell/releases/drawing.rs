//! Drawing the open release lists: a summary, the sort and indexer chips,
//! and the releases, each with its Download; rearranging crossfades.

use std::rc::Rc;

use gpui::{
    Animation, AnimationExt as _, AnyElement, App, ClickEvent, Context, Div, Entity, FontWeight,
    SharedString, div, prelude::*, px, rgb, rgba,
};

use super::order::{self, ReleaseChoices, SortBy};
use super::{
    Before, ListKey, PanelMode, Rearranged, ReleaseList, ReleasePanel, Releases, State, Switch,
    VersionEntry,
};
use crate::arr::{DiskAvailability, DownloadedVersion, InUse, Release, Target, release_tags};
use crate::motion::{self, APPEAR};
use crate::shell::page_motion::Motion;
use crate::shell::{ACCENT, ERROR, MUTED, TEXT, widgets};

/// The colour of what's in the library, and of a switch that worked.
const SWITCHED: u32 = 0x7ad89a;
/// Longest list drawn at once.
const SHOWN: usize = 50;
/// How faint a release the app would reject is drawn.
const REJECTED_OPACITY: f32 = 0.6;

/// `24.3 GB`, `700 MB`.
fn format_size(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / 1e6)
    }
}

/// `5 h`, `3 days`.
fn format_age(hours: f64) -> String {
    if hours < 48.0 {
        format!("{:.0} h", hours.max(1.0))
    } else {
        format!("{:.0} days", hours / 24.0)
    }
}

/// The line of facts under a release's name.
fn facts(release: &Release) -> String {
    let mut facts = Vec::new();
    facts.extend(release.quality());
    if release.full_season {
        facts.push("Season pack".into());
    }
    if release.size > 0 {
        facts.push(format_size(release.size));
    }
    if release.protocol == "torrent" {
        let seeders = release.seeders.unwrap_or(0);
        let peers = release.leechers.unwrap_or(0);
        facts.push(format!("{seeders} seeders, {peers} peers"));
    } else if !release.protocol.is_empty() {
        facts.push("Usenet".into());
    }
    facts.extend(release.age_hours.map(format_age));
    if !release.indexer.is_empty() {
        facts.push(order::short_indexer(&release.indexer).to_string());
    }
    let languages = release.languages();
    if !languages.is_empty() {
        facts.push(languages.join(", "));
    }
    if let Some(score) = release.custom_format_score.filter(|s| *s != 0) {
        facts.push(format!("score {score:+}"));
    }
    facts.join(" · ")
}

/// How many releases were found, and what `app` makes of them.
fn summary(approved: usize, rejected: usize, app: &str) -> String {
    let found = |n: usize| match n {
        1 => "1 release found".to_string(),
        n => format!("{n} releases found"),
    };
    match (approved, rejected) {
        (0, 1) => format!("1 release found; {app} would reject it."),
        (0, n) => format!("{}; {app} would reject all of them.", found(n)),
        (a, 0) => format!("{}.", found(a)),
        (a, n) => format!("{}: {app} would take {a} and reject {n}.", found(a + n)),
    }
}

/// A chip that can be picked: its accent fades in or out when that changes.
pub(in crate::shell) struct Chip {
    pub id: SharedString,
    pub content: AnyElement,
    pub on: bool,
    /// How it was before the last change, while that fades.
    pub was: Option<ChipWas>,
}

/// Whether a chip was on before a change.
#[derive(Clone, Copy)]
pub(in crate::shell) struct ChipWas {
    pub on: bool,
    /// Which change.
    pub change: u64,
}

impl Chip {
    pub(in crate::shell) fn draw(self, motion: &Motion) -> Div {
        let Chip {
            id,
            content,
            on,
            was,
        } = self;
        let shown = |on: bool| if on { 1.0 } else { 0.0 };
        let accent = div().absolute().inset_0().rounded_md().bg(rgb(ACCENT));
        let accent = match was.filter(|was| was.on != on && motion.animates()) {
            Some(ChipWas { on: was, change }) => accent
                .with_animation(
                    SharedString::from(format!("accent-{id}-{change}")),
                    Animation::new(APPEAR.time()).with_easing(motion::ease_in_out),
                    move |accent, t| accent.opacity(shown(was) + (shown(on) - shown(was)) * t),
                )
                .into_any_element(),
            None => accent.opacity(shown(on)).into_any_element(),
        };
        div()
            .relative()
            .flex()
            .items_center()
            .rounded_md()
            .text_sm()
            .bg(rgba(0xffffff12))
            .child(accent)
            .child(div().relative().flex().items_center().child(content))
    }
}

/// The open lists, as of when a page is drawn; its buttons ask the
/// `Releases` it came from.
pub(in crate::shell) struct Drawing {
    releases: Entity<Releases>,
    state: Rc<State>,
}

impl Drawing {
    pub(in crate::shell) fn of(releases: &Entity<Releases>, cx: &App) -> Self {
        Self {
            releases: releases.clone(),
            state: releases.read(cx).state.clone(),
        }
    }

    /// Whether the release search list is open (and not closing).
    pub(in crate::shell) fn is_choosing(&self, key: &ListKey) -> bool {
        let panel = self.state.panels.get(key);
        panel.is_some_and(|panel| panel.closing.is_none() && panel.mode == PanelMode::Releases)
    }

    /// True when `library.db` remembers at least one downloaded version for
    /// `(server, target)`.
    pub(in crate::shell) fn has_versions(&self, server: i64, target: Target) -> bool {
        self.state.known_targets.contains(&(server, target))
    }

    /// Whether the downloaded versions panel is open (and not closing).
    pub(in crate::shell) fn is_viewing_versions(&self, key: &ListKey) -> bool {
        let panel = self.state.panels.get(key);
        panel.is_some_and(|panel| panel.closing.is_none() && panel.mode == PanelMode::Versions)
    }

    /// Versions, or Hide Versions while open; never triggers an indexer search.
    pub(in crate::shell) fn versions_button<V: 'static>(
        &self,
        key: &ListKey,
        large: bool,
        motion: &Motion,
        cx: &mut Context<V>,
        toggle: impl Fn(&mut V, &mut gpui::Window, &mut Context<V>) + 'static,
    ) -> AnyElement {
        let slug = key.slug();
        let label = if self.is_viewing_versions(key) {
            "Hide Versions"
        } else {
            "Versions"
        };
        let label = motion.changing_text(format!("versions-label-{slug}"), label, |text| {
            div().whitespace_nowrap().child(text)
        });
        let label = div()
            .relative()
            .child(div().opacity(0.0).child("Hide Versions"))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(label),
            );
        let id = SharedString::from(format!("versions-{slug}"));
        match large {
            true => widgets::action_button_with(id, label, cx, toggle),
            false => widgets::button_with(id, label, cx, toggle),
        }
    }

    /// Search Releases, or Hide Search while the list is open; `toggle`
    /// opens or closes it. Keeps its width as its label changes. `large`:
    /// as big as a page's buttons (a movie's), not a row's (a season's).
    pub(in crate::shell) fn choose_button<V: 'static>(
        &self,
        key: &ListKey,
        large: bool,
        motion: &Motion,
        cx: &mut Context<V>,
        toggle: impl Fn(&mut V, &mut gpui::Window, &mut Context<V>) + 'static,
    ) -> AnyElement {
        let slug = key.slug();
        let label = if self.is_choosing(key) {
            "Hide Search"
        } else {
            "Search Releases"
        };
        let label = motion.changing_text(format!("choose-label-{slug}"), label, |text| {
            div().whitespace_nowrap().child(text)
        });
        // As wide as the longer label.
        let label = div()
            .relative()
            .child(div().opacity(0.0).child("Search Releases"))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(label),
            );
        let id = SharedString::from(format!("choose-{slug}"));
        match large {
            true => widgets::action_button_with(id, label, cx, toggle),
            false => widgets::button_with(id, label, cx, toggle),
        }
    }

    /// The list, while open or closing: it fades in, and out again when
    /// closed.
    pub(in crate::shell) fn panel<V: 'static>(
        &self,
        key: &ListKey,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        let panel = self.state.panels.get(key)?;
        let opened = panel.opened;
        let body = match panel.mode {
            PanelMode::Versions => {
                let waiting = format!("versions-loading-{opened}");
                let checking = || note("Checking downloaded versions…".into(), MUTED);
                if panel.versions.is_empty() && panel.versions_loading {
                    motion.waiting(waiting, checking())
                } else {
                    let list = self.versions_block(key, panel, motion, cx);
                    motion.arriving_over(
                        waiting,
                        checking(),
                        format!("versions-found-{opened}"),
                        list,
                    )
                }
            }
            PanelMode::Releases => {
                let what = match panel.source.target {
                    Target::Season { season, .. } => format!("season {season}"),
                    Target::Movie { .. } => "the movie".to_string(),
                };
                let searching = {
                    let what = what.clone();
                    move || {
                        note(
                            format!("Searching your indexers for {what}… this can take a minute."),
                            MUTED,
                        )
                    }
                };
                let searching_id = format!("releases-searching-{opened}");
                let found_id = format!("releases-found-{opened}");
                match &panel.list {
                    ReleaseList::Idle | ReleaseList::Searching => {
                        motion.waiting(searching_id, searching())
                    }
                    ReleaseList::Failed(e) => motion.arriving_over(
                        searching_id,
                        searching(),
                        found_id,
                        note(e.to_string(), ERROR),
                    ),
                    ReleaseList::Ready(releases) if releases.is_empty() => motion.arriving_over(
                        searching_id,
                        searching(),
                        found_id,
                        note(format!("The indexers found nothing for {what}."), MUTED),
                    ),
                    ReleaseList::Ready(releases) => {
                        let open = OpenList {
                            drawing: self,
                            key,
                            panel,
                            releases,
                            motion,
                            recent: Rearranged::recent(self.state.rearranged.as_ref()),
                        };
                        let list = div().flex().flex_col().gap_2().children(open.draw(cx));
                        motion.arriving_over(searching_id, searching(), found_id, list)
                    }
                }
            }
        };
        Some(motion.fading_out(panel.closing, div().child(body)))
    }

    /// The versions downloaded so far, and how switching between them went.
    fn versions_block<V: 'static>(
        &self,
        key: &ListKey,
        panel: &ReleasePanel,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Div {
        if panel.versions.is_empty() {
            return div().child(note("No downloaded versions found.".into(), MUTED));
        }
        let opened = panel.opened;
        let switch = (self.state.switches).get(&(panel.source.server, panel.source.target));
        let rows: Vec<AnyElement> = panel
            .versions
            .iter()
            .map(|entry| {
                let row = self.version_row(key, panel, entry, switch, motion, cx);
                // Anew as it goes into the library or out of it.
                let (version, in_use) = (&entry.version.version_key, entry.version.in_use);
                motion.arriving(format!("version-{opened}-{version}-{in_use:?}"), row)
            })
            .collect();
        let ended = switch.and_then(|switch| {
            let (text, color, how) = match switch.ended.as_ref()? {
                Ok(said) => (said, SWITCHED, "done"),
                Err(problem) => (problem, ERROR, "failed"),
            };
            let id = format!("switch-{how}-{opened}-{}", switch.version_key);
            Some(motion.arriving(id, note(text.to_string(), color)))
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(MUTED))
                    .child("Downloaded versions"),
            )
            .children(rows)
            .children(ended)
    }

    fn version_row<V: 'static>(
        &self,
        key: &ListKey,
        panel: &ReleasePanel,
        entry: &VersionEntry,
        switch: Option<&Switch>,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Div {
        let v = &entry.version;
        let current = v.in_use == InUse::Fully;
        let id = format!("{}-{}", panel.opened, v.version_key);
        let badge = match (v.in_use, entry.availability) {
            (InUse::Fully, _) => "Current",
            (InUse::Partly, _) => "Partly in use",
            (InUse::No, DiskAvailability::OnDisk) => "On disk",
            (InUse::No, DiskAvailability::Checking) => "Checking",
            (InUse::No, DiskAvailability::Missing) => "Removed",
            (InUse::No, DiskAvailability::Unknown) => "Couldn't check",
        };
        let badge = motion.changing_text(format!("version-badge-{id}"), badge, |text| {
            let (bg, fg) = match text.as_ref() {
                "Current" | "Partly in use" => (0x7ad89a2e, SWITCHED),
                "On disk" => (0xffffff1c, TEXT),
                _ => (0xffffff14, MUTED),
            };
            div()
                .flex_none()
                .px_2()
                .rounded_md()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .bg(rgba(bg))
                .text_color(rgb(fg))
                .child(text)
        });
        let small = |text: String| {
            div()
                .text_xs()
                .text_color(rgb(MUTED))
                .truncate()
                .child(text)
        };
        let facts = version_facts(v);
        let only_here = current && entry.availability == DiskAvailability::Missing;
        let about = div()
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_w(px(0.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w(px(0.0))
                    .child(div().flex_none().child(badge))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(v.release_title.clone()),
                    ),
            )
            .children(v.torrent_title.clone().map(small))
            .when(!facts.is_empty(), |d| d.child(small(facts)))
            .when(only_here, |d| {
                let only = small("Only in the library, not in the download folder".into());
                d.child(motion.arriving(format!("version-only-{id}"), only))
            });

        let under_way = switch.filter(|switch| switch.ended.is_none());
        let word = |text: &'static str, color| {
            let word = div().text_sm().text_color(rgb(color)).child(text);
            word.into_any_element()
        };
        let (action, state) = match (under_way, entry.availability) {
            (Some(switch), _) if switch.version_key == v.version_key => {
                (word("Switching…", MUTED), "switching")
            }
            _ if current => (word("Active", SWITCHED), "active"),
            // One at a time.
            (Some(_), _) => (div().into_any_element(), "waiting"),
            (None, DiskAvailability::Checking) => (word("Checking…", MUTED), "checking"),
            (None, DiskAvailability::Unknown) => (div().into_any_element(), "unknown"),
            (None, DiskAvailability::OnDisk) => {
                let used = |e: &VersionEntry| e.version.in_use != InUse::No;
                let label = match panel.versions.iter().any(used) {
                    true => "Switch",
                    false => "Import",
                };
                let button =
                    self.version_button("switch", label, key, v, cx, |releases, key, v, cx| {
                        releases.switch_version(key, v, cx)
                    });
                (button, "on-disk")
            }
            (None, DiskAvailability::Missing) => {
                let button =
                    self.version_button("forget", "Forget", key, v, cx, |releases, key, v, cx| {
                        releases.forget_version(key, v, cx)
                    });
                (button, "missing")
            }
        };
        let action = motion.arriving(
            format!("version-action-{id}-{state}"),
            div().flex_none().child(action),
        );
        let gone = v.in_use == InUse::No && entry.availability == DiskAvailability::Missing;
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_2p5()
            .rounded_lg()
            .bg(rgba(if current { 0x7ad89a14 } else { 0xffffff08 }))
            .child(about.when(gone, |d| d.opacity(REJECTED_OPACITY)))
            .child(action)
    }

    /// A button of a version's row, which does `act` with the version's key.
    fn version_button<V: 'static>(
        &self,
        id: &str,
        label: &'static str,
        key: &ListKey,
        version: &DownloadedVersion,
        cx: &mut Context<V>,
        act: fn(&mut Releases, ListKey, String, &mut Context<Releases>),
    ) -> AnyElement {
        let (releases, key) = (self.releases.clone(), key.clone());
        let version = version.version_key.clone();
        widgets::button(
            SharedString::from(format!("{id}-version-{version}")),
            label,
            cx,
            move |_, _, cx| {
                let (key, version) = (key.clone(), version.clone());
                releases.update(cx, |releases, cx| act(releases, key, version, cx));
            },
        )
    }
}

fn version_facts(version: &DownloadedVersion) -> String {
    let mut facts = Vec::new();
    facts.extend(version.quality.clone());
    if version.size > 0 {
        facts.push(format_size(version.size));
    }
    if !version.languages.is_empty() {
        facts.push(version.languages.join(", "));
    }
    if let Some(indexer) = version.indexer.as_deref() {
        facts.push(order::short_indexer(indexer).to_string());
    }
    facts.join(" · ")
}

/// Where a release stands with the app.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rank {
    /// What the app itself would grab.
    Pick,
    Other,
}

/// Which of a list's two drawings a row is in while the list rearranges.
#[derive(Clone, Copy)]
enum Layer {
    /// As listed now.
    Now,
    /// As listed before the change, fading out.
    Before,
}

impl Layer {
    /// Starts the ids of the layer's buttons, so the two don't share any.
    fn prefix(self) -> &'static str {
        match self {
            Layer::Now => "",
            Layer::Before => "was-",
        }
    }
}

/// An open list of releases found, being drawn.
struct OpenList<'a> {
    drawing: &'a Drawing,
    key: &'a ListKey,
    panel: &'a ReleasePanel,
    releases: &'a [Release],
    motion: &'a Motion,
    /// The last rearranging, while it fades.
    recent: Option<&'a Rearranged>,
}

impl OpenList<'_> {
    /// "Sonarr" or "Radarr".
    fn app(&self) -> &'static str {
        self.panel.source.app()
    }

    /// On something downloaded: that what's picked replaces it only once
    /// it's downloaded.
    fn replacing_note(&self) -> Option<AnyElement> {
        if !self.panel.source.replaces {
            return None;
        }
        let text = match self.panel.source.target {
            Target::Movie { .. } => "You have this movie: the release you pick downloads first, \
                and replaces yours only once it has finished."
                .to_string(),
            Target::Season { season, .. } => format!(
                "Season {season} has episodes downloaded: the release you pick downloads first, \
                 and replaces them only once it has finished."
            ),
        };
        Some(note(text, MUTED).into_any_element())
    }

    fn choices(&self) -> &ReleaseChoices {
        &self.drawing.state.choices
    }

    /// How this list was before the last change, while it fades.
    fn before(&self) -> Option<(&Rearranged, &Before)> {
        let change = self.recent?;
        Some((change, change.panels.get(self.key)?))
    }

    /// A summary, the sort and indexer chips, and the releases listed.
    fn draw<V: 'static>(&self, cx: &mut Context<V>) -> Vec<AnyElement> {
        let approved = self.releases.iter().filter(|r| r.approved).count();
        let rejected = self.releases.len() - approved;
        let mut children = Vec::new();
        children.extend(self.replacing_note());
        children.extend([
            note(summary(approved, rejected, self.app()), MUTED).into_any_element(),
            self.sort_chips(cx),
            self.indexer_chips(cx),
        ]);
        if let Some(error) = &self.panel.error {
            children.push(note(error.to_string(), ERROR).into_any_element());
        }
        children.push(self.rows(cx));
        children
    }

    /// The releases listed, crossfading from how they were listed before.
    fn rows<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let listed = self.panel.arranged(self.choices());
        // Empty only when one indexer is picked and the app rejects all of its.
        let now = if listed.is_empty() {
            let app = self.app();
            let why = format!("{app} would reject all of these; switch on Rejected to list them.");
            div().child(note(why, MUTED))
        } else {
            self.row_list(&listed, Layer::Now, cx)
        };
        let guids: Vec<&str> = listed.iter().map(|r| r.guid.as_str()).collect();
        let Some((change, before)) = self.before().filter(|(_, b)| b.listed != guids) else {
            return now.into_any_element();
        };
        let was: Vec<&Release> = before
            .listed
            .iter()
            .filter_map(|guid| self.releases.iter().find(|r| r.guid == *guid))
            .collect();
        let was = self.row_list(&was, Layer::Before, cx);
        self.motion.replacing(Some(was), change.at, now)
    }

    fn row_list<V: 'static>(&self, listed: &[&Release], layer: Layer, cx: &mut Context<V>) -> Div {
        let pick = order::app_pick(self.releases);
        let rows: Vec<AnyElement> = listed
            .iter()
            .take(SHOWN)
            .map(|release| {
                let rank = if pick == Some(release.guid.as_str()) {
                    Rank::Pick
                } else {
                    Rank::Other
                };
                self.row(release, rank, layer, cx)
            })
            .collect();
        div().flex().flex_col().gap_2().children(rows)
    }

    /// Sort by…, and the Rejected switch when the app rejects some.
    fn sort_chips<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let choices = self.choices();
        let (slug, app) = (self.key.slug(), self.app());
        let mut chips: Vec<AnyElement> = SortBy::ALL
            .into_iter()
            .map(|sort| {
                let id = format!("release-sort-{sort:?}-{slug}");
                let label = self.motion.changing_text(
                    format!("{id}-label"),
                    choices.sort_label(sort, app),
                    |text| div().px_3().py_1().whitespace_nowrap().child(text),
                );
                let chip = Chip {
                    id: id.clone().into(),
                    content: label,
                    on: choices.sort == sort,
                    was: self.recent.map(|change| ChipWas {
                        on: change.choices.sort == sort,
                        change: change.change,
                    }),
                };
                let releases = self.drawing.releases.clone();
                chip.draw(self.motion)
                    .id(SharedString::from(id))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        releases.update(cx, |releases, cx| releases.pick_sort(sort, cx));
                    }))
                    .into_any_element()
            })
            .collect();
        let some_rejected = self.releases.iter().any(|r| !r.approved);
        let some_approved = self.releases.iter().any(|r| r.approved);
        if some_rejected && some_approved {
            chips.push(div().flex_1().into_any_element());
            chips.push(self.rejected_chip(cx));
        }
        chip_row("Sort", chips)
    }

    /// The switch that lists the releases the app would reject too.
    fn rejected_chip<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let id = format!("release-rejected-{}", self.key.slug());
        let chip = Chip {
            id: id.clone().into(),
            content: div().px_3().py_1().child("Rejected").into_any_element(),
            on: self.choices().show_rejected,
            was: self.recent.map(|change| ChipWas {
                on: change.choices.show_rejected,
                change: change.change,
            }),
        };
        let releases = self.drawing.releases.clone();
        chip.draw(self.motion)
            .id(SharedString::from(id))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                releases.update(cx, |releases, cx| releases.toggle_rejected(cx));
            }))
            .into_any_element()
    }

    /// All, then each indexer with its count: a click lists only its
    /// releases, its star keeps its releases first.
    fn indexer_chips<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let indexers = order::indexers(self.releases);
        let mut chips = vec![self.all_chip(self.releases.len(), cx)];
        for (name, count) in indexers {
            chips.push(self.indexer_chip(name, count, cx));
        }
        chip_row("Indexers", chips)
    }

    /// The chip listing every indexer's releases.
    fn all_chip<V: 'static>(&self, found: usize, cx: &mut Context<V>) -> AnyElement {
        let id = format!("release-indexer-all-{}", self.key.slug());
        let chip = Chip {
            id: id.clone().into(),
            content: div()
                .px_3()
                .py_1()
                .child(format!("All {found}"))
                .into_any_element(),
            on: self.panel.indexer.is_none(),
            was: self.before().map(|(change, before)| ChipWas {
                on: before.indexer.is_none(),
                change: change.change,
            }),
        };
        let (releases, key) = (self.drawing.releases.clone(), self.key.clone());
        chip.draw(self.motion)
            .id(SharedString::from(id))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                let key = key.clone();
                releases.update(cx, |releases, cx| releases.pick_indexer(key, None, cx));
            }))
            .into_any_element()
    }

    /// An indexer's chip: its star, and its name and count to pick it.
    fn indexer_chip<V: 'static>(
        &self,
        name: String,
        count: usize,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let id = format!("release-indexer-{name}-{}", self.key.slug());
        let star = self.star(&name, &id, cx);
        let text = format!("{} {count}", order::short_indexer(&name));
        let (releases, key, pick_name) = (
            self.drawing.releases.clone(),
            self.key.clone(),
            name.clone(),
        );
        let label = div()
            .id(SharedString::from(format!("{id}-pick")))
            .pr_3()
            .py_1()
            .cursor_pointer()
            .child(text)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                let (key, name) = (key.clone(), Some(pick_name.clone()));
                releases.update(cx, |releases, cx| releases.pick_indexer(key, name, cx));
            }));
        let picked = |indexer: &Option<String>| indexer.as_deref() == Some(name.as_str());
        Chip {
            id: id.into(),
            content: div().flex().child(star).child(label).into_any_element(),
            on: picked(&self.panel.indexer),
            was: self.before().map(|(change, before)| ChipWas {
                on: picked(&before.indexer),
                change: change.change,
            }),
        }
        .draw(self.motion)
        .into_any_element()
    }

    /// An indexer's star, which keeps its releases first when on.
    fn star<V: 'static>(&self, name: &str, id: &str, cx: &mut Context<V>) -> AnyElement {
        let starred = self.choices().starred.contains(name);
        let glyph = self.motion.changing_text(
            format!("{id}-star"),
            if starred { "★" } else { "☆" },
            |text| div().whitespace_nowrap().child(text),
        );
        let (releases, name) = (self.drawing.releases.clone(), name.to_string());
        div()
            .id(SharedString::from(format!("{id}-star")))
            .pl_2()
            .pr_1()
            .py_1()
            .text_color(rgb(TEXT))
            .cursor_pointer()
            .child(glyph)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                let name = name.clone();
                releases.update(cx, |releases, cx| releases.toggle_star(name, cx));
            }))
            .into_any_element()
    }

    /// The Download button, or how sending the release went.
    fn action<V: 'static>(
        &self,
        release: &Release,
        layer: Layer,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let panel = self.panel;
        let prefix = layer.prefix();
        let (action, state): (AnyElement, &str) = if panel.grabbed.contains(&release.guid) {
            let sent = div().text_sm().text_color(rgb(0x7ad89a)).child("Sent ✓");
            (sent.into_any_element(), "sent")
        } else if panel.grabbing.as_deref() == Some(release.guid.as_str()) {
            let sending = div().text_sm().text_color(rgb(MUTED)).child("Sending…");
            (sending.into_any_element(), "sending")
        } else {
            let (releases, key) = (self.drawing.releases.clone(), self.key.clone());
            let guid = release.guid.clone();
            let button = widgets::button(
                SharedString::from(format!("{prefix}grab-{}", release.guid)),
                "Download",
                cx,
                move |_, _, cx| {
                    let (key, guid) = (key.clone(), guid.clone());
                    releases.update(cx, |releases, cx| releases.grab(key, guid, cx));
                },
            );
            (button, "download")
        };
        let action = div().flex_none().child(action);
        match layer {
            // Each state fades in over the last.
            Layer::Now => self.motion.arriving(
                format!("grab-{}-{state}-{}", release.guid, panel.opened),
                action,
            ),
            // Fading out, as it was.
            Layer::Before => action.into_any_element(),
        }
    }

    /// The release's name; a link to its page at the indexer, when it has
    /// one, like the apps' own lists.
    fn release_title<V: 'static>(
        &self,
        release: &Release,
        layer: Layer,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let name = div()
            .min_w(px(0.0))
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .truncate()
            .child(release.title.clone());
        let Some(url) = release.page().map(String::from) else {
            return name.into_any_element();
        };
        let id = format!("{}release-page-{}", layer.prefix(), release.guid);
        div()
            .id(SharedString::from(id))
            .flex()
            .items_center()
            .gap_1()
            .min_w(px(0.0))
            .cursor_pointer()
            .hover(|s| s.underline())
            .child(name)
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("↗"),
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.open_url(&url)))
            .into_any_element()
    }

    fn row<V: 'static>(
        &self,
        release: &Release,
        rank: Rank,
        layer: Layer,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let pick = rank == Rank::Pick;
        let matching_version = self
            .panel
            .versions
            .iter()
            .find(|e| e.version.matches_release(&release.title));
        let version_badge = matching_version.and_then(|entry| {
            if entry.version.in_use != InUse::No {
                Some(("Current", 0x7ad89a2e, 0x7ad89a))
            } else if entry.availability == DiskAvailability::OnDisk {
                Some(("Downloaded", 0xffffff1c, TEXT))
            } else {
                None
            }
        });
        let rejections = release.rejections();
        let title = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w(px(0.0))
            .children(pick.then(|| {
                div()
                    .flex_none()
                    .px_2()
                    .rounded_md()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(rgb(ACCENT))
                    .child(format!("{}'s pick", self.app()))
            }))
            .children(version_badge.map(|(label, bg, fg)| {
                div()
                    .flex_none()
                    .px_2()
                    .rounded_md()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(rgba(bg))
                    .text_color(rgb(fg))
                    .child(label)
            }))
            .child(self.release_title(release, layer, cx));
        let about = div()
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_w(px(0.0))
            .child(title)
            .child(div().text_xs().text_color(rgb(MUTED)).child(facts(release)))
            // What its name says of its picture, sound and subtitles.
            .children(
                release_tags(release)
                    .line()
                    .map(|line| div().text_xs().text_color(rgb(MUTED)).child(line)),
            )
            .when(!rejections.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(ERROR))
                        .child(rejections.join(" · ")),
                )
            });
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_2p5()
            .rounded_lg()
            .bg(rgba(if pick { 0x4c8dff1f } else { 0xffffff08 }))
            .when(!release.approved, |row| row.opacity(REJECTED_OPACITY))
            .child(about)
            .child(self.action(release, layer, cx))
            .into_any_element()
    }
}

/// A line of muted or coloured text.
pub(in crate::shell) fn note(text: String, color: u32) -> Div {
    div().text_sm().text_color(rgb(color)).child(text)
}

/// A line of chips after its title.
pub(in crate::shell) fn chip_row(title: &str, chips: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(72.0))
                .flex_none()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(title.to_string()),
        )
        .children(chips)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_ages() {
        assert_eq!(format_size(24_300_000_000), "24.3 GB");
        assert_eq!(format_size(700_000_000), "700 MB");
        assert_eq!(format_age(5.2), "5 h");
        assert_eq!(format_age(72.0), "3 days");
    }

    #[test]
    fn the_summary_says_what_sonarr_would_take() {
        assert_eq!(
            summary(0, 4, "Sonarr"),
            "4 releases found; Sonarr would reject all of them."
        );
        assert_eq!(summary(3, 0, "Sonarr"), "3 releases found.");
        assert_eq!(summary(1, 0, "Radarr"), "1 release found.");
        assert_eq!(
            summary(0, 1, "Radarr"),
            "1 release found; Radarr would reject it."
        );
        assert_eq!(
            summary(3, 4, "Sonarr"),
            "7 releases found: Sonarr would take 3 and reject 4."
        );
    }
}
