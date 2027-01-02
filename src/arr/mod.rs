//! Sonarr (TV shows) and Radarr (movies): the apps that find and download
//! what Jellyfin then serves. Both have the same v3 web API, authorized by
//! an API key in the `X-Api-Key` header (never in the address).

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ureq::Agent;

mod activity;
mod add;
pub mod connections;
pub mod downloads;
#[cfg(test)]
pub mod fake;
mod library;
mod manual_import;
mod metadata;
mod picture;
mod release_tags;
mod replace;
mod seasons;
mod versions;
pub use activity::{Download, Event, Recent, State as DownloadState, Subject};
pub use add::{AddOptions, Candidate, Monitor, Setup};
#[cfg(test)]
pub use add::{Habits, RootFolder, Tag};
pub use library::{Art, Have, MovieState, Tracked};
pub use manual_import::AutoImportOutcome;
pub use metadata::{Collection, CollectionMovie, MetaEpisode, show_episodes};
pub use picture::readable;
pub use release_tags::tags as release_tags;
pub use replace::{
    Replacement, Step as ReplaceStep, Target, refused_as_no_better, step as replace_step,
};
pub use seasons::{SeasonSummary, format_date, next_airing, parse_utc, season_end, summarize};
pub use versions::{DiskAvailability, DownloadedVersion, InUse};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Sonarr,
    Radarr,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Sonarr, Kind::Radarr];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Sonarr => "Sonarr",
            Kind::Radarr => "Radarr",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Kind::Sonarr => 8989,
            Kind::Radarr => 7878,
        }
    }

    /// The library setting holding its address.
    pub fn url_setting(self) -> &'static str {
        match self {
            Kind::Sonarr => "sonarr_url",
            Kind::Radarr => "radarr_url",
        }
    }

    /// The credential store entry holding its API key.
    pub fn key_account(self) -> &'static str {
        match self {
            Kind::Sonarr => "sonarr",
            Kind::Radarr => "radarr",
        }
    }
}

/// What `/system/status` says about the app.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub app_name: String,
    pub version: String,
}

/// A show in Sonarr.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Series {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub seasons: Vec<SeriesSeason>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesSeason {
    pub season_number: u32,
    pub monitored: bool,
}

/// One episode of a Sonarr show, downloaded or not.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub id: i64,
    pub season_number: u32,
    pub episode_number: u32,
    pub title: Option<String>,
    /// `2020-12-28T02:00:00Z`; none for episodes without a date yet.
    pub air_date_utc: Option<String>,
    pub has_file: bool,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub runtime: Option<u32>,
    /// "season", "series" or "midseason" when it ends one of those.
    #[serde(default)]
    pub finale_type: Option<String>,
    #[serde(default)]
    pub absolute_episode_number: Option<u32>,
    #[serde(default)]
    pub episode_file_id: i64,
}

/// An indexer set up in Sonarr.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Indexer {
    pub name: String,
    #[serde(default)]
    pub enable_interactive_search: bool,
}

/// A release an indexer offers, with Sonarr's verdict on it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub guid: String,
    pub indexer_id: i64,
    #[serde(default)]
    pub indexer: String,
    pub title: String,
    #[serde(default)]
    pub size: u64,
    pub age_hours: Option<f64>,
    pub seeders: Option<i64>,
    pub leechers: Option<i64>,
    /// "torrent" or "usenet".
    #[serde(default)]
    pub protocol: String,
    /// Sonarr would take it: it fits the quality profile and nothing
    /// rejects it.
    #[serde(default)]
    pub approved: bool,
    /// Why not; strings, or objects with a reason, depending on version.
    #[serde(default)]
    rejections: Vec<Value>,
    quality: Option<Value>,
    #[serde(default)]
    languages: Vec<Value>,
    pub custom_format_score: Option<i64>,
    /// Sonarr's order of preference (lower is better).
    pub release_weight: Option<i64>,
    #[serde(default)]
    pub full_season: bool,
    /// The release's page at its indexer.
    info_url: Option<String>,
    /// Freeleech and the like: names (Radarr) or bits (Sonarr).
    #[serde(default)]
    pub indexer_flags: Value,
    /// "Collector's", "Director's Cut" (Radarr).
    pub edition: Option<String>,
    pub release_group: Option<String>,
}

impl Release {
    /// The release's page at its indexer, if it has a web address.
    pub fn page(&self) -> Option<&str> {
        let url = self.info_url.as_deref()?.trim();
        (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
    }

    /// "WEBDL-1080p".
    pub fn quality(&self) -> Option<String> {
        activity::quality_name(self.quality.as_ref()?)
    }

    /// Lines of the picture (2160, 1080, …); 0 when unknown.
    pub fn resolution(&self) -> u64 {
        self.quality
            .as_ref()
            .and_then(|q| q["quality"]["resolution"].as_u64())
            .unwrap_or(0)
    }

    /// How good the source is, higher better: a Blu-ray remux, a Blu-ray
    /// encode, WEB-DL, WEBRip, TV, DVD, then unknown.
    pub fn source_rank(&self) -> u8 {
        let source = self.quality.as_ref().map(|q| &q["quality"]["source"]);
        match source.and_then(Value::as_str) {
            Some("blurayRaw") => 7,
            Some("bluray") => 6,
            Some("web") => 5,
            Some("webRip") => 4,
            Some("televisionRaw") => 3,
            Some("television") => 2,
            Some("dvd") => 1,
            _ => 0,
        }
    }

    /// Made to watch at home: from a streaming service or a disc, not
    /// filmed in a cinema (Sonarr's and Radarr's names for the sources).
    pub fn home_release(&self) -> bool {
        let source = self.quality.as_ref().map(|q| &q["quality"]["source"]);
        let source = source.and_then(Value::as_str).map(str::to_lowercase);
        matches!(
            source.as_deref(),
            Some("web" | "webdl" | "webrip" | "bluray" | "blurayraw")
        )
    }

    pub fn languages(&self) -> Vec<String> {
        self.languages
            .iter()
            .filter_map(|l| l["name"].as_str().or_else(|| l.as_str()).map(String::from))
            .collect()
    }

    pub fn rejections(&self) -> Vec<String> {
        self.rejections
            .iter()
            .filter_map(|r| {
                r.as_str()
                    .or_else(|| r["reason"].as_str())
                    .or_else(|| r["message"].as_str())
                    .map(String::from)
            })
            .collect()
    }
}

/// Outcome of a single `POST /api/v3/release` attempt before recovery.
enum GrabAttempt {
    Sent,
    StaleCache,
    NeedsOverride(String),
}

/// Result of sending a release, including fresh search results when
/// Sonarr/Radarr's search cache had expired and we re-searched to retry.
#[derive(Debug)]
pub enum GrabOutcome {
    Sent {
        /// The `guid` actually accepted (matches `refreshed` when present).
        guid: String,
        refreshed: Option<Vec<Release>>,
    },
    /// The release expired from Sonarr/Radarr's cache and is no longer
    /// offered after re-searching.
    Gone { refreshed: Vec<Release> },
}

/// Sonarr's order: by its weight, approved first when there's none.
pub fn sort_releases(releases: &mut [Release]) {
    releases.sort_by_key(|r| (!r.approved, r.release_weight.unwrap_or(i64::MAX)));
}

/// A download in Sonarr's queue.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub episode_id: Option<i64>,
    #[serde(default)]
    pub size: f64,
    #[serde(default)]
    pub sizeleft: f64,
    /// downloading, queued, paused, completed, warning, failed, ...
    pub status: Option<String>,
}

#[derive(Clone)]
pub struct Client {
    kind: Kind,
    agent: Agent,
    base: String,
    key: String,
}

/// Saves a poster from the metadata sites (TVDB, TMDB) to `out`.
pub fn fetch_poster(url: &str, out: &std::path::Path) -> Result<()> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        bail!("not a web address");
    }
    let agent: Agent = Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .into();
    let bytes = agent
        .get(url)
        .call()?
        .body_mut()
        .with_config()
        .limit(20 << 20)
        .read_to_vec()?;
    let bytes = readable(bytes)?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = out.with_extension("part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, out)?;
    Ok(())
}

/// A query string value, percent-encoded.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `moto-moto-srv.local:8989/` → `http://moto-moto-srv.local:8989`; keeps
/// `https://` and a path prefix (as behind a reverse proxy).
pub fn normalize_url(input: &str) -> String {
    let input = input.trim().trim_end_matches('/');
    if input.contains("://") {
        input.to_string()
    } else {
        format!("http://{input}")
    }
}

/// Where the app probably is, judging by another server's address: the
/// same host on the app's default port.
pub fn guess_url(kind: Kind, other: &str) -> Option<String> {
    let rest = other.split_once("://").map_or(other, |(_, rest)| rest);
    let host_port = rest.split('/').next()?;
    let host = match host_port.rsplit_once(':') {
        // An IPv6 address without a port is all colons; keep it whole.
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => host_port,
    };
    (!host.is_empty()).then(|| format!("http://{host}:{}", kind.default_port()))
}

impl Client {
    pub fn new(kind: Kind, base: &str, key: &str) -> Self {
        let agent = crate::net::agent(
            Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(15)))
                .http_status_as_error(false)
                .build(),
        );
        Self {
            kind,
            agent,
            base: normalize_url(base),
            key: key.trim().to_string(),
        }
    }

    /// GET, or PUT/POST with a JSON body; the answer's JSON.
    fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        let name = self.kind.name();
        self.send(method, path, body)?
            .body_mut()
            .read_json()
            .with_context(|| format!("unexpected answer from {}; is this {name}?", self.base))
    }

    /// DELETE; the answer is empty.
    fn delete(&self, path: &str) -> Result<()> {
        self.send("DELETE", path, None).map(drop)
    }

    /// Sends the request, returning the HTTP status and body verbatim on
    /// non-2xx responses (already logged).
    fn send_raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<std::result::Result<ureq::http::Response<ureq::Body>, (u16, String)>> {
        let url = format!("{}/api/v3{path}", self.base);
        let sent = match (method, body) {
            ("DELETE", _) => self
                .agent
                .delete(&url)
                .header("X-Api-Key", &self.key)
                .call(),
            ("PUT", Some(body)) => self
                .agent
                .put(&url)
                .header("X-Api-Key", &self.key)
                .send_json(body),
            ("POST", Some(body)) => self
                .agent
                .post(&url)
                .header("X-Api-Key", &self.key)
                .send_json(body),
            _ => self
                .agent
                .get(&url)
                .header("X-Api-Key", &self.key)
                .header("Accept", "application/json")
                .call(),
        };
        let mut response = sent.with_context(|| format!("couldn't reach {}", self.base))?;
        let name = self.kind.name();
        let code = response.status().as_u16();
        if (200..=299).contains(&code) {
            return Ok(Ok(response));
        }
        let detail = response.body_mut().read_to_string().unwrap_or_default();
        let snippet: String = detail.trim().chars().take(200).collect();
        if snippet.is_empty() {
            eprintln!("[{}] {method} {path} -> HTTP {code}", name.to_lowercase());
        } else {
            eprintln!(
                "[{}] {method} {path} -> HTTP {code}: {snippet}",
                name.to_lowercase()
            );
        }
        Ok(Err((code, detail)))
    }

    /// Sends the request; the answer, once it says it went through.
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        match self.send_raw(method, path, body)? {
            Ok(response) => Ok(response),
            Err((code, detail)) => {
                bail!(
                    "{}",
                    api_error(self.kind.name(), &self.base, path, code, &detail)
                );
            }
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request("GET", path, None)
    }

    /// The Sonarr show with this TVDB id, if Sonarr has it.
    pub fn series_by_tvdb(&self, tvdb: &str) -> Result<Option<Series>> {
        let found: Vec<Series> = self.get(&format!("/series?tvdbId={}", encode(tvdb.trim())))?;
        Ok(found.into_iter().next())
    }

    /// The Sonarr show with this id.
    pub fn series(&self, id: i64) -> Result<Series> {
        self.get(&format!("/series/{id}"))
    }

    pub fn episodes(&self, series: i64) -> Result<Vec<Episode>> {
        self.get(&format!("/episode?seriesId={series}"))
    }

    /// For calls that reach out to metadata sites or list everything.
    fn slow(&self) -> Self {
        Self {
            agent: crate::net::agent(
                Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(45)))
                    .http_status_as_error(false)
                    .build(),
            ),
            ..self.clone()
        }
    }

    /// The same, with a longer wait: searching indexers takes a while.
    fn patient(&self) -> Self {
        Self {
            agent: crate::net::agent(
                Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(180)))
                    .http_status_as_error(false)
                    .build(),
            ),
            ..self.clone()
        }
    }

    /// Searches the indexers for a season, like Sonarr's interactive
    /// search: every release found, best first, with why Sonarr would or
    /// wouldn't take each.
    pub fn season_releases(&self, series: i64, season: u32) -> Result<Vec<Release>> {
        let mut releases: Vec<Release> = self
            .patient()
            .get(&format!("/release?seriesId={series}&seasonNumber={season}"))?;
        sort_releases(&mut releases);
        Ok(releases)
    }

    /// Searches the indexers for a movie, like Radarr's interactive search.
    pub fn movie_releases(&self, id: i64) -> Result<Vec<Release>> {
        let mut releases: Vec<Release> = self.patient().get(&format!("/release?movieId={id}"))?;
        sort_releases(&mut releases);
        Ok(releases)
    }

    /// Where a movie stands in Radarr: out yet, and downloaded.
    pub fn movie_state(&self, id: i64) -> Result<MovieState> {
        let movie: Value = self.get(&format!("/movie/{id}"))?;
        Ok(library::movie_state(&movie))
    }

    /// The indexers that can be searched by hand, by name.
    pub fn indexers(&self) -> Result<Vec<String>> {
        let indexers: Vec<Indexer> = self.get("/indexer")?;
        let searchable = indexers.into_iter().filter(|i| i.enable_interactive_search);
        Ok(searchable.map(|i| i.name).collect())
    }

    /// Sends a release once, distinguishing an expired search-cache 404 and
    /// a missing-target override 404 from every other failure.
    fn grab_once(&self, release: &Release) -> Result<GrabAttempt> {
        let body = json!({ "guid": release.guid, "indexerId": release.indexer_id });
        match self.patient().send_raw("POST", "/release", Some(&body))? {
            Ok(_) => Ok(GrabAttempt::Sent),
            Err((code, detail)) if is_manual_override_404(code, &detail) => {
                Ok(GrabAttempt::NeedsOverride(api_error(
                    self.kind.name(),
                    &self.base,
                    "/release",
                    code,
                    &detail,
                )))
            }
            Err((code, detail)) if is_stale_release_404(code, &detail) => {
                Ok(GrabAttempt::StaleCache)
            }
            Err((code, detail)) => {
                bail!(
                    "{}",
                    api_error(self.kind.name(), &self.base, "/release", code, &detail)
                );
            }
        }
    }

    /// Retries a release grab with explicit `shouldOverride: true` target
    /// metadata (required by Sonarr/Radarr when their parser couldn't identify
    /// the series, season episodes, or movie).
    fn grab_with_override(
        &self,
        target: Target,
        release: &Release,
        fallback_err: String,
    ) -> Result<()> {
        let episode_ids: Vec<i64> = match target {
            Target::Season { series, season } => {
                let episodes = self.episodes(series)?;
                override_season_episode_ids(release, season, &episodes)
            }
            Target::Movie { .. } => Vec::new(),
        };
        let Some(body) = override_grab_body(target, release, &episode_ids) else {
            bail!("{fallback_err}");
        };
        eprintln!(
            "[{}] release couldn't be parsed automatically; retrying with target override for {}",
            self.kind.name().to_lowercase(),
            release.title
        );
        let _: Value = self.patient().request("POST", "/release", Some(&body))?;
        Ok(())
    }

    /// Sends a release to the download client. Handles two Sonarr/Radarr
    /// quirks transparently:
    /// - If the search cache expired (HTTP 404), re-runs the interactive
    ///   search once behind the scenes, matches the release, and retries.
    /// - If the parser couldn't identify the target episodes or movie, retries
    ///   once with `shouldOverride: true` and the explicit target metadata.
    pub fn grab_for(&self, target: Target, release: &Release) -> Result<GrabOutcome> {
        match self.grab_once(release)? {
            GrabAttempt::Sent => {
                return Ok(GrabOutcome::Sent {
                    guid: release.guid.clone(),
                    refreshed: None,
                });
            }
            GrabAttempt::NeedsOverride(msg) => {
                self.grab_with_override(target, release, msg)?;
                return Ok(GrabOutcome::Sent {
                    guid: release.guid.clone(),
                    refreshed: None,
                });
            }
            GrabAttempt::StaleCache => {}
        }
        eprintln!(
            "[{}] release expired from search cache; re-searching to retry {}",
            self.kind.name().to_lowercase(),
            release.title
        );
        let fresh = self.releases(target)?;
        let Some(matched) = find_matching_release(&fresh, release) else {
            return Ok(GrabOutcome::Gone { refreshed: fresh });
        };
        let guid = matched.guid.clone();
        match self.grab_once(matched)? {
            GrabAttempt::Sent => Ok(GrabOutcome::Sent {
                guid,
                refreshed: Some(fresh),
            }),
            GrabAttempt::NeedsOverride(msg) => {
                self.grab_with_override(target, matched, msg)?;
                Ok(GrabOutcome::Sent {
                    guid,
                    refreshed: Some(fresh),
                })
            }
            GrabAttempt::StaleCache => {
                bail!(
                    "{}",
                    api_error(self.kind.name(), &self.base, "/release", 404, "")
                )
            }
        }
    }

    /// The show's downloads in progress.
    pub fn queue(&self, series: i64) -> Result<Vec<QueueItem>> {
        self.get(&format!("/queue/details?seriesId={series}"))
    }

    /// What the Download button does: monitors the show, the season and its
    /// episodes (so the ones still to air come too), then asks Sonarr to
    /// search for the season.
    pub fn download_season(&self, series: i64, season: u32, episodes: &[i64]) -> Result<()> {
        // The whole series object goes back, with the flags changed.
        let mut show: Value = self.get(&format!("/series/{series}"))?;
        show["monitored"] = json!(true);
        if let Some(seasons) = show["seasons"].as_array_mut() {
            for entry in seasons {
                if entry["seasonNumber"] == json!(season) {
                    entry["monitored"] = json!(true);
                }
            }
        }
        let _: Value = self.request("PUT", &format!("/series/{series}"), Some(&show))?;
        if !episodes.is_empty() {
            let monitor = json!({ "episodeIds": episodes, "monitored": true });
            let _: Value = self.request("PUT", "/episode/monitor", Some(&monitor))?;
        }
        let search = json!({ "name": "SeasonSearch", "seriesId": series, "seasonNumber": season });
        let _: Value = self.request("POST", "/command", Some(&search))?;
        Ok(())
    }

    /// What a movie's Download button does: monitors it, then asks Radarr
    /// to search for it.
    pub fn download_movie(&self, id: i64) -> Result<()> {
        // The whole movie object goes back, with the flag changed.
        let mut movie: Value = self.get(&format!("/movie/{id}"))?;
        if movie["monitored"] != json!(true) {
            movie["monitored"] = json!(true);
            let _: Value = self.request("PUT", &format!("/movie/{id}"), Some(&movie))?;
        }
        let search = json!({ "name": "MoviesSearch", "movieIds": [id] });
        let _: Value = self.request("POST", "/command", Some(&search))?;
        Ok(())
    }

    /// Everything in the queue, one entry per download.
    pub fn downloads(&self) -> Result<Vec<Download>> {
        const PAGE_SIZE: usize = 200;
        const MAX_PAGES: u32 = 10;
        let include = match self.kind {
            Kind::Sonarr => "includeSeries=true&includeEpisode=true&includeUnknownSeriesItems=true",
            Kind::Radarr => "includeMovie=true&includeUnknownMovieItems=true",
        };
        let mut records = Vec::new();
        for page_num in 1..=MAX_PAGES {
            let page: activity::Page<activity::QueueRecord> = self.get(&format!(
                "/queue?page={page_num}&pageSize={PAGE_SIZE}&{include}"
            ))?;
            let count = page.records.len();
            records.extend(page.records);
            if count < PAGE_SIZE
                || page
                    .total_records
                    .is_some_and(|total| records.len() >= total)
            {
                break;
            }
        }
        Ok(activity::downloads(records))
    }

    /// What last happened to the latest downloads (`limit` of them), apart
    /// from the ones still `queued`.
    pub fn recent(&self, queued: &HashSet<String>, limit: usize) -> Result<Vec<Recent>> {
        let include = match self.kind {
            Kind::Sonarr => "includeSeries=true&includeEpisode=true",
            Kind::Radarr => "includeMovie=true",
        };
        let page: activity::Page<activity::HistoryRecord> = self.get(&format!(
            "/history?page=1&pageSize=250&sortKey=date&sortDirection=descending&{include}"
        ))?;
        Ok(activity::recent(page.records, queued, limit))
    }

    /// Shows (Sonarr) or movies (Radarr) by name, from the app's metadata
    /// source; those already in the app have their id.
    pub fn lookup(&self, term: &str) -> Result<Vec<Candidate>> {
        let path = match self.kind {
            Kind::Sonarr => "/series/lookup",
            Kind::Radarr => "/movie/lookup",
        };
        let term = encode(term.trim());
        let found: Vec<Value> = self.slow().get(&format!("{path}?term={term}"))?;
        Ok(add::candidates(self.kind, found))
    }

    /// The movie with this TMDB id, as a search would find it.
    pub fn lookup_movie(&self, tmdb: i64) -> Result<Option<Candidate>> {
        let found: Value = self
            .slow()
            .get(&format!("/movie/lookup/tmdb?tmdbId={tmdb}"))?;
        Ok(add::candidate(self.kind, found))
    }

    /// The series of films the one with this collection id belongs to, if
    /// Radarr knows it.
    pub fn collection(&self, tmdb: i64) -> Result<Option<Collection>> {
        let found: Vec<Value> = self.get(&format!("/collection?tmdbId={tmdb}"))?;
        Ok(metadata::collection(&found))
    }

    /// The root folders and quality profiles, and how each folder is used.
    pub fn setup(&self) -> Result<Setup> {
        let roots: Vec<add::RootFolder> = self.get("/rootfolder")?;
        let profiles: Vec<add::Profile> = self.get("/qualityprofile")?;
        let tags: Vec<add::Tag> = self.get("/tag")?;
        let items: Vec<Value> = self.slow().get(match self.kind {
            Kind::Sonarr => "/series",
            Kind::Radarr => "/movie",
        })?;
        let habits = add::habits(&roots, &items);
        Ok(Setup {
            kind: self.kind,
            roots,
            profiles,
            tags,
            habits,
        })
    }

    /// Adds a show or movie (and, if asked, starts searching for it); its
    /// new id.
    pub fn add(&self, setup: &Setup, candidate: &Candidate, options: &AddOptions) -> Result<i64> {
        let body = add::add_body(setup, candidate, options).context("nothing to add")?;
        let path = match self.kind {
            Kind::Sonarr => "/series",
            Kind::Radarr => "/movie",
        };
        let added: Value = self.slow().request("POST", path, Some(&body))?;
        added["id"].as_i64().context("no id in the answer")
    }

    /// Every show (Sonarr) or movie (Radarr) the app keeps track of.
    pub fn library(&self) -> Result<Vec<Tracked>> {
        let items: Vec<Value> = self.slow().get(match self.kind {
            Kind::Sonarr => "/series",
            Kind::Radarr => "/movie",
        })?;
        Ok(library::tracked(self.kind, items))
    }

    /// Saves the app's resized copy of a show's or movie's picture to `out`.
    pub fn fetch_art(&self, id: i64, art: Art, out: &std::path::Path) -> Result<()> {
        let url = format!("{}/api/v3/mediacover/{id}/{}", self.base, art.file());
        let mut response = self
            .agent
            .get(&url)
            .header("X-Api-Key", &self.key)
            .call()
            .with_context(|| format!("couldn't reach {}", self.base))?;
        let status = response.status().as_u16();
        if status != 200 {
            bail!("{} answered HTTP {status} for a picture", self.kind.name());
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(20 << 20)
            .read_to_vec()?;
        // JPEG or PNG; anything else is likely a sign-in page.
        if !(bytes.starts_with(&[0xFF, 0xD8]) || bytes.starts_with(b"\x89PNG")) {
            bail!("not a picture");
        }
        let bytes = readable(bytes)?;
        if let Some(dir) = out.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let partial = out.with_extension("part");
        std::fs::write(&partial, bytes)?;
        std::fs::rename(&partial, out)?;
        Ok(())
    }

    /// A page of the app's web interface.
    pub fn web_page(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Checks the address and key, and that it's the right app.
    pub fn status(&self) -> Result<Status> {
        let status: Status = self.get("/system/status")?;
        if !status.app_name.eq_ignore_ascii_case(self.kind.name()) {
            bail!(
                "that's {}, not {}; check the address",
                status.app_name,
                self.kind.name()
            );
        }
        Ok(status)
    }
}

/// The human-readable message inside a Sonarr/Radarr JSON error body.
fn error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let message = value["message"].as_str().or_else(|| {
        value
            .as_array()
            .and_then(|errors| errors.first())
            .and_then(|first| first["errorMessage"].as_str())
    })?;
    let trimmed = message.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// True when a `POST /release` HTTP 404 means Sonarr/Radarr couldn't parse
/// or map the target and accepts a retry with `shouldOverride: true`.
fn is_manual_override_404(code: u16, body: &str) -> bool {
    if code != 404 {
        return false;
    }
    error_message(body).is_some_and(|msg| {
        msg.to_ascii_lowercase()
            .contains("will need to be manually provided")
    })
}

/// Chooses explicit episode IDs for a `shouldOverride: true` Sonarr grab:
/// - Explicit episode markers (e.g. `S01E02`, `Серія 02`) select ONLY those episodes.
/// - Wrong-season markers (e.g. `S02E01` while grabbing season 1) refuse to override.
/// - Whole-season IDs are returned ONLY when `release.full_season` is true or
///   the title clearly indicates a season pack; ambiguous single-episode titles
///   return empty so Sonarr's original error is surfaced instead.
fn override_season_episode_ids(release: &Release, season: u32, episodes: &[Episode]) -> Vec<i64> {
    let season_episodes: Vec<&Episode> = episodes
        .iter()
        .filter(|e| e.season_number == season)
        .collect();
    if season_episodes.is_empty() {
        return Vec::new();
    }
    let stem = manual_import::cleaned_stem(&release.title);
    let parsed = match manual_import::parse_explicit_episodes(&stem, season) {
        manual_import::ExplicitParse::WrongSeason => manual_import::ExplicitParse::WrongSeason,
        other => numbered_episodes(&stem).map_or(other, manual_import::ExplicitParse::Matched),
    };
    match parsed {
        manual_import::ExplicitParse::WrongSeason => return Vec::new(),
        manual_import::ExplicitParse::Matched(nums) => {
            let mut ids = Vec::with_capacity(nums.len());
            for n in nums {
                let Some(ep) = season_episodes
                    .iter()
                    .find(|e| e.episode_number == n)
                    .or_else(|| {
                        season_episodes
                            .iter()
                            .find(|e| e.absolute_episode_number == Some(n))
                    })
                else {
                    return Vec::new();
                };
                ids.push(ep.id);
            }
            return ids;
        }
        manual_import::ExplicitParse::None => {}
    }
    if release.full_season || looks_like_season_pack(&release.title, season) {
        season_episodes.into_iter().map(|e| e.id).collect()
    } else {
        Vec::new()
    }
}

/// The episodes a release's title counts: "S2 - 05" is the fifth, "1-5 of
/// 12" the first five, "12 of 12" all twelve.
fn numbered_episodes(stem: &str) -> Option<Vec<u32>> {
    let lower = stem.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    // Longer numbers are years and resolutions.
    let number = |i: usize| -> Option<u32> {
        let token = tokens.get(i).filter(|t| t.len() <= 3)?;
        token.parse().ok().filter(|n| *n > 0)
    };
    for i in 1..tokens.len() {
        if matches!(tokens[i], "з" | "из" | "of")
            && let (Some(last), Some(total)) = (number(i - 1), number(i + 1))
            && last <= total
        {
            // "Season 2, 12 of 12": the 2 is the season's.
            let of_season = i >= 3 && matches!(tokens[i - 3], "season" | "сезон");
            let first = i
                .checked_sub(2)
                .filter(|_| !of_season)
                .and_then(number)
                .filter(|n| *n < last);
            return match first {
                Some(first) => Some((first..=last).collect()),
                None if last == total => Some((1..=last).collect()),
                None => Some(vec![last]),
            };
        }
    }
    for (i, token) in tokens.iter().enumerate() {
        let is_digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
        let after = match *token {
            "season" | "сезон" if number(i + 1).is_some() => i + 2,
            token if token.strip_prefix('s').is_some_and(is_digits) => i + 1,
            _ => continue,
        };
        // A second number makes it a range: "S2 01-12".
        if let Some(episode) = number(after)
            && number(after + 1).is_none()
        {
            return Some(vec![episode]);
        }
    }
    None
}

/// True when a release title explicitly identifies a pack for `season`
/// (`(S1)`, `S01`, `Season 1`, `Сезон 1`, `complete`, `season pack`,
/// `full season`, or an explicit episode range like `01-12` / `01~12`).
fn looks_like_season_pack(title: &str, season: u32) -> bool {
    let stem = manual_import::cleaned_stem(title);
    let lower = stem.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();

    for tok in &tokens {
        if let Some(rest) = tok.strip_prefix('s')
            && !rest.is_empty()
            && rest.len() <= 2
            && rest.chars().all(|c| c.is_ascii_digit())
            && rest.parse::<u32>().ok() == Some(season)
        {
            return true;
        }
        if *tok == "complete" {
            return true;
        }
    }
    for pair in tokens.windows(2) {
        if matches!(pair[0], "season" | "сезон")
            && pair[1].chars().all(|c| c.is_ascii_digit())
            && pair[1].parse::<u32>().ok() == Some(season)
        {
            return true;
        }
        if matches!(pair[1], "season" | "сезон")
            && pair[0].chars().all(|c| c.is_ascii_digit())
            && pair[0].parse::<u32>().ok() == Some(season)
        {
            return true;
        }
        if matches!((pair[0], pair[1]), ("season", "pack") | ("full", "season")) {
            return true;
        }
    }

    // Check explicit numeric ranges like "01-12", "1-12", "01~12" in the
    // cleaned title (years/resolutions/codecs were already stripped).
    for chunk in
        lower.split(|c: char| c.is_whitespace() || matches!(c, '[' | ']' | '(' | ')' | '|'))
    {
        let Some((a, b)) = chunk.split_once('-').or_else(|| chunk.split_once('~')) else {
            continue;
        };
        let a = a.trim_matches(|c: char| !c.is_ascii_digit());
        let b = b.trim_matches(|c: char| !c.is_ascii_digit());
        if !a.is_empty()
            && !b.is_empty()
            && a.len() <= 3
            && b.len() <= 3
            && a.chars().all(|c| c.is_ascii_digit())
            && b.chars().all(|c| c.is_ascii_digit())
            && let (Ok(start), Ok(end)) = (a.parse::<u32>(), b.parse::<u32>())
            && (1..=100).contains(&start)
            && start < end
            && end <= 200
        {
            return true;
        }
    }

    false
}

/// Builds the `POST /api/v3/release` override payload required by Sonarr and
/// Radarr's `ReleaseController.DownloadRelease` when `shouldOverride` is true.
fn override_grab_body(target: Target, release: &Release, episode_ids: &[i64]) -> Option<Value> {
    let quality = release.quality.as_ref()?;
    match target {
        Target::Season { series, .. } => {
            if episode_ids.is_empty() {
                return None;
            }
            Some(json!({
                "guid": release.guid,
                "indexerId": release.indexer_id,
                "shouldOverride": true,
                "seriesId": series,
                "episodeIds": episode_ids,
                "quality": quality,
                "languages": release.languages,
            }))
        }
        Target::Movie { movie } => Some(json!({
            "guid": release.guid,
            "indexerId": release.indexer_id,
            "shouldOverride": true,
            "movieId": movie,
            "quality": quality,
            "languages": release.languages,
        })),
    }
}

/// True when a `POST /release` HTTP 404 looks like Sonarr/Radarr's search
/// cache expiring rather than a parse/mapping error that a re-search won't fix.
fn is_stale_release_404(code: u16, body: &str) -> bool {
    if code != 404 {
        return false;
    }
    let msg = error_message(body).or_else(|| {
        let value: Value = serde_json::from_str(body).ok()?;
        let title = value["title"].as_str()?.trim();
        (!title.is_empty()).then(|| title.to_string())
    });
    let Some(msg) = msg else {
        return true;
    };
    let lower = msg.to_ascii_lowercase();
    matches!(lower.as_str(), "notfound" | "not found")
        || lower.contains("cache")
        || lower.contains("not found")
        || lower.contains("could not be found")
        || lower.contains("couldn't be found")
}

/// Finds `wanted` in a fresh search result list: exact `(indexer_id, guid)`
/// first, then a unique `(indexer_id, page())`, then a unique
/// `(indexer_id, title, size)` when `size > 0`.
fn find_matching_release<'a>(fresh: &'a [Release], wanted: &Release) -> Option<&'a Release> {
    if let Some(exact) = fresh
        .iter()
        .find(|r| r.indexer_id == wanted.indexer_id && r.guid == wanted.guid)
    {
        return Some(exact);
    }
    if let Some(page) = wanted.page() {
        let mut matches = fresh
            .iter()
            .filter(|r| r.indexer_id == wanted.indexer_id && r.page() == Some(page));
        if let (Some(first), None) = (matches.next(), matches.next()) {
            return Some(first);
        }
    }
    if wanted.size > 0 {
        let mut matches = fresh.iter().filter(|r| {
            r.indexer_id == wanted.indexer_id && r.title == wanted.title && r.size == wanted.size
        });
        if let (Some(first), None) = (matches.next(), matches.next()) {
            return Some(first);
        }
    }
    None
}

/// Formats a non-2xx answer from Sonarr/Radarr so real API errors aren't
/// disguised as a wrong server address.
fn api_error(name: &str, base: &str, path: &str, code: u16, body: &str) -> String {
    match code {
        401 => format!("{name} didn't accept the API key"),
        404 => {
            if let Some(msg) = error_message(body)
                && !msg.eq_ignore_ascii_case("NotFound")
                && !msg.eq_ignore_ascii_case("Not Found")
            {
                return msg;
            }
            if path == "/system/status" {
                format!("no {name} at {base}; check the address")
            } else if path == "/release" {
                format!(
                    "that release is no longer in {name}'s search cache (or couldn't be matched); search again"
                )
            } else {
                let snippet: String = body.trim().chars().take(200).collect();
                if snippet.is_empty() {
                    format!("{name} answered HTTP 404 for {path}")
                } else {
                    format!("{name} answered HTTP 404 for {path}: {snippet}")
                }
            }
        }
        _ => {
            if let Some(msg) = error_message(body) {
                format!("{name} answered HTTP {code}: {msg}")
            } else {
                let snippet: String = body.trim().chars().take(200).collect();
                if snippet.is_empty() {
                    format!("{name} answered HTTP {code}")
                } else {
                    format!("{name} answered HTTP {code} {snippet}")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_releases() {
        let mut releases: Vec<Release> = serde_json::from_value(json!([
            {"guid": "b", "indexerId": 1, "title": "Show.S08.720p", "approved": false,
             "infoUrl": "magnet:?xt=urn:btih:0",
             "rejections": ["Not wanted in profile"], "releaseWeight": 2,
             "quality": {"quality": {"name": "HDTV-720p"}}},
            {"guid": "a", "indexerId": 1, "title": "Show.S08.1080p", "approved": true,
             "rejections": [], "releaseWeight": 1, "size": 1000, "infoUrl": "https://indexer.example/t/1",
             "quality": {"quality": {"name": "WEBDL-1080p"}}, "languages": [{"name": "English"}]},
            {"guid": "c", "indexerId": 2, "title": "Show.S08.2160p", "approved": false,
             "rejections": [{"reason": "Size too big", "type": "permanent"}]}
        ]))
        .unwrap();
        sort_releases(&mut releases);
        let order: Vec<&str> = releases.iter().map(|r| r.guid.as_str()).collect();
        assert_eq!(order, ["a", "b", "c"]);
        assert_eq!(releases[0].quality().as_deref(), Some("WEBDL-1080p"));
        assert_eq!(releases[0].languages(), ["English"]);
        assert_eq!(releases[2].rejections(), ["Size too big"]);
        assert_eq!(releases[0].page(), Some("https://indexer.example/t/1"));
        // Only web pages are opened.
        assert_eq!(releases[1].page(), None);
        assert_eq!(releases[2].page(), None);
    }

    #[test]
    fn ranks_a_release_s_quality() {
        let release = |quality: Value| -> Release {
            serde_json::from_value(json!({
                "guid": "a", "indexerId": 1, "title": "Show.S01", "quality": quality
            }))
            .unwrap()
        };
        let remux = release(json!({"quality": {"name": "Bluray-2160p Remux",
            "source": "blurayRaw", "resolution": 2160}}));
        assert_eq!((remux.resolution(), remux.source_rank()), (2160, 7));
        let web = release(json!({"quality": {"name": "WEBDL-1080p",
            "source": "web", "resolution": 1080}}));
        assert_eq!((web.resolution(), web.source_rank()), (1080, 5));
        let unknown = release(Value::Null);
        assert_eq!((unknown.resolution(), unknown.source_rank()), (0, 0));
        assert!(remux.home_release() && web.home_release() && !unknown.home_release());
        // Radarr's names.
        let source = |source: &str| release(json!({"quality": {"source": source}}));
        assert!(source("webdl").home_release() && source("bluray").home_release());
        assert!(!source("telesync").home_release() && !source("cam").home_release());
    }

    #[test]
    fn encodes_search_terms() {
        assert_eq!(encode("Frieren: Beyond"), "Frieren%3A%20Beyond");
        assert_eq!(encode("Amélie"), "Am%C3%A9lie");
    }

    #[test]
    fn normalizes_addresses() {
        assert_eq!(
            normalize_url(" moto-moto-srv.local:8989/ "),
            "http://moto-moto-srv.local:8989"
        );
        assert_eq!(
            normalize_url("https://arr.example.com/sonarr/"),
            "https://arr.example.com/sonarr"
        );
    }

    #[test]
    fn guesses_the_address_from_jellyfin() {
        assert_eq!(
            guess_url(Kind::Sonarr, "http://moto-moto-srv.local:8096").as_deref(),
            Some("http://moto-moto-srv.local:8989")
        );
        assert_eq!(
            guess_url(Kind::Radarr, "https://media.example.com/jellyfin").as_deref(),
            Some("http://media.example.com:7878")
        );
        assert_eq!(
            guess_url(Kind::Radarr, "http://192.168.1.10:8096/").as_deref(),
            Some("http://192.168.1.10:7878")
        );
    }

    #[test]
    fn formats_api_errors_without_blaming_the_address() {
        let base = "http://moto-moto-srv.local:8989";
        assert_eq!(
            api_error("Sonarr", base, "/system/status", 404, "<html>nope</html>"),
            "no Sonarr at http://moto-moto-srv.local:8989; check the address"
        );
        assert_eq!(
            api_error(
                "Sonarr",
                base,
                "/release",
                404,
                r#"{"message": "Unable to parse episodes in the release"}"#,
            ),
            "Unable to parse episodes in the release"
        );
        assert_eq!(
            api_error("Sonarr", base, "/release", 404, ""),
            "that release is no longer in Sonarr's search cache (or couldn't be matched); search again"
        );
        assert_eq!(
            api_error("Sonarr", base, "/release", 404, r#"{"message":"NotFound"}"#),
            "that release is no longer in Sonarr's search cache (or couldn't be matched); search again"
        );
        assert_eq!(
            api_error("Sonarr", base, "/series/99", 404, ""),
            "Sonarr answered HTTP 404 for /series/99"
        );
        assert_eq!(
            api_error(
                "Sonarr",
                base,
                "/release",
                400,
                r#"[{"errorMessage": "Invalid season"}]"#,
            ),
            "Sonarr answered HTTP 400: Invalid season"
        );
        assert_eq!(
            api_error("Sonarr", base, "/system/status", 401, ""),
            "Sonarr didn't accept the API key"
        );
    }

    #[test]
    fn distinguishes_stale_cache_404_from_other_errors() {
        assert!(is_stale_release_404(404, ""));
        assert!(is_stale_release_404(404, r#"{"message":"NotFound"}"#));
        assert!(is_stale_release_404(
            404,
            r#"{"message":"Release not found in cache"}"#
        ));
        assert!(is_stale_release_404(
            404,
            r#"{"title":"Not Found","status":404}"#
        ));
        assert!(!is_stale_release_404(
            404,
            r#"{"message":"Unable to parse episodes in the release"}"#
        ));
        assert!(!is_stale_release_404(500, ""));
    }

    #[test]
    fn detects_manual_override_404_and_builds_override_body() {
        assert!(is_manual_override_404(
            404,
            r#"{"message":"Unable to parse episodes in the release, will need to be manually provided"}"#
        ));
        assert!(is_manual_override_404(
            404,
            r#"{"message":"Unable to find matching series and episodes, will need to be manually provided"}"#
        ));
        assert!(is_manual_override_404(
            404,
            r#"{"message":"Unable to find matching movie, will need to be manually provided"}"#
        ));
        assert!(!is_manual_override_404(404, ""));
        assert!(!is_manual_override_404(
            404,
            r#"{"message":"Indexer disabled"}"#
        ));
        assert!(!is_manual_override_404(
            500,
            r#"{"message":"will need to be manually provided"}"#
        ));

        let with_quality: Release = serde_json::from_value(json!({
            "guid": "g1",
            "indexerId": 5,
            "title": "Nippon.Sangoku.S1",
            "quality": {"quality": {"id": 8, "name": "WEBDL-480p"}},
            "languages": [{"id": 1, "name": "Unknown"}],
        }))
        .unwrap();
        let no_quality: Release = serde_json::from_value(json!({
            "guid": "g2",
            "indexerId": 5,
            "title": "No.Quality",
        }))
        .unwrap();

        let season_target = Target::Season {
            series: 7,
            season: 1,
        };
        assert_eq!(
            override_grab_body(season_target, &with_quality, &[101, 102]).unwrap(),
            json!({
                "guid": "g1",
                "indexerId": 5,
                "shouldOverride": true,
                "seriesId": 7,
                "episodeIds": [101, 102],
                "quality": {"quality": {"id": 8, "name": "WEBDL-480p"}},
                "languages": [{"id": 1, "name": "Unknown"}],
            })
        );
        assert!(override_grab_body(season_target, &with_quality, &[]).is_none());
        assert!(override_grab_body(season_target, &no_quality, &[101]).is_none());

        let movie_target = Target::Movie { movie: 42 };
        assert_eq!(
            override_grab_body(movie_target, &with_quality, &[]).unwrap(),
            json!({
                "guid": "g1",
                "indexerId": 5,
                "shouldOverride": true,
                "movieId": 42,
                "quality": {"quality": {"id": 8, "name": "WEBDL-480p"}},
                "languages": [{"id": 1, "name": "Unknown"}],
            })
        );
        assert!(override_grab_body(movie_target, &no_quality, &[]).is_none());
    }

    #[test]
    fn matches_refreshed_release_safely() {
        let make = |guid: &str, indexer_id: i64, title: &str, size: u64, info_url: Option<&str>| {
            serde_json::from_value::<Release>(json!({
                "guid": guid,
                "indexerId": indexer_id,
                "title": title,
                "size": size,
                "infoUrl": info_url,
            }))
            .unwrap()
        };
        let wanted = make(
            "old-guid",
            2,
            "Show.S01.1080p",
            1000,
            Some("https://toloka.to/t123"),
        );

        // Exact (indexer_id, guid) wins.
        let exact = [
            make("old-guid", 2, "Other", 1, Some("https://toloka.to/t999")),
            make(
                "new-guid",
                2,
                "Show.S01.1080p",
                1000,
                Some("https://toloka.to/t123"),
            ),
        ];
        assert_eq!(
            find_matching_release(&exact, &wanted).unwrap().guid,
            "old-guid"
        );

        // Rotated guid falls back to unique infoUrl match.
        let by_page = [make(
            "rotated-guid",
            2,
            "Show.S01.1080p.Renamed",
            2000,
            Some("https://toloka.to/t123"),
        )];
        assert_eq!(
            find_matching_release(&by_page, &wanted).unwrap().guid,
            "rotated-guid"
        );

        // Falls back to unique (indexer_id, title, size).
        let wanted_no_page = make("old-guid", 2, "Show.S01.1080p", 1000, None);
        let by_title_size = [make("guid-b", 2, "Show.S01.1080p", 1000, None)];
        assert_eq!(
            find_matching_release(&by_title_size, &wanted_no_page)
                .unwrap()
                .guid,
            "guid-b"
        );

        // Ambiguous duplicate (indexer_id, title, size) refuses to guess.
        let ambiguous = [
            make("guid-1", 2, "Show.S01.1080p", 1000, None),
            make("guid-2", 2, "Show.S01.1080p", 1000, None),
        ];
        assert!(find_matching_release(&ambiguous, &wanted_no_page).is_none());
    }

    #[test]
    fn grab_for_recovers_from_stale_cache_and_fails_fast_on_parse_error() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let read_request = |stream: &mut std::net::TcpStream| -> (String, String) {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut chunk).unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
            let line = head.lines().next().unwrap_or("").to_string();
            let content_len = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            while buf.len() < header_end + content_len {
                let n = stream.read(&mut chunk).unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&chunk[..n]);
            }
            let body =
                String::from_utf8_lossy(&buf[header_end..header_end + content_len]).into_owned();
            (line, body)
        };
        let reply = |stream: &mut std::net::TcpStream, status: &str, body: &str| {
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        };

        let make_release = |guid: &str| {
            serde_json::from_value::<Release>(json!({
                "guid": guid,
                "indexerId": 5,
                "indexer": "Toloka.to",
                "title": "Show.S01.1080p",
                "size": 5000,
                "infoUrl": "https://toloka.to/t42",
                "quality": {"quality": {"id": 8, "name": "WEBDL-480p"}},
                "languages": [{"id": 1, "name": "Unknown"}],
            }))
            .unwrap()
        };

        // Case 1: stale-cache 404 triggers one re-search, matches rotated guid, retries POST.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_srv = seen.clone();
        let server = thread::spawn(move || {
            for i in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_request(&mut stream);
                seen_srv.lock().unwrap().push(req);
                match i {
                    0 => reply(&mut stream, "404 Not Found", ""),
                    1 => reply(
                        &mut stream,
                        "200 OK",
                        r#"[{"guid":"new-guid","indexerId":5,"indexer":"Toloka.to","title":"Show.S01.1080p","size":5000,"infoUrl":"https://toloka.to/t42"}]"#,
                    ),
                    _ => reply(&mut stream, "200 OK", "{}"),
                }
            }
        });

        let client = Client::new(Kind::Sonarr, &format!("http://{addr}"), "secret");
        let target = Target::Season {
            series: 7,
            season: 1,
        };
        let outcome = client.grab_for(target, &make_release("old-guid")).unwrap();
        server.join().unwrap();
        match outcome {
            GrabOutcome::Sent { guid, refreshed } => {
                assert_eq!(guid, "new-guid");
                assert_eq!(refreshed.unwrap().len(), 1);
            }
            GrabOutcome::Gone { .. } => panic!("expected Sent after refresh"),
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[0].0.starts_with("POST /api/v3/release "));
        assert!(
            seen[1]
                .0
                .starts_with("GET /api/v3/release?seriesId=7&seasonNumber=1 ")
        );
        assert!(seen[2].0.starts_with("POST /api/v3/release "));
        assert_eq!(
            serde_json::from_str::<Value>(&seen[2].1).unwrap(),
            json!({ "guid": "new-guid", "indexerId": 5 })
        );

        // Case 2: unparsed release 404 retries with shouldOverride using season episodes.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_srv = seen.clone();
        let server = thread::spawn(move || {
            for i in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_request(&mut stream);
                seen_srv.lock().unwrap().push(req);
                match i {
                    0 => reply(
                        &mut stream,
                        "404 Not Found",
                        r#"{"message":"Unable to parse episodes in the release, will need to be manually provided"}"#,
                    ),
                    1 => reply(
                        &mut stream,
                        "200 OK",
                        r#"[
                            {"id": 101, "seasonNumber": 1, "episodeNumber": 1, "hasFile": false},
                            {"id": 102, "seasonNumber": 1, "episodeNumber": 2, "hasFile": false},
                            {"id": 201, "seasonNumber": 2, "episodeNumber": 1, "hasFile": false}
                        ]"#,
                    ),
                    _ => reply(&mut stream, "200 OK", "{}"),
                }
            }
        });
        let client = Client::new(Kind::Sonarr, &format!("http://{addr}"), "secret");
        let outcome = client.grab_for(target, &make_release("old-guid")).unwrap();
        server.join().unwrap();
        match outcome {
            GrabOutcome::Sent { guid, refreshed } => {
                assert_eq!(guid, "old-guid");
                assert!(refreshed.is_none());
            }
            GrabOutcome::Gone { .. } => panic!("expected Sent via override"),
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[0].0.starts_with("POST /api/v3/release "));
        assert!(seen[1].0.starts_with("GET /api/v3/episode?seriesId=7 "));
        assert!(seen[2].0.starts_with("POST /api/v3/release "));
        assert_eq!(
            serde_json::from_str::<Value>(&seen[2].1).unwrap(),
            json!({
                "guid": "old-guid",
                "indexerId": 5,
                "shouldOverride": true,
                "seriesId": 7,
                "episodeIds": [101, 102],
                "quality": {"quality": {"id": 8, "name": "WEBDL-480p"}},
                "languages": [{"id": 1, "name": "Unknown"}],
            })
        );

        // Case 3: arbitrary non-cache, non-override 404 fails immediately without extra calls.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (line, _) = read_request(&mut stream);
            assert!(line.starts_with("POST /api/v3/release "));
            reply(
                &mut stream,
                "404 Not Found",
                r#"{"message":"Indexer disabled"}"#,
            );
        });
        let client = Client::new(Kind::Sonarr, &format!("http://{addr}"), "secret");
        let err = client
            .grab_for(target, &make_release("old-guid"))
            .unwrap_err();
        server.join().unwrap();
        assert_eq!(err.to_string(), "Indexer disabled");
    }

    #[test]
    fn override_season_episode_ids_guards_single_episodes() {
        let make_ep = |id: i64, season: u32, number: u32| Episode {
            id,
            season_number: season,
            episode_number: number,
            title: None,
            air_date_utc: None,
            has_file: false,
            overview: None,
            runtime: None,
            finale_type: None,
            absolute_episode_number: None,
            episode_file_id: 0,
        };
        let episodes = vec![make_ep(101, 1, 1), make_ep(102, 1, 2), make_ep(201, 2, 1)];
        let make_rel = |title: &str, full_season: bool| -> Release {
            serde_json::from_value(json!({
                "guid": "g",
                "indexerId": 1,
                "title": title,
                "fullSeason": full_season,
                "quality": {"quality": {"id": 8, "name": "WEBDL-1080p"}},
            }))
            .unwrap()
        };

        // Single-episode release sends only that episode id.
        assert_eq!(
            override_season_episode_ids(&make_rel("Show.S01E02.1080p", false), 1, &episodes),
            vec![102]
        );
        assert_eq!(
            override_season_episode_ids(&make_rel("Show - Серія 02 [1080p]", false), 1, &episodes),
            vec![102]
        );

        // Full season packs (flag or title marker) send all season episodes.
        assert_eq!(
            override_season_episode_ids(&make_rel("Show.2026.1080p", true), 1, &episodes),
            vec![101, 102]
        );
        assert_eq!(
            override_season_episode_ids(
                &make_rel("Nippon Sangoku (S1) (2026) WEB-DL 1080", false),
                1,
                &episodes
            ),
            vec![101, 102]
        );
        assert_eq!(
            override_season_episode_ids(&make_rel("Show Season 1 [1080p]", false), 1, &episodes),
            vec![101, 102]
        );
        assert_eq!(
            override_season_episode_ids(&make_rel("Show 01-02 [1080p]", false), 1, &episodes),
            vec![101, 102]
        );

        // A number after the season is one episode of it, a range or a
        // finished count isn't.
        let claimed = |title: &str| {
            let second: Vec<Episode> = (1..=12).map(|n| make_ep(200 + n, 2, n as u32)).collect();
            override_season_episode_ids(&make_rel(title, false), 2, &second)
        };
        for title in [
            "[SubsPlease] Show S2 - 05 (1080p) [ABCD1234].mkv",
            "Show Season 2 - 05 [1080p]",
            "Шоу (Сезон 2) 05 [1080p]",
        ] {
            assert_eq!(claimed(title), [205], "{title}");
        }
        for title in [
            "Show S2 01-12 [1080p]",
            "Show (S2) (2026) WEB-DL 1080",
            "Шоу (Сезон 2) (12 з 12)",
            "Шоу (Сезон 2) (1-12 з 12)",
        ] {
            assert_eq!(claimed(title).len(), 12, "{title}");
        }
        assert_eq!(
            claimed("Шоу (Сезон 2) (1-5 з 12)"),
            [201, 202, 203, 204, 205]
        );

        // Ambiguous non-season release refuses to claim the whole season.
        assert!(
            override_season_episode_ids(&make_rel("Show.2026.1080p", false), 1, &episodes)
                .is_empty()
        );

        // Wrong-season release refuses to override.
        assert!(
            override_season_episode_ids(&make_rel("Show.S02E01.1080p", false), 1, &episodes)
                .is_empty()
        );
    }
}
