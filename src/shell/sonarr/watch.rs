//! Watching a season until it's complete: told when its last episode
//! airs, then when a season pack is out (and when one is on a preferred
//! indexer), and reminded each day after, until the watch is stopped or
//! the season downloaded. Plain rules here; `Shows` asks Sonarr.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::arr::{self, Release};
use crate::notify::Notice;
use crate::shell::releases::short_indexer;

/// How often a finished season is brought up again.
const REMIND_EVERY: i64 = 24 * 60 * 60;
/// A check this much early still counts as due: the clock that wakes
/// them runs hourly and drifts.
const EARLY: i64 = 5 * 60;

/// How often each watched season is checked: Sonarr asked whether it's
/// over and, once it is, its indexers searched for packs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::shell) enum CheckEvery {
    Hour,
    SixHours,
    #[default]
    Day,
}

impl CheckEvery {
    pub(in crate::shell) const ALL: [Self; 3] = [Self::Hour, Self::SixHours, Self::Day];

    pub(in crate::shell) fn label(self) -> &'static str {
        match self {
            Self::Hour => "Every hour",
            Self::SixHours => "Every 6 hours",
            Self::Day => "Every day",
        }
    }

    /// Whether a check is due, this long (in seconds) after the last.
    pub(in crate::shell) fn due(self, since: i64) -> bool {
        since >= self.seconds() - EARLY
    }

    fn seconds(self) -> i64 {
        let hours = match self {
            Self::Hour => 1,
            Self::SixHours => 6,
            Self::Day => 24,
        };
        hours * 60 * 60
    }

    /// How it's saved.
    pub(in crate::shell) fn setting(self) -> &'static str {
        match self {
            Self::Hour => "hour",
            Self::SixHours => "6 hours",
            Self::Day => "day",
        }
    }

    pub(in crate::shell) fn from_setting(saved: &str) -> Self {
        let found = Self::ALL.into_iter().find(|every| every.setting() == saved);
        found.unwrap_or_default()
    }
}

/// A season being watched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::shell) struct SeasonWatch {
    /// The show's name here: a library show's, or [`super::tracked_show`]'s.
    pub show: String,
    pub title: String,
    pub server: i64,
    /// The show's Sonarr id.
    pub series: i64,
    pub season: u32,
    /// Indexers (Sonarr's names) whose packs are worth waiting for.
    #[serde(default)]
    pub preferred: BTreeSet<String>,
    #[serde(default)]
    pub heard: Heard,
    /// When the season was last brought up (Unix seconds).
    #[serde(default)]
    pub told: Option<i64>,
    /// When Sonarr was last asked about it.
    #[serde(default)]
    pub checked: Option<i64>,
}

/// What's been found out about a watched season so far.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(in crate::shell) struct Heard {
    /// When the last episode airs or aired, if dated.
    #[serde(default)]
    pub last_airs: Option<i64>,
    /// When the last episode aired, once the season is over.
    pub finished: Option<i64>,
    /// Indexers with a season pack, as of the last search.
    pub packs: BTreeSet<String>,
}

/// What a check of the season found.
#[derive(Debug, Clone, Default)]
pub(super) struct News {
    /// Every episode is downloaded, and the season is over: the watch ends.
    pub downloaded: bool,
    pub last_airs: Option<i64>,
    pub finished: Option<i64>,
    /// Indexers with a season pack, if the indexers were searched.
    pub packs: Option<BTreeSet<String>>,
}

/// How far a watched season has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    Airing,
    Finished,
    /// A season pack is out, but not on a preferred indexer.
    Pack,
    /// A season pack is out on a preferred indexer, or anywhere if none is.
    Wanted,
}

/// The indexers offering a season pack among `releases`.
pub(super) fn pack_indexers(releases: &[Release]) -> BTreeSet<String> {
    let packs = releases.iter().filter(|r| r.full_season);
    packs.map(|r| r.indexer.clone()).collect()
}

impl SeasonWatch {
    pub(super) fn stage(&self) -> Stage {
        if self.heard.finished.is_none() {
            Stage::Airing
        } else if self.heard.packs.is_empty() {
            Stage::Finished
        } else if self.preferred.is_empty() || !self.preferred_packs().is_empty() {
            Stage::Wanted
        } else {
            Stage::Pack
        }
    }

    /// The preferred indexers with a pack.
    fn preferred_packs(&self) -> BTreeSet<&String> {
        self.heard.packs.intersection(&self.preferred).collect()
    }

    /// Whether it's time (as of `now`) to ask Sonarr about it again.
    pub(super) fn check_due(&self, now: i64, every: CheckEvery) -> bool {
        self.checked.is_none_or(|at| every.due(now - at))
    }

    /// Whether a check searches the indexers: the season is over, and no
    /// pack it waits for has been found.
    pub(super) fn needs_search(&self) -> bool {
        self.heard.finished.is_some() && self.stage() != Stage::Wanted
    }

    /// Takes in what a check found (as of `now`); what to tell, if
    /// anything: news, or a reminder once a day after the season is over.
    pub(super) fn hear(&mut self, news: News, now: i64) -> Option<Notice> {
        let before = self.stage();
        self.heard.last_airs = news.last_airs.or(self.heard.last_airs);
        if news.finished.is_some() {
            self.heard.finished = news.finished;
        }
        if let Some(packs) = news.packs {
            self.heard.packs = packs;
        }
        self.checked = Some(now);
        let stage = self.stage();
        let reminder = self.told.is_some_and(|at| now - at >= REMIND_EVERY);
        if stage == Stage::Airing || (stage <= before && !reminder) {
            return None;
        }
        self.told = Some(now);
        Some(self.notice())
    }

    /// What a notification says of the season as it is.
    pub(super) fn notice(&self) -> Notice {
        let (title, season) = (&self.title, self.season);
        let preferred = self.preferred_packs();
        let (heading, body) = match self.stage() {
            Stage::Airing => (
                format!("{title}: season {season} is still airing"),
                "You'll hear when its last episode is out.".to_string(),
            ),
            Stage::Finished => (
                format!("{title}: season {season} has finished airing"),
                "No season pack on the indexers yet.".to_string(),
            ),
            Stage::Pack => (
                format!("{title}: season {season} is out as a season pack"),
                format!(
                    "On {}. Not on {} yet.",
                    indexer_names(self.heard.packs.iter()),
                    indexer_names(self.preferred.iter())
                ),
            ),
            Stage::Wanted if !preferred.is_empty() => (
                format!(
                    "{title}: season {season} is out on {}",
                    indexer_names(preferred.iter().copied())
                ),
                "A season pack is ready to download.".to_string(),
            ),
            Stage::Wanted => (
                format!("{title}: season {season} is out as a season pack"),
                format!("On {}.", indexer_names(self.heard.packs.iter())),
            ),
        };
        Notice {
            title: heading,
            body,
        }
    }

    /// The last notification, as the watch ends with the season downloaded.
    pub(super) fn done_notice(&self) -> Notice {
        Notice {
            title: format!("{}: season {} is downloaded", self.title, self.season),
            body: "No more reminders about it.".to_string(),
        }
    }

    /// The line under the season's row: what's known, and what's next.
    pub(super) fn status(&self) -> String {
        let finished = self
            .heard
            .finished
            .map(|at| format!("Finished airing {}", arr::format_date(at)))
            .unwrap_or_default();
        let preferred = self.preferred_packs();
        match self.stage() {
            Stage::Airing => {
                let when = self
                    .heard
                    .last_airs
                    .map(|at| format!(" ({})", arr::format_date(at)))
                    .unwrap_or_default();
                format!(
                    "Watching: you'll hear when the last episode airs{when}, then when a season \
                     pack is out."
                )
            }
            Stage::Finished => format!("{finished}. No season pack on the indexers yet."),
            Stage::Pack => format!(
                "{finished}. Season pack on {}; not on {} yet.",
                indexer_names(self.heard.packs.iter()),
                indexer_names(self.preferred.iter())
            ),
            Stage::Wanted if !preferred.is_empty() => format!(
                "{finished}. Season pack on {}, ready to download.",
                indexer_names(preferred.iter().copied())
            ),
            Stage::Wanted => format!(
                "{finished}. Season pack on {}.",
                indexer_names(self.heard.packs.iter())
            ),
        }
    }
}

/// "UTOPIA, TorrentLeech": indexers by their short names.
pub(in crate::shell) fn indexer_names<'a>(indexers: impl Iterator<Item = &'a String>) -> String {
    let names: Vec<&str> = indexers.map(|name| short_indexer(name)).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 60 * 60;
    const UTOPIA: &str = "UTOPIA (API) (Prowlarr)";
    const LEECH: &str = "TorrentLeech (Prowlarr)";

    fn watch(preferred: &[&str]) -> SeasonWatch {
        SeasonWatch {
            show: "Dexter".into(),
            title: "Dexter".into(),
            server: 1,
            series: 7,
            season: 2,
            preferred: preferred.iter().map(|s| s.to_string()).collect(),
            heard: Heard::default(),
            told: None,
            checked: None,
        }
    }

    fn packs(on: &[&str]) -> News {
        News {
            packs: Some(on.iter().map(|s| s.to_string()).collect()),
            ..News::default()
        }
    }

    #[test]
    fn tells_at_the_finale_then_at_a_pack_on_a_preferred_indexer() {
        let mut watch = watch(&[UTOPIA]);
        assert_eq!(watch.hear(News::default(), 0), None);
        assert!(!watch.needs_search());
        let finished = News {
            finished: Some(10),
            ..News::default()
        };
        let told = watch.hear(finished, HOUR).unwrap();
        assert_eq!(told.title, "Dexter: season 2 has finished airing");
        assert!(watch.needs_search());
        let told = watch.hear(packs(&[LEECH]), 2 * HOUR).unwrap();
        assert_eq!(told.body, "On TorrentLeech. Not on UTOPIA yet.");
        // The same packs again say nothing new.
        assert_eq!(watch.hear(packs(&[LEECH]), 5 * HOUR), None);
        assert_eq!(
            watch.status(),
            "Finished airing 1 Jan 1970. Season pack on TorrentLeech; not on UTOPIA yet."
        );
        let told = watch.hear(packs(&[LEECH, UTOPIA]), 8 * HOUR).unwrap();
        assert_eq!(told.title, "Dexter: season 2 is out on UTOPIA");
        // Found what it waits for: no more searching, but daily reminders.
        assert!(!watch.needs_search());
        assert_eq!(watch.hear(News::default(), 20 * HOUR), None);
        let reminder = watch.hear(News::default(), 32 * HOUR).unwrap();
        assert_eq!(reminder, told);
    }

    #[test]
    fn checks_come_as_often_as_chosen() {
        let mut watch = watch(&[]);
        assert!(watch.check_due(0, CheckEvery::Day));
        watch.hear(News::default(), 0);
        assert!(!watch.check_due(6 * HOUR, CheckEvery::Day));
        assert!(watch.check_due(6 * HOUR, CheckEvery::SixHours));
        // The hourly clock may wake a little early.
        assert!(watch.check_due(24 * HOUR - 60, CheckEvery::Day));
        for every in CheckEvery::ALL {
            assert_eq!(CheckEvery::from_setting(every.setting()), every);
        }
        assert_eq!(CheckEvery::from_setting("weekly"), CheckEvery::Day);
    }

    #[test]
    fn a_downloaded_season_says_so_once_more() {
        let told = watch(&[]).done_notice();
        assert_eq!(told.title, "Dexter: season 2 is downloaded");
        assert_eq!(told.body, "No more reminders about it.");
    }

    #[test]
    fn without_a_preferred_indexer_any_pack_will_do() {
        let mut watch = watch(&[]);
        watch.heard.finished = Some(10);
        let told = watch.hear(packs(&[LEECH]), HOUR).unwrap();
        assert_eq!(told.body, "On TorrentLeech.");
        assert_eq!(watch.stage(), Stage::Wanted);
    }

    #[test]
    fn an_airing_season_is_never_brought_up() {
        let mut watch = watch(&[]);
        watch.told = Some(0);
        let news = News {
            last_airs: Some(1_798_848_000),
            ..News::default()
        };
        assert_eq!(watch.hear(news, 100 * HOUR), None);
        assert_eq!(
            watch.status(),
            "Watching: you'll hear when the last episode airs (2 Jan 2027), then when a season \
             pack is out."
        );
    }

    #[test]
    fn watches_survive_being_saved() {
        let mut watch = watch(&[UTOPIA]);
        watch.heard.packs.insert(LEECH.into());
        let json = serde_json::to_string(&vec![watch.clone()]).unwrap();
        let back: Vec<SeasonWatch> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, vec![watch]);
    }
}
