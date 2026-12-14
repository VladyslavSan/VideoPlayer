//! How a release list is arranged: the sort picked, starred indexers
//! first, the app's rejects shown or not, and one indexer or all.
//! The choices are remembered between lists and runs.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::arr::Release;

/// What a release list is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::shell) enum SortBy {
    /// As Sonarr or Radarr rank them for the quality profile.
    #[default]
    #[serde(rename = "sonarr")]
    App,
    Seeders,
    Size,
    /// Resolution, then source, regardless of the profile.
    Quality,
    /// Newest first.
    Age,
}

impl SortBy {
    pub(super) const ALL: [SortBy; 5] = [
        SortBy::App,
        SortBy::Seeders,
        SortBy::Size,
        SortBy::Quality,
        SortBy::Age,
    ];

    /// Its chip's label; `app` is "Sonarr" or "Radarr".
    pub(super) fn label(self, app: &str) -> String {
        match self {
            SortBy::App => format!("{app}'s order"),
            SortBy::Seeders => "Seeders".into(),
            SortBy::Size => "Size".into(),
            SortBy::Quality => "Quality".into(),
            SortBy::Age => "Age".into(),
        }
    }
}

/// How release lists are arranged, as saved.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub(in crate::shell) struct ReleaseChoices {
    pub sort: SortBy,
    /// Sorting by size puts the smallest first.
    pub smallest_first: bool,
    /// Indexers (by name) whose releases come before all others.
    pub starred: BTreeSet<String>,
    /// Lists the releases the app would reject too.
    pub show_rejected: bool,
}

impl ReleaseChoices {
    pub(in crate::shell) fn from_json(json: &str) -> Self {
        serde_json::from_str(json).unwrap_or_default()
    }

    pub(in crate::shell) fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Sorts by `sort`; picking Size again turns it around.
    pub(super) fn pick_sort(&mut self, sort: SortBy) {
        if sort == SortBy::Size && self.sort == SortBy::Size {
            self.smallest_first = !self.smallest_first;
        }
        self.sort = sort;
    }

    pub(super) fn toggle_star(&mut self, indexer: &str) {
        if !self.starred.remove(indexer) {
            self.starred.insert(indexer.to_string());
        }
    }

    /// The label of `sort`'s chip: Size says which way it goes.
    pub(super) fn sort_label(&self, sort: SortBy, app: &str) -> String {
        match sort {
            SortBy::Size if self.smallest_first => "Size ↑".into(),
            SortBy::Size => "Size ↓".into(),
            _ => sort.label(app),
        }
    }

    /// Whether `releases` are listed with the ones the app would reject:
    /// when asked, or when it would reject them all.
    fn lists_rejected(&self, releases: &[Release]) -> bool {
        self.show_rejected || !releases.iter().any(|r| r.approved)
    }

    fn compare(&self, a: &Release, b: &Release) -> Ordering {
        let by_app = || app_rank(a).cmp(&app_rank(b));
        let by_seeders = || b.seeders.unwrap_or(-1).cmp(&a.seeders.unwrap_or(-1));
        match self.sort {
            SortBy::App => by_app(),
            SortBy::Seeders => by_seeders().then_with(by_app),
            SortBy::Size if self.smallest_first => a.size.cmp(&b.size).then_with(by_app),
            SortBy::Size => b.size.cmp(&a.size).then_with(by_app),
            SortBy::Quality => (b.resolution(), b.source_rank())
                .cmp(&(a.resolution(), a.source_rank()))
                .then_with(by_seeders),
            SortBy::Age => {
                let age = |r: &Release| r.age_hours.unwrap_or(f64::INFINITY);
                age(a).total_cmp(&age(b)).then_with(by_app)
            }
        }
    }
}

/// The app's own ranking: the ones it would take first, by its weight.
fn app_rank(release: &Release) -> (bool, i64) {
    (
        !release.approved,
        release.release_weight.unwrap_or(i64::MAX),
    )
}

/// The releases listed, in order: starred indexers first, then as sorted.
/// `indexer`: only that indexer's.
pub(super) fn arrange<'a>(
    releases: &'a [Release],
    choices: &ReleaseChoices,
    indexer: Option<&str>,
) -> Vec<&'a Release> {
    let rejected = choices.lists_rejected(releases);
    let mut listed: Vec<&Release> = releases
        .iter()
        .filter(|r| rejected || r.approved)
        .filter(|r| indexer.is_none_or(|indexer| r.indexer == indexer))
        .collect();
    let starred = |r: &Release| choices.starred.contains(&r.indexer);
    listed.sort_by(|a, b| {
        starred(b)
            .cmp(&starred(a))
            .then_with(|| choices.compare(a, b))
    });
    listed
}

/// The indexers that found releases, with how many each found: the most
/// first. Stays put while the list is rearranged, starred or not.
pub(super) fn indexers(releases: &[Release]) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for release in releases.iter().filter(|r| !r.indexer.is_empty()) {
        match counts.iter_mut().find(|(name, _)| *name == release.indexer) {
            Some((_, count)) => *count += 1,
            None => counts.push((release.indexer.clone(), 1)),
        }
    }
    counts.sort_by(|(a, a_count), (b, b_count)| {
        b_count
            .cmp(a_count)
            .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });
    counts
}

/// An indexer's name without what Prowlarr adds: "UTOPIA (API) (Prowlarr)"
/// is "UTOPIA".
pub(in crate::shell) fn short_indexer(name: &str) -> &str {
    let mut short = name.trim();
    for added in [" (Prowlarr)", " (API)"] {
        short = short.strip_suffix(added).unwrap_or(short);
    }
    short
}

/// What the app itself would grab: the best release it would take.
pub(super) fn app_pick(releases: &[Release]) -> Option<&str> {
    releases
        .iter()
        .filter(|r| r.approved)
        .min_by_key(|r| app_rank(r))
        .map(|r| r.guid.as_str())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// What a test release is like.
    struct Spec {
        guid: &'static str,
        indexer: &'static str,
        approved: bool,
        /// Sonarr's weight: lower is better.
        weight: i64,
        seeders: i64,
        gb: u64,
        hours: f64,
        resolution: u64,
        source: &'static str,
    }

    fn release(spec: Spec) -> Release {
        serde_json::from_value(json!({
            "guid": spec.guid, "indexerId": 1, "indexer": spec.indexer, "title": spec.guid,
            "approved": spec.approved, "releaseWeight": spec.weight, "seeders": spec.seeders,
            "size": spec.gb * 1_000_000_000, "ageHours": spec.hours, "protocol": "torrent",
            "quality": {"quality": {"resolution": spec.resolution, "source": spec.source}},
        }))
        .unwrap()
    }

    const PICK: Spec = Spec {
        guid: "pick",
        indexer: "Nyaa",
        approved: true,
        weight: 1,
        seeders: 40,
        gb: 12,
        hours: 30.0,
        resolution: 1080,
        source: "web",
    };

    fn found() -> Vec<Release> {
        vec![
            release(PICK),
            release(Spec {
                guid: "big",
                indexer: "Utopia",
                weight: 2,
                seeders: 5,
                gb: 60,
                hours: 200.0,
                resolution: 2160,
                source: "blurayRaw",
                ..PICK
            }),
            release(Spec {
                guid: "fresh",
                weight: 3,
                seeders: 90,
                gb: 3,
                hours: 2.0,
                resolution: 720,
                source: "webRip",
                ..PICK
            }),
            release(Spec {
                guid: "refused",
                indexer: "Utopia",
                approved: false,
                weight: 4,
                seeders: 300,
                gb: 25,
                hours: 10.0,
                resolution: 2160,
                ..PICK
            }),
        ]
    }

    fn order(releases: Vec<&Release>) -> Vec<&str> {
        releases.into_iter().map(|r| r.guid.as_str()).collect()
    }

    #[test]
    fn each_sort_orders_the_releases_sonarr_would_take() {
        let releases = found();
        let mut choices = ReleaseChoices::default();
        let sorted = |choices: &ReleaseChoices| order(arrange(&releases, choices, None));
        assert_eq!(sorted(&choices), ["pick", "big", "fresh"]);
        choices.pick_sort(SortBy::Seeders);
        assert_eq!(sorted(&choices), ["fresh", "pick", "big"]);
        choices.pick_sort(SortBy::Size);
        assert_eq!(sorted(&choices), ["big", "pick", "fresh"]);
        choices.pick_sort(SortBy::Size);
        assert_eq!(sorted(&choices), ["fresh", "pick", "big"]);
        choices.pick_sort(SortBy::Quality);
        assert_eq!(sorted(&choices), ["big", "pick", "fresh"]);
        choices.pick_sort(SortBy::Age);
        assert_eq!(sorted(&choices), ["fresh", "pick", "big"]);
    }

    #[test]
    fn picking_size_again_turns_it_around() {
        let mut choices = ReleaseChoices::default();
        choices.pick_sort(SortBy::Size);
        assert_eq!(choices.sort_label(SortBy::Size, "Sonarr"), "Size ↓");
        choices.pick_sort(SortBy::Size);
        assert_eq!(choices.sort_label(SortBy::Size, "Sonarr"), "Size ↑");
        // Another sort keeps the direction for when Size is picked again.
        choices.pick_sort(SortBy::Age);
        assert!(choices.smallest_first);
    }

    #[test]
    fn starred_indexers_come_first() {
        let releases = found();
        let mut choices = ReleaseChoices::default();
        choices.toggle_star("Utopia");
        assert_eq!(
            order(arrange(&releases, &choices, None)),
            ["big", "pick", "fresh"]
        );
        choices.toggle_star("Utopia");
        assert!(choices.starred.is_empty());
    }

    #[test]
    fn rejected_releases_are_listed_when_asked_or_when_all_are() {
        let releases = found();
        let mut choices = ReleaseChoices {
            show_rejected: true,
            ..ReleaseChoices::default()
        };
        choices.pick_sort(SortBy::Seeders);
        assert_eq!(
            order(arrange(&releases, &choices, None)),
            ["refused", "fresh", "pick", "big"]
        );
        let all_refused = vec![release(Spec {
            guid: "x",
            approved: false,
            ..PICK
        })];
        let hiding = ReleaseChoices::default();
        assert_eq!(order(arrange(&all_refused, &hiding, None)), ["x"]);
    }

    #[test]
    fn indexers_are_listed_by_how_many_they_found() {
        let mut releases = found();
        releases.push(release(Spec {
            guid: "lower",
            indexer: "nyaa",
            ..PICK
        }));
        let names = indexers(&releases);
        let expected: Vec<(String, usize)> =
            vec![("Nyaa".into(), 2), ("Utopia".into(), 2), ("nyaa".into(), 1)];
        assert_eq!(names, expected);
    }

    #[test]
    fn one_indexer_can_be_picked() {
        let releases = found();
        let choices = ReleaseChoices::default();
        assert_eq!(
            order(arrange(&releases, &choices, Some("Nyaa"))),
            ["pick", "fresh"]
        );
    }

    #[test]
    fn indexer_names_lose_what_prowlarr_adds() {
        assert_eq!(short_indexer("UTOPIA (API) (Prowlarr)"), "UTOPIA");
        assert_eq!(short_indexer("Nyaa.si (Prowlarr)"), "Nyaa.si");
        assert_eq!(short_indexer("Toloka.to"), "Toloka.to");
    }

    #[test]
    fn sonarr_s_pick_is_its_best_approved_release() {
        let mut releases = found();
        assert_eq!(app_pick(&releases), Some("pick"));
        releases.reverse();
        assert_eq!(app_pick(&releases), Some("pick"));
        releases.retain(|r| !r.approved);
        assert_eq!(app_pick(&releases), None);
    }

    #[test]
    fn the_choices_are_saved_and_read_back() {
        let mut choices = ReleaseChoices::default();
        choices.pick_sort(SortBy::Quality);
        choices.toggle_star("Utopia");
        choices.show_rejected = true;
        assert_eq!(ReleaseChoices::from_json(&choices.to_json()), choices);
        assert_eq!(ReleaseChoices::from_json("{}"), ReleaseChoices::default());
        assert_eq!(ReleaseChoices::from_json("junk"), ReleaseChoices::default());
    }
}
