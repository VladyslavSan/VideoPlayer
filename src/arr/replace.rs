//! Replacing what's downloaded with a release picked by hand. The old file
//! stays until the new download has finished: Sonarr and Radarr swap it
//! themselves when they rate the new one at least as good; when they
//! refuse it as "not an upgrade", the old file is deleted and they're
//! asked to import the new one. `step` says what to do next, from the
//! download's state and the files there are now.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::activity::{Download, State, Subject};
use super::{Client, Kind};

/// What a release is picked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum Target {
    /// A movie, by its Radarr id.
    Movie { movie: i64 },
    /// A season of a show, by the show's Sonarr id.
    Season { series: i64, season: u32 },
}

impl Target {
    /// The app that has it.
    pub fn kind(self) -> Kind {
        match self {
            Target::Movie { .. } => Kind::Radarr,
            Target::Season { .. } => Kind::Sonarr,
        }
    }

    /// Whether a download in the queue is (partly) for this.
    fn has(self, download: &Download) -> bool {
        match (self, &download.subject) {
            (Target::Movie { .. }, Subject::Movie { .. }) => true,
            (Target::Season { season, .. }, Subject::Episodes { episodes, .. }) => {
                episodes.iter().any(|(s, ..)| *s == season)
            }
            _ => false,
        }
    }
}

/// A file Sonarr or Radarr has.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaFile {
    id: i64,
    season_number: Option<u32>,
}

/// A replacement under way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Replacement {
    pub server: i64,
    pub target: Target,
    /// "Weathering with You", "Frieren · Season 1".
    pub title: String,
    /// The release picked.
    pub release: String,
    /// The files it replaces.
    pub old_files: Vec<i64>,
    /// When the release was sent, in Unix seconds.
    pub sent: i64,
    /// Its download has been in the queue.
    #[serde(default)]
    pub seen: bool,
    /// When the old files were deleted for it, in Unix seconds.
    #[serde(default)]
    pub swapped: Option<i64>,
    /// Queue download ids already present for this target before grabbing;
    /// lets us recognize a new download whose torrent name is in another
    /// language (e.g. Cyrillic torrent from an English tracker title).
    #[serde(default)]
    pub prior_downloads: Option<Vec<String>>,
    /// Whether an automatic `ManualImport` has already been attempted.
    #[serde(default)]
    pub manual_import_attempted: bool,
    /// Queue download id pinned once this replacement's download is identified,
    /// so later unrelated downloads can never hijack it.
    #[serde(default)]
    pub matched_download: Option<String>,
}

impl Replacement {
    /// Whether a queue entry belongs to the release this replacement sent
    /// by release title.
    pub fn matches(&self, download: &Download) -> bool {
        self.release.is_empty() || same_release(&download.release, &self.release)
    }

    /// Queue entries belonging to this replacement: pinned `matched_download`
    /// exclusively once set, otherwise title matches, otherwise (before the
    /// download has ever been seen) the single newly appeared download not in
    /// `prior_downloads`.
    pub fn matching<'a>(&self, downloads: &'a [Download]) -> Vec<&'a Download> {
        if let Some(pinned) = &self.matched_download {
            return downloads.iter().filter(|d| d.id == *pinned).collect();
        }
        let by_title: Vec<&Download> = downloads.iter().filter(|d| self.matches(d)).collect();
        if !by_title.is_empty() {
            return by_title;
        }
        if !self.seen
            && let Some(prior) = &self.prior_downloads
        {
            let new_ones: Vec<&Download> = downloads
                .iter()
                .filter(|d| !prior.iter().any(|p| p == &d.id))
                .collect();
            if new_ones.len() == 1 {
                // Never mistake a single weekly episode for a multi-episode
                // season pack replacement.
                if matches!(self.target, Target::Season { .. })
                    && self.old_files.len() > 1
                    && matches!(&new_ones[0].subject, Subject::Episodes { episodes, .. } if episodes.len() == 1)
                {
                    return Vec::new();
                }
                return new_ones;
            }
        }
        Vec::new()
    }
}

/// What to do next about a replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The download is coming, or its import.
    Wait,
    /// The download has finished and was refused as no better: delete
    /// these old files, then have it imported.
    Swap(Vec<i64>),
    /// The new files are in.
    Done,
    /// The download went away without replacing anything: the old files
    /// are still there.
    Lost,
    /// It can't go on by itself; why.
    Stuck(String),
}

/// How long a sent release may take to show in the queue.
const SHOWS_UP_WITHIN: i64 = 30 * 60;
/// How long an import may take once the old files are gone.
const IMPORTS_WITHIN: i64 = 10 * 60;

/// Refused only for not being better than the files there are: each file
/// refused says "Not an upgrade…", "Not a Custom Format upgrade…", "Not a
/// quality revision upgrade…", etc., besides the line saying some weren't
/// imported. A file refused for anything else leaves it to be sorted out
/// in the app.
pub fn refused_as_no_better(download: &Download) -> bool {
    let says = |m: &String, what: &str| m.to_ascii_lowercase().contains(what);
    let no_better = |m: &String| says(m, "not a") && says(m, "upgrade");
    let some_not_imported = |m: &String| says(m, "not imported or missing");
    download.state == State::ImportBlocked
        && download.messages.iter().any(no_better)
        && (download.messages.iter()).all(|m| no_better(m) || some_not_imported(m))
}

pub(super) fn release_key(name: &str) -> String {
    let trimmed = name.trim();
    let base = [".mkv", ".mp4", ".nzb", ".torrent"]
        .into_iter()
        .find_map(|ext| trimmed.strip_suffix(ext))
        .unwrap_or(trimmed);
    base.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn same_release(a: &str, b: &str) -> bool {
    let (ka, kb) = (release_key(a), release_key(b));
    !ka.is_empty() && ka == kb
}

/// What to do next, with the target's downloads in the queue and its files
/// now.
pub fn step(replacement: &Replacement, downloads: &[Download], files: &[i64], now: i64) -> Step {
    let name = replacement.target.kind().name();
    let matching = replacement.matching(downloads);
    let old_here: Vec<i64> = (replacement.old_files.iter())
        .copied()
        .filter(|id| files.contains(id))
        .collect();
    let new_here = files.iter().any(|id| !replacement.old_files.contains(id));
    if let Some(refused) = matching.iter().find(|d| refused_as_no_better(d)) {
        return match replacement.swapped {
            None => Step::Swap(old_here),
            Some(at) if now - at < IMPORTS_WITHIN => Step::Wait,
            Some(_) => Step::Stuck(format!(
                "{name} still won't import it: {}",
                refused.messages.join(" ")
            )),
        };
    }
    if let Some(blocked) = matching.iter().find(|d| d.state == State::ImportBlocked) {
        let why = blocked.messages.join(" ");
        return match replacement.swapped {
            Some(at) if now - at < IMPORTS_WITHIN => Step::Wait,
            _ => Step::Stuck(format!("{name} can't import it: {why}")),
        };
    }
    if matching.iter().any(|d| d.state == State::Failed) {
        return match replacement.swapped {
            None => Step::Lost,
            Some(_) => Step::Stuck(format!("The download failed in {name}.")),
        };
    }
    if !matching.is_empty() {
        return Step::Wait;
    }
    if new_here {
        return Step::Done;
    }
    match replacement.swapped {
        Some(at) if now - at < IMPORTS_WITHIN => Step::Wait,
        Some(_) => Step::Stuck(format!("{name} didn't import the new release.")),
        None if replacement.seen || now - replacement.sent > SHOWS_UP_WITHIN => Step::Lost,
        None => Step::Wait,
    }
}

impl Client {
    /// Searches the indexers for a movie or a season, like the apps'
    /// interactive search.
    pub fn releases(&self, target: Target) -> Result<Vec<super::Release>> {
        match target {
            Target::Movie { movie } => self.movie_releases(movie),
            Target::Season { series, season } => self.season_releases(series, season),
        }
    }

    /// The files the app has of it, by id.
    pub fn files(&self, target: Target) -> Result<Vec<i64>> {
        let files: Vec<MediaFile> = match target {
            Target::Movie { movie } => self.get(&format!("/moviefile?movieId={movie}"))?,
            Target::Season { series, .. } => {
                self.get(&format!("/episodefile?seriesId={series}"))?
            }
        };
        let season = match target {
            Target::Season { season, .. } => Some(season),
            Target::Movie { .. } => None,
        };
        let files = files
            .into_iter()
            .filter(|f| season.is_none() || f.season_number == season);
        Ok(files.map(|f| f.id).collect())
    }

    /// Deletes a file (into the app's recycle bin, if it has one set).
    pub fn delete_file(&self, target: Target, id: i64) -> Result<()> {
        match target {
            Target::Movie { .. } => self.delete(&format!("/moviefile/{id}")),
            Target::Season { .. } => self.delete(&format!("/episodefile/{id}")),
        }
    }

    /// Its downloads in the queue.
    pub fn downloads_of(&self, target: Target) -> Result<Vec<Download>> {
        let path = match target {
            Target::Movie { movie } => format!("/queue/details?movieId={movie}&includeMovie=true"),
            Target::Season { series, .. } => {
                format!("/queue/details?seriesId={series}&includeSeries=true&includeEpisode=true")
            }
        };
        let records = self.get(&path)?;
        let downloads = super::activity::downloads(records);
        Ok(downloads.into_iter().filter(|d| target.has(d)).collect())
    }

    /// Asks the app to look at its finished downloads again, importing
    /// what it now can.
    pub fn import_finished(&self) -> Result<()> {
        let command = json!({ "name": "RefreshMonitoredDownloads" });
        let _: Value = self.request("POST", "/command", Some(&command))?;
        Ok(())
    }

    /// The Radarr movie with this TMDB id, and whether it has a file.
    pub fn movie_by_tmdb(&self, tmdb: &str) -> Result<Option<(i64, bool)>> {
        let tmdb: i64 = tmdb.trim().parse()?;
        let movies: Vec<Value> = self.get(&format!("/movie?tmdbId={tmdb}"))?;
        Ok(movies.first().and_then(|movie| {
            let id = movie["id"].as_i64()?;
            Some((id, movie["hasFile"].as_bool().unwrap_or(false)))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replacement() -> Replacement {
        Replacement {
            server: 1,
            target: Target::Movie { movie: 7 },
            title: "Weathering with You".into(),
            release: "Weathering.With.You.2019.1080p".into(),
            old_files: vec![10],
            sent: 1000,
            seen: false,
            swapped: None,
            prior_downloads: None,
            manual_import_attempted: false,
            matched_download: None,
        }
    }

    fn download(state: State, messages: &[&str]) -> Download {
        Download {
            id: "A".into(),
            download_id: Some("A".into()),
            series_id: None,
            movie_id: None,
            subject: Subject::Movie {
                title: "Weathering with You".into(),
                year: Some(2019),
            },
            release: "Weathering.With.You.2019.1080p".into(),
            quality: None,
            size: 100.0,
            sizeleft: 0.0,
            timeleft: None,
            state,
            messages: messages.iter().map(|m| m.to_string()).collect(),
            client: None,
        }
    }

    #[test]
    fn the_old_file_stays_while_the_new_one_downloads() {
        let r = replacement();
        let going = [download(State::Downloading, &[])];
        assert_eq!(step(&r, &going, &[10], 1100), Step::Wait);
        // Not in the queue yet, a moment after it was sent.
        assert_eq!(step(&r, &[], &[10], 1100), Step::Wait);
    }

    #[test]
    fn a_finished_download_refused_as_no_better_swaps_the_files() {
        let mut r = replacement();
        // As Radarr says it: the file's reason, and that not all came in.
        let refused = [download(
            State::ImportBlocked,
            &[
                "One or more movies expected in this release were not imported or missing",
                "Not an upgrade for existing movie file. Existing quality: Bluray-1080p.",
            ],
        )];
        assert_eq!(step(&r, &refused, &[10], 2000), Step::Swap(vec![10]));
        // Once swapped, the import is waited for, then given up on.
        r.swapped = Some(2000);
        assert_eq!(step(&r, &refused, &[], 2100), Step::Wait);
        assert!(matches!(
            step(&r, &refused, &[], 2000 + IMPORTS_WITHIN),
            Step::Stuck(_)
        ));
    }

    #[test]
    fn another_reason_to_refuse_it_leaves_the_old_file() {
        let r = replacement();
        let blocked = [download(
            State::ImportBlocked,
            &["No files found are eligible for import"],
        )];
        assert_eq!(
            step(&r, &blocked, &[10], 2000),
            Step::Stuck("Radarr can't import it: No files found are eligible for import".into())
        );
        // A pack with one file no better and one that can't be read: the
        // old files stay.
        let mixed = [download(
            State::ImportBlocked,
            &[
                "Not an upgrade for existing episode file(s).",
                "Unable to parse file",
            ],
        )];
        assert!(matches!(step(&r, &mixed, &[10], 2000), Step::Stuck(_)));
    }

    #[test]
    fn a_new_file_in_place_of_the_old_one_is_done() {
        let r = replacement();
        assert_eq!(step(&r, &[], &[11], 2000), Step::Done);
        // A season: one episode's new file is enough.
        let mut season = replacement();
        season.target = Target::Season {
            series: 3,
            season: 1,
        };
        season.old_files = vec![1, 2, 3];
        assert_eq!(step(&season, &[], &[2, 3, 14], 2000), Step::Done);
    }

    #[test]
    fn a_download_that_went_away_leaves_the_old_file() {
        let mut r = replacement();
        r.seen = true;
        assert_eq!(step(&r, &[], &[10], 1100), Step::Lost);
        let r = replacement();
        assert_eq!(step(&r, &[], &[10], 1000 + SHOWS_UP_WITHIN + 1), Step::Lost);
        assert_eq!(
            step(&r, &[download(State::Failed, &[])], &[10], 1100),
            Step::Lost
        );
    }

    #[test]
    fn a_season_download_is_told_apart_by_season() {
        let episodes = |season| Download {
            subject: Subject::Episodes {
                show: "Frieren".into(),
                year: None,
                episodes: vec![(season, 1, None)],
            },
            ..download(State::Downloading, &[])
        };
        let target = Target::Season {
            series: 3,
            season: 2,
        };
        assert!(target.has(&episodes(2)));
        assert!(!target.has(&episodes(1)));
        assert!(!Target::Movie { movie: 1 }.has(&episodes(2)));
    }

    #[test]
    fn a_replacement_is_saved_and_read_back() {
        let r = replacement();
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Replacement>(&json).unwrap(), r);
    }

    #[test]
    fn unrelated_upgrade_wording_does_not_swap_old_files() {
        let r = replacement();
        let corrupt = [download(
            State::ImportBlocked,
            &["Failed to upgrade: corrupt archive"],
        )];
        assert!(matches!(step(&r, &corrupt, &[10], 2000), Step::Stuck(_)));
    }

    #[test]
    fn unrelated_download_in_queue_does_not_swap_old_files() {
        let r = replacement();
        let mut other = download(
            State::ImportBlocked,
            &["Not an upgrade for existing movie file."],
        );
        other.release = "Weathering.With.You.2019.720p".into();
        assert_eq!(step(&r, &[other], &[10], 1100), Step::Wait);
    }

    #[test]
    fn custom_format_upgrade_refusal_matches_release_ignoring_separators() {
        let r = replacement();
        let mut refused = download(
            State::ImportBlocked,
            &["Not a Custom Format upgrade for existing movie file(s)."],
        );
        refused.release = "Weathering With You 2019 1080p.mkv".into();
        assert_eq!(step(&r, &[refused], &[10], 2000), Step::Swap(vec![10]));
    }

    #[test]
    fn quality_revision_upgrade_refusal_swaps_old_files() {
        let r = replacement();
        let refused = [download(
            State::ImportBlocked,
            &["Not a quality revision upgrade for existing movie file(s)."],
        )];
        assert_eq!(step(&r, &refused, &[10], 2000), Step::Swap(vec![10]));
    }

    #[test]
    fn replacement_matches_only_its_release_or_any_when_empty() {
        let mut r = replacement();
        let same = download(State::Downloading, &[]);
        let mut other = download(State::Downloading, &[]);
        other.release = "Weathering.With.You.2019.720p".into();
        assert!(r.matches(&same));
        assert!(!r.matches(&other));
        r.release.clear();
        assert!(r.matches(&other));
    }

    #[test]
    fn matches_cyrillic_torrent_name_via_prior_downloads_snapshot() {
        let mut r = replacement();
        r.target = Target::Season {
            series: 417,
            season: 1,
        };
        r.release =
            "Nippon Sangoku (S1) (2026) WEBRip Ai Rem 1080p H.265 Ukr/Jap | Sub Ukr (S1)".into();
        r.old_files = vec![10, 11];
        r.prior_downloads = Some(vec!["OLD".into()]);

        let mut old_dl = download(State::Downloading, &[]);
        old_dl.id = "OLD".into();
        old_dl.release = "Something Else".into();

        let mut cyrillic_dl = download(
            State::ImportBlocked,
            &[
                "One or more episodes expected in this release were not imported or missing from the release",
                "Not a quality revision upgrade for existing episode file(s)",
            ],
        );
        cyrillic_dl.id = "NEW".into();
        cyrillic_dl.release = "Три нації багряного сонця [РГ][1080p x265]".into();

        assert_eq!(
            step(&r, &[old_dl.clone(), cyrillic_dl.clone()], &[10, 11], 2000),
            Step::Swap(vec![10, 11])
        );

        // Two new unknown downloads: refuse to guess.
        let mut second_new = cyrillic_dl.clone();
        second_new.id = "NEW2".into();
        assert_eq!(
            step(&r, &[old_dl, cyrillic_dl, second_new], &[10, 11], 2000),
            Step::Wait
        );
    }

    #[test]
    fn release_key_handles_cyrillic_titles() {
        let mut r = replacement();
        r.release = "Три нації багряного сонця [РГ][1080p x265]".into();
        let mut dl = download(State::Downloading, &[]);
        dl.release = "три нації багряного сонця (РГ) 1080p x265.mkv".into();
        assert!(r.matches(&dl));
    }

    #[test]
    fn post_swap_import_blocked_waits_until_timeout() {
        let mut r = replacement();
        r.swapped = Some(2000);
        let blocked = [download(State::ImportBlocked, &["Still importing files"])];
        assert_eq!(step(&r, &blocked, &[], 2060), Step::Wait);
        assert!(matches!(
            step(&r, &blocked, &[], 2000 + IMPORTS_WITHIN),
            Step::Stuck(_)
        ));
    }

    #[test]
    fn pinned_download_prevents_hijack_and_ignores_single_episode_for_pack() {
        let mut r = replacement();
        r.target = Target::Season {
            series: 417,
            season: 1,
        };
        r.release = "Season Pack English".into();
        r.old_files = vec![10, 11, 12];
        r.prior_downloads = Some(vec!["OLD".into()]);
        r.matched_download = Some("PACK".into());

        let mut weekly = download(State::Downloading, &[]);
        weekly.id = "WEEKLY".into();
        weekly.release = "Unrelated Weekly".into();
        // Pinned id is absent: must NOT match the new weekly download.
        assert!(r.matching(&[weekly.clone()]).is_empty());

        // When unpinned and not yet seen, a single-episode download must NOT
        // match a multi-episode season replacement.
        r.matched_download = None;
        weekly.subject = Subject::Episodes {
            show: "Show".into(),
            year: None,
            episodes: vec![(1, 5, None)],
        };
        assert!(r.matching(&[weekly]).is_empty());

        // A multi-episode download does match before being seen.
        let mut pack = download(State::Downloading, &[]);
        pack.id = "PACK".into();
        pack.release = "Сезон 1".into();
        pack.subject = Subject::Episodes {
            show: "Show".into(),
            year: None,
            episodes: vec![(1, 1, None), (1, 2, None), (1, 3, None)],
        };
        assert_eq!(r.matching(&[pack]).len(), 1);
    }
}
