//! Choosing a release yourself, like Sonarr's interactive search: what the
//! indexers offer for a season, sorted as picked (starred indexers first),
//! Sonarr's own pick marked, its rejects listed or not, and a Download each.

use std::collections::HashMap;
use std::time::Instant;

use gpui::{
    Animation, AnimationExt as _, AnyElement, ClickEvent, Context, Div, FontWeight, SharedString,
    div, prelude::*, px, rgb, rgba,
};

use super::release_order::{self, ReleaseChoices, SortBy};
use super::{Answer, Drawing, Request, SeasonKey, Shows, State};
use crate::arr::Release;
use crate::motion::{self, APPEAR};
use crate::shell::page_motion::Motion;
use crate::shell::preferences::Preferences;
use crate::shell::{ACCENT, ERROR, MUTED, TEXT, widgets};

/// Longest list drawn at once.
const SHOWN: usize = 50;
/// How faint a release Sonarr would reject is drawn.
const REJECTED_OPACITY: f32 = 0.6;

#[derive(Clone)]
enum ReleaseList {
    Searching,
    Ready(Vec<Release>),
    Failed(SharedString),
}

/// A season's open release list.
#[derive(Clone)]
pub(super) struct ReleasePanel {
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
}

impl ReleasePanel {
    /// The releases listed, in order; empty while there are none.
    fn arranged<'a>(&'a self, choices: &ReleaseChoices) -> Vec<&'a Release> {
        match &self.list {
            ReleaseList::Ready(releases) => {
                release_order::arrange(releases, choices, self.indexer.as_deref())
            }
            _ => Vec::new(),
        }
    }
}

/// How the release lists were arranged before a change: they fade from
/// that to how they are now.
#[derive(Clone)]
pub(super) struct Rearranged {
    at: Instant,
    /// Which change this was, to key its fades.
    change: u64,
    choices: ReleaseChoices,
    panels: HashMap<SeasonKey, Before>,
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
        facts.push(release_order::short_indexer(&release.indexer).to_string());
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

/// How many releases were found, and what Sonarr makes of them.
fn summary(approved: usize, rejected: usize) -> String {
    match (approved, rejected) {
        (0, n) => format!("{n} releases found; Sonarr would reject all of them."),
        (a, 0) => format!("{a} releases found."),
        (a, n) => format!(
            "{} releases found: Sonarr would take {a} and reject {n}.",
            a + n
        ),
    }
}

impl Shows {
    /// Opens the season's release list (searching the indexers), or
    /// closes it.
    pub(super) fn toggle_releases(&mut self, show: String, season: u32, cx: &mut Context<Self>) {
        let key = SeasonKey { show, season };
        if let Some(panel) = self.state_mut().panels.get_mut(&key) {
            if panel.closing.take().is_none() {
                if motion::enabled() {
                    panel.closing = Some(Instant::now());
                    self.remove_once_faded(key, cx);
                } else {
                    self.state_mut().panels.remove(&key);
                }
            }
            cx.notify();
            return;
        }
        let Some((client, _)) = self.sonarr_for(&key.show, cx) else {
            return;
        };
        let Some(Answer::Ready(found)) = self.state.answers.get(&key.show) else {
            return;
        };
        let series = found.series;
        let opened = self.next_change();
        self.state_mut().panels.insert(
            key.clone(),
            ReleasePanel {
                list: ReleaseList::Searching,
                indexer: None,
                opened,
                closing: None,
                grabbing: None,
                grabbed: Vec::new(),
                error: None,
            },
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.season_releases(series, season) })
                .await;
            this.update(cx, |this, cx| {
                // Closed while searching: nothing to show.
                let Some(panel) = this.state_mut().panels.get_mut(&key) else {
                    return;
                };
                panel.list = match result {
                    Ok(releases) => ReleaseList::Ready(releases),
                    Err(e) => {
                        eprintln!("[sonarr] releases for {} season {season}: {e:#}", key.show);
                        ReleaseList::Failed(format!("Couldn't search: {e:#}").into())
                    }
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Forgets a closed list once it has faded away, unless it was opened
    /// again meanwhile.
    fn remove_once_faded(&mut self, key: SeasonKey, cx: &mut Context<Self>) {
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

    /// Sends the release with this `guid`, from the season's open list, to
    /// the download client.
    fn grab_release(&mut self, key: SeasonKey, guid: String, cx: &mut Context<Self>) {
        let Some((client, _)) = self.sonarr_for(&key.show, cx) else {
            return;
        };
        let Some(panel) = self.state_mut().panels.get_mut(&key) else {
            return;
        };
        let ReleaseList::Ready(releases) = &panel.list else {
            return;
        };
        let Some(release) = releases.iter().find(|r| r.guid == guid).cloned() else {
            return;
        };
        panel.grabbing = Some(guid.clone());
        panel.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.grab(&release) })
                .await;
            this.update(cx, |this, cx| {
                if let Some(panel) = this.state_mut().panels.get_mut(&key) {
                    panel.grabbing = None;
                    match &result {
                        Ok(()) => panel.grabbed.push(guid.clone()),
                        Err(e) => {
                            panel.error = Some(format!("Sonarr couldn't send it: {e:#}").into())
                        }
                    }
                }
                if result.is_ok() {
                    let (show, season) = (key.show.clone(), key.season);
                    eprintln!("[sonarr] {show} season {season}: sent a chosen release");
                    let grabbed = Request::Grabbed(Instant::now());
                    this.state_mut().requests.insert(key, grabbed);
                    // Follows the download from Sonarr's queue.
                    this.ask(show, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Changes how the lists are arranged, so they fade from how they were
    /// to how they are now; saves the choices if they changed.
    fn rearrange(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut State)) {
        let choices = self.state.release_choices.clone();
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
        if state.release_choices != choices {
            Preferences::of(&self.db).set_release_choices(&self.state.release_choices);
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
        self.rearrange(cx, |state| state.release_choices.pick_sort(sort));
    }

    fn toggle_star(&mut self, indexer: String, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| state.release_choices.toggle_star(&indexer));
    }

    fn toggle_rejected(&mut self, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| {
            let choices = &mut state.release_choices;
            choices.show_rejected = !choices.show_rejected;
        });
    }

    /// Lists only `indexer`'s releases in a season's list (None: all).
    fn pick_indexer(&mut self, key: SeasonKey, indexer: Option<String>, cx: &mut Context<Self>) {
        self.rearrange(cx, |state| {
            if let Some(panel) = state.panels.get_mut(&key) {
                panel.indexer = indexer;
            }
        });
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

impl Drawing {
    /// Whether the season's release list is open (and not closing).
    pub(super) fn is_choosing(&self, show: &str, season: u32) -> bool {
        let key = SeasonKey {
            show: show.to_string(),
            season,
        };
        self.state
            .panels
            .get(&key)
            .is_some_and(|panel| panel.closing.is_none())
    }

    /// The release list under a season's line, while open or closing:
    /// it fades in, and out again when closed.
    pub(super) fn release_panel<V: 'static>(
        &self,
        show: &str,
        season: u32,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Option<AnyElement> {
        let key = SeasonKey {
            show: show.to_string(),
            season,
        };
        let panel = self.state.panels.get(&key)?;
        let opened = panel.opened;
        let searching = move || {
            note(
                format!("Searching your indexers for season {season}… this can take a minute."),
                MUTED,
            )
        };
        let searching_id = format!("releases-searching-{opened}");
        let found_id = format!("releases-found-{opened}");
        let content = match &panel.list {
            ReleaseList::Searching => motion.waiting(searching_id, searching()),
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
                note("The indexers found nothing for this season.".into(), MUTED),
            ),
            ReleaseList::Ready(releases) => {
                let open = OpenList {
                    drawing: self,
                    key: &key,
                    panel,
                    releases,
                    motion,
                    recent: Rearranged::recent(self.state.rearranged.as_ref()),
                };
                let list = div().flex().flex_col().gap_2().children(open.draw(cx));
                motion.arriving_over(searching_id, searching(), found_id, list)
            }
        };
        let panel_box = div().pl(px(24.0)).child(content);
        Some(motion.fading_out(panel.closing, panel_box))
    }
}

/// Where a release stands with Sonarr.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rank {
    /// What Sonarr itself would grab.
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
    key: &'a SeasonKey,
    panel: &'a ReleasePanel,
    releases: &'a [Release],
    motion: &'a Motion,
    /// The last rearranging, while it fades.
    recent: Option<&'a Rearranged>,
}

impl OpenList<'_> {
    fn choices(&self) -> &ReleaseChoices {
        &self.drawing.state.release_choices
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
        let mut children = vec![
            note(summary(approved, rejected), MUTED).into_any_element(),
            self.sort_chips(cx),
            self.indexer_chips(cx),
        ];
        if let Some(error) = &self.panel.error {
            children.push(note(error.to_string(), ERROR).into_any_element());
        }
        children.push(self.rows(cx));
        children
    }

    /// The releases listed, crossfading from how they were listed before.
    fn rows<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let listed = self.panel.arranged(self.choices());
        // Empty only when one indexer is picked and Sonarr rejects all of its.
        let now = if listed.is_empty() {
            let why = "Sonarr would reject all of these; switch on Rejected to list them.";
            div().child(note(why.into(), MUTED))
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
        let pick = release_order::sonarr_pick(self.releases);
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

    /// Sort by…, and the Rejected switch when Sonarr rejects some.
    fn sort_chips<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let choices = self.choices();
        let season = self.key.season;
        let mut chips: Vec<AnyElement> = SortBy::ALL
            .into_iter()
            .map(|sort| {
                let id = format!("release-sort-{sort:?}-{season}");
                let label = self.motion.changing_text(
                    format!("{id}-label"),
                    choices.sort_label(sort),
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
                let shows = self.drawing.shows.clone();
                chip.draw(self.motion)
                    .id(SharedString::from(id))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        shows.update(cx, |shows, cx| shows.pick_sort(sort, cx));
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

    /// The switch that lists the releases Sonarr would reject too.
    fn rejected_chip<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let id = format!("release-rejected-{}", self.key.season);
        let chip = Chip {
            id: id.clone().into(),
            content: div().px_3().py_1().child("Rejected").into_any_element(),
            on: self.choices().show_rejected,
            was: self.recent.map(|change| ChipWas {
                on: change.choices.show_rejected,
                change: change.change,
            }),
        };
        let shows = self.drawing.shows.clone();
        chip.draw(self.motion)
            .id(SharedString::from(id))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                shows.update(cx, |shows, cx| shows.toggle_rejected(cx));
            }))
            .into_any_element()
    }

    /// All, then each indexer with its count: a click lists only its
    /// releases, its star keeps its releases first.
    fn indexer_chips<V: 'static>(&self, cx: &mut Context<V>) -> AnyElement {
        let indexers = release_order::indexers(self.releases);
        let mut chips = vec![self.all_chip(self.releases.len(), cx)];
        for (name, count) in indexers {
            chips.push(self.indexer_chip(name, count, cx));
        }
        chip_row("Indexers", chips)
    }

    /// The chip listing every indexer's releases.
    fn all_chip<V: 'static>(&self, found: usize, cx: &mut Context<V>) -> AnyElement {
        let id = format!("release-indexer-all-{}", self.key.season);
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
        let (shows, key) = (self.drawing.shows.clone(), self.key.clone());
        chip.draw(self.motion)
            .id(SharedString::from(id))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                let key = key.clone();
                shows.update(cx, |shows, cx| shows.pick_indexer(key, None, cx));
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
        let id = format!("release-indexer-{name}-{}", self.key.season);
        let star = self.star(&name, &id, cx);
        let text = format!("{} {count}", release_order::short_indexer(&name));
        let (shows, key, pick_name) = (self.drawing.shows.clone(), self.key.clone(), name.clone());
        let label = div()
            .id(SharedString::from(format!("{id}-pick")))
            .pr_3()
            .py_1()
            .cursor_pointer()
            .child(text)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                let (key, name) = (key.clone(), Some(pick_name.clone()));
                shows.update(cx, |shows, cx| shows.pick_indexer(key, name, cx));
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
        let (shows, name) = (self.drawing.shows.clone(), name.to_string());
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
                shows.update(cx, |shows, cx| shows.toggle_star(name, cx));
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
            let (shows, key) = (self.drawing.shows.clone(), self.key.clone());
            let guid = release.guid.clone();
            let button = widgets::button(
                SharedString::from(format!("{prefix}grab-{}", release.guid)),
                "Download",
                cx,
                move |_, _, cx| {
                    let (key, guid) = (key.clone(), guid.clone());
                    shows.update(cx, |shows, cx| shows.grab_release(key, guid, cx));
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

    fn row<V: 'static>(
        &self,
        release: &Release,
        rank: Rank,
        layer: Layer,
        cx: &mut Context<V>,
    ) -> AnyElement {
        let pick = rank == Rank::Pick;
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
                    .child("Sonarr's pick")
            }))
            .child(
                div()
                    .min_w(px(0.0))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .truncate()
                    .child(release.title.clone()),
            );
        let about = div()
            .flex()
            .flex_col()
            .gap_1()
            .flex_1()
            .min_w(px(0.0))
            .child(title)
            .child(div().text_xs().text_color(rgb(MUTED)).child(facts(release)))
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
            summary(0, 4),
            "4 releases found; Sonarr would reject all of them."
        );
        assert_eq!(summary(3, 0), "3 releases found.");
        assert_eq!(
            summary(3, 4),
            "7 releases found: Sonarr would take 3 and reject 4."
        );
    }
}
