//! Watching a movie until it's out: told when it comes out to watch at
//! home, then when a release made for home (WEB or Blu-ray, not filmed in
//! a cinema) is on the indexers, and on a preferred one, and reminded each
//! day after, until the watch is stopped or the movie downloaded. Plain
//! rules here; `Movies` asks Radarr.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::arr::{self, Release};
use crate::notify::Notice;
use crate::shell::sonarr::{CheckEvery, indexer_names};

/// How often a movie that's out is brought up again.
const REMIND_EVERY: i64 = 24 * 60 * 60;

/// A movie being watched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(in crate::shell) struct MovieWatch {
    pub title: String,
    pub server: i64,
    /// Its Radarr id.
    pub movie: i64,
    /// Indexers (Radarr's names) whose releases are worth waiting for.
    #[serde(default)]
    pub preferred: BTreeSet<String>,
    #[serde(default)]
    pub heard: Heard,
    /// When it was last brought up (Unix seconds).
    #[serde(default)]
    pub told: Option<i64>,
    /// When Radarr was last asked about it.
    #[serde(default)]
    pub checked: Option<i64>,
}

/// What's been found out about a watched movie so far.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(in crate::shell) struct Heard {
    /// When it's in cinemas, if dated.
    #[serde(default)]
    pub in_cinemas: Option<i64>,
    /// When it comes out to watch at home, if dated.
    #[serde(default)]
    pub home_release: Option<i64>,
    /// When it came out, once Radarr counts it out.
    #[serde(default)]
    pub out: Option<i64>,
    /// Indexers with a release made for home, as of the last search.
    #[serde(default)]
    pub releases: BTreeSet<String>,
}

/// What a check of the movie found.
#[derive(Debug, Clone, Default)]
pub(super) struct News {
    /// It's downloaded: the watch ends.
    pub downloaded: bool,
    pub in_cinemas: Option<i64>,
    pub home_release: Option<i64>,
    /// When it came out, if it's out.
    pub out: Option<i64>,
    /// Indexers with a release made for home, if the indexers were searched.
    pub releases: Option<BTreeSet<String>>,
}

/// How far a watched movie has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stage {
    Coming,
    Out,
    /// A release is out, but not on a preferred indexer.
    Release,
    /// A release is out on a preferred indexer, or anywhere if none is.
    Wanted,
}

/// The indexers offering a release made for home among `releases`.
pub(super) fn release_indexers(releases: &[Release]) -> BTreeSet<String> {
    let home = releases.iter().filter(|r| r.home_release());
    home.map(|r| r.indexer.clone()).collect()
}

impl MovieWatch {
    pub(super) fn stage(&self) -> Stage {
        if self.heard.releases.is_empty() {
            if self.heard.out.is_some() {
                Stage::Out
            } else {
                Stage::Coming
            }
        } else if self.preferred.is_empty() || !self.preferred_releases().is_empty() {
            Stage::Wanted
        } else {
            Stage::Release
        }
    }

    /// The preferred indexers with a release.
    fn preferred_releases(&self) -> BTreeSet<&String> {
        self.heard.releases.intersection(&self.preferred).collect()
    }

    /// Whether it's time (as of `now`) to ask Radarr about it again.
    pub(super) fn check_due(&self, now: i64, every: CheckEvery) -> bool {
        self.checked.is_none_or(|at| every.due(now - at))
    }

    /// Whether a check (as of `now`) searches the indexers: the movie is
    /// out, or in cinemas (a release for home may come early), and no
    /// release it waits for has been found.
    pub(super) fn needs_search(&self, now: i64) -> bool {
        let showing = self.heard.in_cinemas.is_some_and(|at| at <= now);
        (self.heard.out.is_some() || showing) && self.stage() != Stage::Wanted
    }

    /// Takes in what a check found (as of `now`); what to tell, if
    /// anything: news, or a reminder once a day after it's out.
    pub(super) fn hear(&mut self, news: News, now: i64) -> Option<Notice> {
        let before = self.stage();
        let heard = &mut self.heard;
        heard.in_cinemas = news.in_cinemas.or(heard.in_cinemas);
        heard.home_release = news.home_release.or(heard.home_release);
        heard.out = heard.out.or(news.out);
        if let Some(releases) = news.releases {
            heard.releases = releases;
        }
        self.checked = Some(now);
        let stage = self.stage();
        let reminder = self.told.is_some_and(|at| now - at >= REMIND_EVERY);
        if stage == Stage::Coming || (stage <= before && !reminder) {
            return None;
        }
        self.told = Some(now);
        Some(self.notice())
    }

    /// What a notification says of the movie as it is.
    pub(super) fn notice(&self) -> Notice {
        let title = &self.title;
        let preferred = self.preferred_releases();
        let releases = indexer_names(self.heard.releases.iter());
        let (heading, body) = match self.stage() {
            Stage::Coming => (
                format!("{title} isn't out yet"),
                "You'll hear when it's out.".to_string(),
            ),
            Stage::Out => (
                format!("{title} is out"),
                "No WEB or Blu-ray release on the indexers yet.".to_string(),
            ),
            Stage::Release => (
                format!("{title}: a release is out"),
                format!(
                    "On {releases}. Not on {} yet.",
                    indexer_names(self.preferred.iter())
                ),
            ),
            Stage::Wanted if !preferred.is_empty() => (
                format!(
                    "{title} is out on {}",
                    indexer_names(preferred.iter().copied())
                ),
                "A release is ready to download.".to_string(),
            ),
            Stage::Wanted => (
                format!("{title}: a release is out"),
                format!("On {releases}."),
            ),
        };
        Notice {
            title: heading,
            body,
        }
    }

    /// The last notification, as the watch ends with the movie downloaded.
    pub(super) fn done_notice(&self) -> Notice {
        Notice {
            title: format!("{} is downloaded", self.title),
            body: "No more reminders about it.".to_string(),
        }
    }

    /// What's known, and what's next.
    pub(in crate::shell) fn status(&self) -> String {
        let out = self
            .heard
            .out
            .map(|at| format!("Out {}. ", arr::format_date(at)))
            .unwrap_or_default();
        let preferred = self.preferred_releases();
        let releases = indexer_names(self.heard.releases.iter());
        match self.stage() {
            Stage::Coming => {
                let when = self
                    .heard
                    .home_release
                    .map(|at| format!(" ({})", arr::format_date(at)))
                    .unwrap_or_default();
                let cinemas = self
                    .heard
                    .in_cinemas
                    .map(|at| format!("In cinemas {}. ", arr::format_date(at)))
                    .unwrap_or_default();
                format!(
                    "{cinemas}Watching: you'll hear when it's out{when}, then when a WEB or \
                     Blu-ray release is on the indexers."
                )
            }
            Stage::Out => format!("{out}No WEB or Blu-ray release on the indexers yet."),
            Stage::Release => format!(
                "{out}Release on {releases}; not on {} yet.",
                indexer_names(self.preferred.iter())
            ),
            Stage::Wanted if !preferred.is_empty() => format!(
                "{out}Release on {}, ready to download.",
                indexer_names(preferred.iter().copied())
            ),
            Stage::Wanted => format!("{out}Release on {releases}."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 60 * 60;
    const UTOPIA: &str = "UTOPIA (API) (Prowlarr)";
    const LEECH: &str = "TorrentLeech (Prowlarr)";

    fn watch(preferred: &[&str]) -> MovieWatch {
        MovieWatch {
            title: "Heat".into(),
            server: 1,
            movie: 7,
            preferred: preferred.iter().map(|s| s.to_string()).collect(),
            heard: Heard::default(),
            told: None,
            checked: None,
        }
    }

    fn releases(on: &[&str]) -> News {
        News {
            releases: Some(on.iter().map(|s| s.to_string()).collect()),
            ..News::default()
        }
    }

    #[test]
    fn tells_when_out_then_at_a_release_on_a_preferred_indexer() {
        let mut watch = watch(&[UTOPIA]);
        assert_eq!(watch.hear(News::default(), 0), None);
        assert!(!watch.needs_search(0));
        let out = News {
            out: Some(10),
            ..News::default()
        };
        let told = watch.hear(out, HOUR).unwrap();
        assert_eq!(told.title, "Heat is out");
        assert!(watch.needs_search(HOUR));
        let told = watch.hear(releases(&[LEECH]), 2 * HOUR).unwrap();
        assert_eq!(told.body, "On TorrentLeech. Not on UTOPIA yet.");
        assert_eq!(watch.hear(releases(&[LEECH]), 5 * HOUR), None);
        assert_eq!(
            watch.status(),
            "Out 1 Jan 1970. Release on TorrentLeech; not on UTOPIA yet."
        );
        let told = watch.hear(releases(&[LEECH, UTOPIA]), 8 * HOUR).unwrap();
        assert_eq!(told.title, "Heat is out on UTOPIA");
        // Found what it waits for: no more searching, but daily reminders.
        assert!(!watch.needs_search(8 * HOUR));
        assert_eq!(watch.hear(News::default(), 20 * HOUR), None);
        let reminder = watch.hear(News::default(), 32 * HOUR).unwrap();
        assert_eq!(reminder, told);
    }

    #[test]
    fn a_movie_in_cinemas_is_searched_for_but_not_brought_up() {
        let mut watch = watch(&[]);
        let news = News {
            in_cinemas: Some(0),
            home_release: Some(1_798_848_000),
            ..News::default()
        };
        assert_eq!(watch.hear(news, HOUR), None);
        assert!(watch.needs_search(HOUR));
        assert!(!watch.needs_search(-HOUR));
        assert_eq!(
            watch.status(),
            "In cinemas 1 Jan 1970. Watching: you'll hear when it's out (2 Jan 2027), then \
             when a WEB or Blu-ray release is on the indexers."
        );
        // A release for home before it's out is news.
        let told = watch.hear(releases(&[LEECH]), 2 * HOUR).unwrap();
        assert_eq!(told.title, "Heat: a release is out");
        assert_eq!(watch.status(), "Release on TorrentLeech.");
    }

    #[test]
    fn the_first_date_it_came_out_stays() {
        let mut watch = watch(&[]);
        let out = |at| News {
            out: Some(at),
            ..News::default()
        };
        watch.hear(out(10), HOUR);
        watch.hear(out(20), 2 * HOUR);
        assert_eq!(watch.heard.out, Some(10));
    }

    #[test]
    fn a_downloaded_movie_says_so_once_more() {
        let told = watch(&[]).done_notice();
        assert_eq!(told.title, "Heat is downloaded");
    }

    #[test]
    fn only_releases_made_for_home_count() {
        let release = |indexer: &str, source: &str| -> Release {
            serde_json::from_value(serde_json::json!({
                "guid": indexer, "indexerId": 1, "indexer": indexer, "title": "Heat",
                "quality": {"quality": {"source": source}}
            }))
            .unwrap()
        };
        let found = release_indexers(&[release(LEECH, "telesync"), release(UTOPIA, "webdl")]);
        assert_eq!(found, BTreeSet::from([UTOPIA.to_string()]));
    }

    #[test]
    fn watches_survive_being_saved() {
        let mut watch = watch(&[UTOPIA]);
        watch.heard.releases.insert(LEECH.into());
        let json = serde_json::to_string(&vec![watch.clone()]).unwrap();
        let back: Vec<MovieWatch> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, vec![watch]);
    }
}
