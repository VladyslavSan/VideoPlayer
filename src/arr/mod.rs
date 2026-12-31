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
mod library;
mod metadata;
mod picture;
mod release_tags;
mod replace;
mod seasons;
pub use activity::{Download, Event, Recent, State as DownloadState, Subject};
pub use add::{AddOptions, Candidate, Monitor, Setup};
#[cfg(test)]
pub use add::{Habits, RootFolder, Tag};
pub use library::{Art, Have, MovieState, Tracked};
pub use metadata::{Collection, CollectionMovie, MetaEpisode, show_episodes};
pub use picture::readable;
pub use release_tags::tags as release_tags;
pub use replace::{Replacement, Step as ReplaceStep, Target, step as replace_step};
pub use seasons::{SeasonSummary, format_date, next_airing, parse_utc, season_end, summarize};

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

    /// Sends the request; the answer, once it says it went through.
    fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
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
        match response.status().as_u16() {
            200..=299 => {}
            401 => bail!("{name} didn't accept the API key"),
            404 => bail!("no {name} at {}; check the address", self.base),
            code => {
                let detail = response.body_mut().read_to_string().unwrap_or_default();
                bail!(
                    "{name} answered HTTP {code} {}",
                    detail.chars().take(200).collect::<String>()
                )
            }
        }
        Ok(response)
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

    /// Sends a release to the download client, like the download button in
    /// Sonarr's interactive search.
    pub fn grab(&self, release: &Release) -> Result<()> {
        let body = json!({ "guid": release.guid, "indexerId": release.indexer_id });
        let _: Value = self.patient().request("POST", "/release", Some(&body))?;
        Ok(())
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
}
