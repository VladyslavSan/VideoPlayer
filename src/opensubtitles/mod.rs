//! Subtitles from OpenSubtitles.com, through its REST API (v1): searching
//! for a video's subtitles in one language, and downloading one.
//!
//! The API wants an app key (`Api-Key`) on every call; searching needs
//! nothing more, downloading needs a signed-in user too, and counts
//! against that user's daily downloads. Searches match the exact file by
//! its hash where they can (`hash`), else the movie or episode by its
//! IMDb/TMDB ids, else by name.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use ureq::Agent;

pub mod hash;
mod languages;
mod lookup;

pub use languages::{LANGUAGES, Language, language, language_for_track};
pub use lookup::{HashFrom, IdsFrom, Known, Video};

const API: &str = "https://api.opensubtitles.com/api/v1";
/// The API asks every app to name itself.
const USER_AGENT: &str = concat!("VideoPlayer v", env!("CARGO_PKG_VERSION"));
const TIMEOUT: Duration = Duration::from_secs(20);
/// Sign-ins last a day; one is made again a while before it runs out.
const SIGN_IN_KEPT: Duration = Duration::from_secs(23 * 60 * 60);
/// The most result pages read for one search (each holds up to 60).
const MOST_PAGES: u32 = 3;
/// The largest subtitle file taken.
const MOST_BYTES: u64 = 8 << 20;

/// Where the API is: `VIDEO_PLAYER_OPENSUBTITLES_URL` points tests at a
/// fake one.
fn api() -> String {
    std::env::var("VIDEO_PLAYER_OPENSUBTITLES_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .map(|url| url.trim_end_matches('/').to_string())
        .unwrap_or_else(|| API.to_string())
}

/// An OpenSubtitles user, and the app key to reach the API with.
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    pub api_key: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("username", &self.username)
            .finish_non_exhaustive()
    }
}

/// How many downloads the user has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    /// A day's downloads.
    pub allowed: Option<i64>,
    /// Left until the count starts again.
    pub remaining: Option<i64>,
}

/// What to search for: a movie or an episode, in one language.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    /// OpenSubtitles' hash of the video file.
    pub hash: Option<String>,
    /// The movie's IMDb/TMDB ids, or the show's for an episode.
    pub imdb: Option<String>,
    pub tmdb: Option<String>,
    /// Season and episode, for an episode.
    pub episode: Option<(u16, u16)>,
    /// The movie's or the show's name, for when there are no ids.
    pub title: String,
    pub year: Option<u16>,
    /// An OpenSubtitles language code ("en", "pt-br").
    pub language: String,
}

/// A query string value as the API wants it: lower case, encoded.
fn encode(value: &str) -> String {
    value
        .to_lowercase()
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// An IMDb id as the API wants it: the number alone ("tt0111161" is 111161).
fn imdb_number(id: &str) -> Option<String> {
    let digits = id.trim().trim_start_matches("tt").trim_start_matches('0');
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| digits.to_string())
}

impl Query {
    /// Whether the search goes by the video's ids rather than its name.
    fn has_ids(&self) -> bool {
        self.imdb.as_deref().and_then(imdb_number).is_some()
            || self.tmdb.as_deref().is_some_and(|id| !id.trim().is_empty())
    }

    /// Whether a result found by name is of this video: the API matches
    /// names word by word, so "Weathering with You" also finds "Fighting
    /// with My Family". It's the film of that name (from about that year),
    /// or for an episode, the show of that name.
    fn named_by(&self, feature: &Feature) -> bool {
        let named = if self.episode.is_some() {
            &feature.parent_title
        } else {
            &feature.title
        };
        let same_year = match (self.episode, self.year, feature.year) {
            (None, Some(year), Some(theirs)) => i64::from(year).abs_diff(theirs) <= 1,
            _ => true,
        };
        named
            .as_deref()
            .is_some_and(|name| plain(name) == plain(&self.title))
            && same_year
    }
    /// The search's query string. The API answers a query whose names
    /// aren't in alphabetical order, or whose values aren't lower case,
    /// with a redirect to the one that is: so it's written that way.
    fn query_string(&self, page: u32) -> String {
        let mut params: Vec<(&str, String)> = vec![("languages", self.language.clone())];
        if let Some(hash) = &self.hash {
            params.push(("moviehash", hash.clone()));
        }
        let imdb = self.imdb.as_deref().and_then(imdb_number);
        let tmdb = self.tmdb.clone().filter(|id| !id.trim().is_empty());
        let has_ids = self.has_ids();
        match self.episode {
            Some((season, episode)) => {
                params.push(("type", "episode".into()));
                params.push(("season_number", season.to_string()));
                params.push(("episode_number", episode.to_string()));
                params.extend(imdb.map(|id| ("parent_imdb_id", id)));
                params.extend(tmdb.map(|id| ("parent_tmdb_id", id)));
            }
            None => {
                params.push(("type", "movie".into()));
                params.extend(imdb.map(|id| ("imdb_id", id)));
                params.extend(tmdb.map(|id| ("tmdb_id", id)));
                if !has_ids {
                    params.extend(self.year.map(|year| ("year", year.to_string())));
                }
            }
        }
        if !has_ids && !self.title.trim().is_empty() {
            params.push(("query", self.title.trim().to_string()));
        }
        if page > 1 {
            params.push(("page", page.to_string()));
        }
        params.sort_by(|a, b| a.0.cmp(b.0));
        params
            .iter()
            .map(|(name, value)| format!("{name}={}", encode(value)))
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// A subtitle found for the video.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub file_id: i64,
    /// The release it was made for ("Movie.2019.1080p.BluRay.x264-GRP").
    pub release: String,
    pub file_name: String,
    pub language: String,
    pub downloads: i64,
    /// Made for this very file: its hash matches.
    pub matches_file: bool,
    pub hearing_impaired: bool,
    /// Translated by a machine or an AI rather than a person.
    pub machine_translated: bool,
    pub ai_translated: bool,
    /// Uploaded by someone OpenSubtitles trusts.
    pub trusted: bool,
    /// Only the parts in a foreign language.
    pub foreign_parts_only: bool,
}

impl Found {
    /// What its row is called: the release, else the file.
    pub fn name(&self) -> &str {
        if self.release.trim().is_empty() {
            &self.file_name
        } else {
            &self.release
        }
    }
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    data: Vec<Entry>,
    #[serde(default)]
    total_pages: u32,
}

#[derive(Deserialize)]
struct Entry {
    attributes: Attributes,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Attributes {
    language: Option<String>,
    download_count: Option<i64>,
    hearing_impaired: Option<bool>,
    ai_translated: Option<bool>,
    machine_translated: Option<bool>,
    moviehash_match: Option<bool>,
    from_trusted: Option<bool>,
    foreign_parts_only: Option<bool>,
    release: Option<String>,
    feature_details: Option<Feature>,
    files: Vec<FileEntry>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Feature {
    season_number: Option<i64>,
    episode_number: Option<i64>,
    /// The film's or the episode's name, and the episode's show's.
    title: Option<String>,
    parent_title: Option<String>,
    year: Option<i64>,
}

/// A name with only its letters and digits, in lower case, to compare.
fn plain(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Deserialize)]
struct FileEntry {
    file_id: Option<i64>,
    #[serde(default)]
    file_name: Option<String>,
}

/// The results of a search worth showing, best first: made for this file,
/// then by people rather than machines, then trusted, then most downloaded.
/// An episode's results are only of that episode.
fn results(entries: Vec<Entry>, query: &Query) -> Vec<Found> {
    let mut found: Vec<Found> = entries
        .into_iter()
        .filter_map(|entry| {
            let a = entry.attributes;
            let matches_file = a.moviehash_match.unwrap_or(false);
            if !query.has_ids()
                && !matches_file
                && !a
                    .feature_details
                    .as_ref()
                    .is_some_and(|feature| query.named_by(feature))
            {
                return None;
            }
            if let (Some((season, episode)), Some(feature)) = (query.episode, &a.feature_details)
                && (feature
                    .season_number
                    .is_some_and(|n| n != i64::from(season))
                    || feature
                        .episode_number
                        .is_some_and(|n| n != i64::from(episode)))
            {
                return None;
            }
            let file = a.files.into_iter().next()?;
            Some(Found {
                file_id: file.file_id?,
                release: a.release.unwrap_or_default(),
                file_name: file.file_name.unwrap_or_default(),
                language: a.language.unwrap_or_else(|| query.language.clone()),
                downloads: a.download_count.unwrap_or(0),
                matches_file,
                hearing_impaired: a.hearing_impaired.unwrap_or(false),
                machine_translated: a.machine_translated.unwrap_or(false),
                ai_translated: a.ai_translated.unwrap_or(false),
                trusted: a.from_trusted.unwrap_or(false),
                foreign_parts_only: a.foreign_parts_only.unwrap_or(false),
            })
        })
        .collect();
    let mut seen = std::collections::HashSet::new();
    found.retain(|f| seen.insert(f.file_id));
    found.sort_by_key(|f| {
        (
            !f.matches_file,
            f.machine_translated || f.ai_translated,
            !f.trusted,
            std::cmp::Reverse(f.downloads),
        )
    });
    found
}

/// A downloaded subtitle file.
#[derive(Debug, Clone)]
pub struct Downloaded {
    pub bytes: Vec<u8>,
    pub file_name: String,
    /// Downloads left today, as the API counted after this one.
    pub remaining: Option<i64>,
}

#[derive(Deserialize)]
struct Link {
    link: Option<String>,
    file_name: Option<String>,
    remaining: Option<i64>,
}

#[derive(Deserialize)]
struct SignedIn {
    token: String,
    user: Option<User>,
}

#[derive(Deserialize)]
struct User {
    allowed_downloads: Option<i64>,
    remaining_downloads: Option<i64>,
}

/// Sign-ins made, by user name, with when each was made: the API limits
/// how often one may sign in, and a sign-in lasts a day.
fn sign_ins() -> &'static Mutex<HashMap<String, (String, Instant)>> {
    static SIGN_INS: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();
    SIGN_INS.get_or_init(Mutex::default)
}

/// Why the API refused, in words for the person using the app.
fn refusal(status: u16, body: &str, signing_in: bool) -> anyhow::Error {
    let said = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .or_else(|| v.get("errors").and_then(|e| e.get(0)))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let said_lower = said.to_lowercase();
    // A missing or unknown key is "You cannot consume this service".
    let mentions_key = said_lower.contains("api key") || said_lower.contains("cannot consume");
    match status {
        401 | 403 if mentions_key => anyhow!("OpenSubtitles didn't accept the API key."),
        400 | 401 if signing_in => {
            anyhow!("OpenSubtitles didn't accept that username and password.")
        }
        401 => anyhow!("OpenSubtitles signed you out; sign in again in Settings → Playback."),
        403 => anyhow!(
            "OpenSubtitles refused: {}",
            if said.is_empty() { "forbidden" } else { &said }
        ),
        406 => anyhow!("You've used today's OpenSubtitles downloads; more come tomorrow."),
        429 => anyhow!("OpenSubtitles is busy. Try again in a moment."),
        500..=599 => anyhow!("OpenSubtitles isn't answering properly ({status}). Try again later."),
        _ if said.is_empty() => anyhow!("OpenSubtitles answered {status}."),
        _ => anyhow!("OpenSubtitles answered {status}: {said}"),
    }
}

#[derive(Clone)]
pub struct Client {
    agent: Agent,
    base: String,
    api_key: String,
}

impl Client {
    pub fn new(api_key: &str) -> Self {
        let agent = Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .http_status_as_error(false)
            .user_agent(USER_AGENT)
            .build()
            .into();
        Self {
            agent,
            base: api(),
            api_key: api_key.trim().to_string(),
        }
    }

    /// A call to the API: its answer's JSON, or why it refused.
    fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
        signing_in: bool,
    ) -> Result<T> {
        let url = format!("{}{path}", self.base);
        let bearer = token.map(|t| format!("Bearer {t}"));
        let mut response = match (method, body) {
            ("GET", _) => {
                let mut request = self
                    .agent
                    .get(&url)
                    .header("Api-Key", &self.api_key)
                    .header("Accept", "application/json");
                if let Some(bearer) = &bearer {
                    request = request.header("Authorization", bearer);
                }
                request.call()
            }
            (_, body) => {
                let mut request = self
                    .agent
                    .post(&url)
                    .header("Api-Key", &self.api_key)
                    .header("Accept", "application/json");
                if let Some(bearer) = &bearer {
                    request = request.header("Authorization", bearer);
                }
                request.send_json(body.unwrap_or(Value::Null))
            }
        }
        .map_err(|e| anyhow!("couldn't reach OpenSubtitles: {e}"))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .with_config()
            .limit(MOST_BYTES)
            .read_to_string()
            .unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(refusal(status, &text, signing_in));
        }
        serde_json::from_str(&text).context("OpenSubtitles sent an answer this app can't read")
    }

    /// Signs in; the sign-in is kept for a day, and how many downloads the
    /// user has comes with it.
    pub fn sign_in(&self, username: &str, password: &str) -> Result<Quota> {
        let body = json!({ "username": username.trim(), "password": password });
        let signed: SignedIn = self.call("POST", "/login", None, Some(body), true)?;
        sign_ins()
            .lock()
            .unwrap()
            .insert(username.trim().to_string(), (signed.token, Instant::now()));
        Ok(signed.user.map_or(
            Quota {
                allowed: None,
                remaining: None,
            },
            |user| Quota {
                allowed: user.allowed_downloads,
                remaining: user.remaining_downloads,
            },
        ))
    }

    /// Checks that OpenSubtitles takes the API key, with a call that
    /// costs no downloads.
    pub fn check_key(&self) -> Result<()> {
        self.call::<Value>("GET", "/infos/formats", None, None, false)?;
        Ok(())
    }

    /// Forgets the user's sign-in (signing out in Settings).
    pub fn forget(username: &str) {
        sign_ins().lock().unwrap().remove(username.trim());
    }

    /// The user's sign-in: the one kept, else a new one.
    fn token(&self, account: &Account) -> Result<String> {
        let kept = sign_ins()
            .lock()
            .unwrap()
            .get(account.username.trim())
            .filter(|(_, at)| at.elapsed() < SIGN_IN_KEPT)
            .map(|(token, _)| token.clone());
        if let Some(token) = kept {
            return Ok(token);
        }
        self.sign_in(&account.username, &account.password)?;
        sign_ins()
            .lock()
            .unwrap()
            .get(account.username.trim())
            .map(|(token, _)| token.clone())
            .context("the sign-in wasn't kept")
    }

    /// The subtitles for `query`, best first.
    pub fn search(&self, query: &Query) -> Result<Vec<Found>> {
        let mut entries = Vec::new();
        let mut page = 1;
        loop {
            let path = format!("/subtitles?{}", query.query_string(page));
            let answer: Page = self.call("GET", &path, None, None, false)?;
            entries.extend(answer.data);
            if page >= answer.total_pages.min(MOST_PAGES) {
                break;
            }
            page += 1;
        }
        Ok(results(entries, query))
    }

    /// Downloads a subtitle file; it counts as one of the user's downloads.
    /// Downloads a subtitle file: as the signed-in `account`, or with no
    /// account, which OpenSubtitles allows a few times a day.
    pub fn download(&self, account: Option<&Account>, file_id: i64) -> Result<Downloaded> {
        let body = json!({ "file_id": file_id });
        let link = match account {
            Some(account) => {
                let token = self.token(account)?;
                let answer =
                    self.call::<Link>("POST", "/download", Some(&token), Some(body.clone()), false);
                // A sign-in the API has forgotten: sign in again, once.
                if answer
                    .as_ref()
                    .is_err_and(|e| e.to_string().contains("signed you out"))
                {
                    Self::forget(&account.username);
                    let token = self.token(account)?;
                    self.call("POST", "/download", Some(&token), Some(body), false)?
                } else {
                    answer?
                }
            }
            None => self
                .call::<Link>("POST", "/download", None, Some(body), false)
                .map_err(|e| {
                    if e.to_string().contains("used today's") {
                        anyhow!(
                            "You've used today's OpenSubtitles downloads without an account. \
                             Sign in under Settings → Playback for more, or try tomorrow."
                        )
                    } else {
                        e
                    }
                })?,
        };
        // Only over TLS; plain http only from a fake API on a test machine.
        let testing = self.base.starts_with("http://");
        let url = link
            .link
            .filter(|l| l.starts_with("https://") || (testing && l.starts_with("http://")));
        let Some(url) = url else {
            bail!("OpenSubtitles didn't give a link to the file");
        };
        let mut response = self
            .agent
            .get(&url)
            .call()
            .map_err(|e| anyhow!("couldn't download the subtitles: {e}"))?;
        if !response.status().is_success() {
            bail!("couldn't download the subtitles ({})", response.status());
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MOST_BYTES)
            .read_to_vec()
            .context("couldn't download the subtitles")?;
        if bytes.is_empty() {
            bail!("the subtitle file is empty");
        }
        Ok(Downloaded {
            bytes,
            file_name: link.file_name.unwrap_or_default(),
            remaining: link.remaining,
        })
    }
}

/// Where a downloaded subtitle is kept while its video plays: `folder`,
/// named after its file id, with the file's own extension (SRT if it has
/// none worth keeping).
pub fn file_for(folder: &std::path::Path, found: &Found, file_name: &str) -> PathBuf {
    let extension = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| ["srt", "ass", "ssa", "vtt", "sub"].contains(&e.as_str()))
        .unwrap_or_else(|| "srt".into());
    folder.join(format!("opensubtitles-{}.{extension}", found.file_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query() -> Query {
        Query {
            language: "en".into(),
            title: "Weathering With You".into(),
            year: Some(2019),
            ..Query::default()
        }
    }

    fn by_ids() -> Query {
        Query {
            imdb: Some("tt9426210".into()),
            ..query()
        }
    }

    #[test]
    fn a_query_is_in_alphabetical_order_and_lower_case() {
        let movie = Query {
            hash: Some("8E245D9679D31E12".into()),
            imdb: Some("tt9426210".into()),
            ..query()
        };
        assert_eq!(
            movie.query_string(1),
            "imdb_id=9426210&languages=en&moviehash=8e245d9679d31e12&type=movie"
        );
        // Without ids: the name and year.
        assert_eq!(
            query().query_string(2),
            "languages=en&page=2&query=weathering+with+you&type=movie&year=2019"
        );
        let episode = Query {
            title: "SPY x FAMILY".into(),
            episode: Some((1, 23)),
            tmdb: Some("120089".into()),
            language: "pt-br".into(),
            ..Query::default()
        };
        assert_eq!(
            episode.query_string(1),
            "episode_number=23&languages=pt-br&parent_tmdb_id=120089&season_number=1&type=episode"
        );
    }

    #[test]
    fn results_put_the_ones_made_for_this_file_first() {
        let page: Page = serde_json::from_value(json!({
            "total_pages": 1,
            "data": [
                {"attributes": {"language": "en", "download_count": 900, "release": "Popular",
                    "files": [{"file_id": 1, "file_name": "a.srt"}]}},
                {"attributes": {"language": "en", "download_count": 10, "release": "Exact",
                    "moviehash_match": true, "files": [{"file_id": 2, "file_name": "b.srt"}]}},
                {"attributes": {"language": "en", "download_count": 5000, "release": "Machine",
                    "machine_translated": true, "files": [{"file_id": 3}]}},
                {"attributes": {"language": "en", "download_count": 50, "release": "Trusted",
                    "from_trusted": true, "files": [{"file_id": 4}]}},
                {"attributes": {"release": "No file", "files": []}},
                {"attributes": {"release": "Again", "files": [{"file_id": 1}]}}
            ]
        }))
        .unwrap();
        let found = results(page.data, &by_ids());
        let names: Vec<&str> = found.iter().map(|f| f.name()).collect();
        assert_eq!(names, ["Exact", "Trusted", "Popular", "Machine"]);
        assert!(found[0].matches_file);
    }

    #[test]
    fn an_episode_s_results_are_of_that_episode() {
        let page: Page = serde_json::from_value(json!({
            "data": [
                {"attributes": {"release": "E23", "feature_details": {"season_number": 1, "episode_number": 23},
                    "files": [{"file_id": 1}]}},
                {"attributes": {"release": "E22", "feature_details": {"season_number": 1, "episode_number": 22},
                    "files": [{"file_id": 2}]}},
                {"attributes": {"release": "Unknown", "files": [{"file_id": 3}]}}
            ]
        }))
        .unwrap();
        let episode = Query {
            episode: Some((1, 23)),
            ..by_ids()
        };
        let names: Vec<String> = results(page.data, &episode)
            .into_iter()
            .map(|f| f.release)
            .collect();
        assert_eq!(names, ["E23", "Unknown"]);
    }

    #[test]
    fn a_search_by_name_keeps_only_that_video() {
        let page: Page = serde_json::from_value(json!({
            "data": [
                {"attributes": {"release": "Right", "feature_details":
                    {"title": "Weathering with You", "year": 2019}, "files": [{"file_id": 1}]}},
                {"attributes": {"release": "Other film", "feature_details":
                    {"title": "Fighting with My Family", "year": 2019}, "files": [{"file_id": 2}]}},
                {"attributes": {"release": "Remake", "feature_details":
                    {"title": "Weathering With You!", "year": 2031}, "files": [{"file_id": 3}]}},
                {"attributes": {"release": "Made for the file", "moviehash_match": true,
                    "feature_details": {"title": "Tenki no Ko"}, "files": [{"file_id": 4}]}},
                {"attributes": {"release": "Nameless", "files": [{"file_id": 5}]}}
            ]
        }))
        .unwrap();
        let by_name = Query {
            imdb: None,
            tmdb: None,
            title: "Weathering With You".into(),
            year: Some(2019),
            ..query()
        };
        let names: Vec<String> = results(page.data, &by_name)
            .into_iter()
            .map(|f| f.release)
            .collect();
        assert_eq!(names, ["Made for the file", "Right"]);
    }

    #[test]
    fn an_episode_found_by_name_is_of_that_show() {
        let page: Page = serde_json::from_value(json!({
            "data": [
                {"attributes": {"release": "Show", "feature_details": {"parent_title": "Tuning Show",
                    "title": "Pilot", "season_number": 1, "episode_number": 1}, "files": [{"file_id": 1}]}},
                {"attributes": {"release": "Looney", "feature_details": {"parent_title": "The Looney Tunes Show",
                    "title": "Best Friends", "season_number": 1, "episode_number": 1}, "files": [{"file_id": 2}]}}
            ]
        }))
        .unwrap();
        let by_name = Query {
            imdb: None,
            tmdb: None,
            title: "Tuning Show".into(),
            episode: Some((1, 1)),
            ..query()
        };
        let names: Vec<String> = results(page.data, &by_name)
            .into_iter()
            .map(|f| f.release)
            .collect();
        assert_eq!(names, ["Show"]);
    }

    #[test]
    fn refusals_say_what_to_do() {
        assert_eq!(
            refusal(401, r#"{"message":"Invalid username/password"}"#, true).to_string(),
            "OpenSubtitles didn't accept that username and password."
        );
        assert_eq!(
            refusal(
                403,
                r#"{"message":"You cannot consume this service, invalid API key"}"#,
                false
            )
            .to_string(),
            "OpenSubtitles didn't accept the API key."
        );
        assert!(refusal(406, "{}", false).to_string().contains("today's"));
        assert_eq!(
            refusal(
                403,
                r#"{"message":"You cannot consume this service"}"#,
                false
            )
            .to_string(),
            "OpenSubtitles didn't accept the API key."
        );
        assert!(refusal(429, "", false).to_string().contains("busy"));
    }

    #[test]
    fn a_downloaded_file_keeps_its_kind() {
        let found = Found {
            file_id: 7,
            release: String::new(),
            file_name: String::new(),
            language: "en".into(),
            downloads: 0,
            matches_file: false,
            hearing_impaired: false,
            machine_translated: false,
            ai_translated: false,
            trusted: false,
            foreign_parts_only: false,
        };
        let folder = std::path::Path::new("subs");
        assert_eq!(
            file_for(folder, &found, "Movie.EN.ASS"),
            folder.join("opensubtitles-7.ass")
        );
        assert_eq!(
            file_for(folder, &found, "Movie.txt"),
            folder.join("opensubtitles-7.srt")
        );
    }

    #[test]
    fn named_by_handles_extreme_year_without_overflow() {
        let q = Query {
            title: "Heat".into(),
            year: Some(1995),
            episode: None,
            ..query()
        };
        let feature = Feature {
            title: Some("Heat".into()),
            parent_title: None,
            year: Some(i64::MIN),
            season_number: None,
            episode_number: None,
        };
        assert!(!q.named_by(&feature));
    }
}
