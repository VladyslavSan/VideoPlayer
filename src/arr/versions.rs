//! Bookkeeping and instant switching for downloaded Sonarr/Radarr versions.
//!
//! Download clients (such as qBittorrent) keep finished torrents for seeding,
//! so versions downloaded before can be found in the history of Sonarr or
//! Radarr and imported again without downloading them.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::Value;

use super::activity::quality_name;
use super::manual_import::{
    ManualImportItem, episode_count, plan_manual_import_explained, plan_movie_import,
};
use super::replace::release_key;
use super::seasons::parse_utc;
use super::{Client, Release, Target};

/// Whether a remembered version's files are still on disk in the downloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiskAvailability {
    Checking,
    OnDisk,
    Missing,
    /// The app couldn't say.
    Unknown,
}

/// How much of a version is what the library has now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InUse {
    #[default]
    No,
    /// Some of its episodes were replaced by other versions' since.
    Partly,
    Fully,
}

/// One version recorded in the local ledger for a movie or show season.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedVersion {
    pub id: i64,
    pub server: i64,
    pub target: Target,
    pub version_key: String,
    pub download_id: Option<String>,
    pub release_title: String,
    pub torrent_title: Option<String>,
    pub folder_path: Option<String>,
    pub file_paths: Vec<String>,
    pub indexer: Option<String>,
    pub quality: Option<String>,
    pub languages: Vec<String>,
    pub size: u64,
    pub first_seen: i64,
    pub last_used: i64,
    pub in_use: InUse,
}

impl DownloadedVersion {
    /// Builds a stable deduplication key preferring `download_id`, then
    /// normalized release title, then remote folder path.
    pub fn make_version_key(
        download_id: Option<&str>,
        release_title: &str,
        folder_path: Option<&str>,
    ) -> String {
        if let Some(dl) = download_id.map(str::trim).filter(|s| !s.is_empty()) {
            return format!("dl:{}", dl.to_ascii_lowercase());
        }
        let rk = release_key(release_title);
        if !rk.is_empty() {
            return format!("rel:{rk}");
        }
        format!("path:{}", folder_path.unwrap_or("").trim())
    }

    /// True when `title` matches either the tracker release title or torrent name.
    pub fn matches_release(&self, title: &str) -> bool {
        let wanted = release_key(title);
        if wanted.is_empty() {
            return false;
        }
        release_key(&self.release_title) == wanted
            || self
                .torrent_title
                .as_deref()
                .is_some_and(|t| release_key(t) == wanted)
    }

    /// Constructs a ledger entry right when the user grabs a release.
    pub fn from_grabbed_release(server: i64, target: Target, release: &Release, now: i64) -> Self {
        let indexer = (!release.indexer.trim().is_empty()).then(|| release.indexer.clone());
        Self {
            id: 0,
            server,
            target,
            version_key: Self::make_version_key(None, &release.title, None),
            download_id: None,
            release_title: release.title.clone(),
            torrent_title: None,
            folder_path: None,
            file_paths: Vec::new(),
            indexer,
            quality: release.quality(),
            languages: release.languages(),
            size: release.size,
            first_seen: now,
            last_used: now,
            in_use: InUse::No,
        }
    }
}

/// Pure-string parent directory helper that preserves Linux (`/`) and Windows
/// (`\`) separators regardless of which OS VideoPlayer is running on.
fn remote_parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let idx = trimmed.rfind(['/', '\\'])?;
    if idx == 0 {
        return Some(trimmed[..1].to_string());
    }
    let parent = &trimmed[..idx];
    if parent.ends_with(':') {
        return Some(format!("{parent}\\"));
    }
    Some(parent.to_string())
}

/// Last path component of a remote path (preserving Linux `/` and Windows `\`).
fn remote_basename(path: &str) -> Option<&str> {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    trimmed.rsplit(['/', '\\']).next().filter(|s| !s.is_empty())
}

/// True when `path` is inside `folder` (case-insensitive, separator-agnostic).
fn path_in_folder(path: &str, folder: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    };
    let f = norm(folder);
    let p = norm(path);
    !f.is_empty() && p.strip_prefix(&f).is_some_and(|rest| rest.starts_with('/'))
}

/// Deepest common parent directory across remote file paths.
fn common_parent_dir(paths: &[String]) -> Option<String> {
    let mut parents = paths.iter().filter_map(|p| remote_parent_dir(p));
    let mut common = parents.next()?;
    for next in parents {
        if common == next {
            continue;
        }
        let sep = if common.contains('\\') || next.contains('\\') {
            '\\'
        } else {
            '/'
        };
        let a: Vec<&str> = common.split(['/', '\\']).collect();
        let b: Vec<&str> = next.split(['/', '\\']).collect();
        let shared = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
        if shared == 0 {
            return None;
        }
        let joined = a[..shared].join(&sep.to_string());
        if joined.is_empty() {
            common = sep.to_string();
        } else {
            common = joined;
        }
    }
    Some(common)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryEntry {
    event_type: String,
    #[serde(default)]
    date: String,
    #[serde(default)]
    download_id: Option<String>,
    #[serde(default)]
    source_title: Option<String>,
    #[serde(default)]
    episode_id: Option<i64>,
    #[serde(default)]
    quality: Option<Value>,
    #[serde(default)]
    languages: Option<Vec<Value>>,
    #[serde(default)]
    data: Value,
}

impl HistoryEntry {
    fn is_grab(&self) -> bool {
        self.event_type == "grabbed"
    }

    fn is_import(&self) -> bool {
        matches!(
            self.event_type.as_str(),
            "downloadFolderImported" | "seriesFolderImported" | "movieFolderImported"
        )
    }

    fn at(&self) -> i64 {
        parse_utc(&self.date).unwrap_or(0)
    }

    fn download_id(&self) -> Option<&str> {
        non_empty(self.download_id.as_deref())
    }

    fn title(&self) -> Option<&str> {
        non_empty(self.source_title.as_deref())
    }

    /// A detail of the event: where a file came from, say.
    fn detail(&self, name: &str) -> Option<&str> {
        non_empty(self.data[name].as_str())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaFileInfo {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    season_number: Option<u32>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    relative_path: Option<String>,
    #[serde(default)]
    scene_name: Option<String>,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    quality: Option<Value>,
    #[serde(default)]
    languages: Option<Vec<Value>>,
}

/// A version being put together from what the app remembers of it.
struct Draft {
    version: DownloadedVersion,
    /// The release's name, from when it was grabbed.
    grabbed_as: Option<String>,
    /// What an import of it was called: one file's name.
    imported_as: Option<String>,
    /// The episodes it was imported for (see `Import::what`).
    imported: HashSet<String>,
    last_import: i64,
}

impl Draft {
    fn new(server: i64, target: Target, key: String, download_id: Option<&str>, at: i64) -> Self {
        Self {
            version: DownloadedVersion {
                id: 0,
                server,
                target,
                version_key: key,
                download_id: download_id.map(String::from),
                release_title: String::new(),
                torrent_title: None,
                folder_path: None,
                file_paths: Vec::new(),
                indexer: None,
                quality: None,
                languages: Vec::new(),
                size: 0,
                first_seen: at,
                last_used: at,
                in_use: InUse::No,
            },
            grabbed_as: None,
            imported_as: None,
            imported: HashSet::new(),
            last_import: 0,
        }
    }

    /// Names it once all its files are known: by its release, and by its
    /// folder (or its only file) where that says something else.
    fn name(&mut self) {
        let version = &mut self.version;
        version.folder_path = common_parent_dir(&version.file_paths);
        let several = version.file_paths.len() > 1;
        let folder = version.folder_path.as_deref().and_then(remote_basename);
        let inside = match several {
            true => folder.map(String::from).or(self.imported_as.take()),
            false => self.imported_as.take(),
        };
        version.release_title = self
            .grabbed_as
            .take()
            .or_else(|| inside.clone())
            .unwrap_or_default();
        version.torrent_title =
            inside.filter(|name| release_key(name) != release_key(&version.release_title));
    }
}

/// The last import of an episode (or the movie): whose file it is now,
/// unless that file is gone.
struct Import {
    key: String,
    file: i64,
    path: String,
}

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|s| !s.is_empty())
}

fn parse_languages(langs: Option<&Vec<Value>>) -> Vec<String> {
    langs
        .into_iter()
        .flatten()
        .filter_map(|l| l["name"].as_str().or_else(|| l.as_str()).map(String::from))
        .collect()
}

fn parse_json_u64(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_i64().filter(|n| *n > 0).map(|n| n as u64))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        .unwrap_or(0)
}

fn normalize_path(path: &str) -> String {
    path.trim().to_lowercase()
}

/// Which version an event is about. An import that isn't of a tracked
/// download (switching back to a version is one) has no download id, and is
/// told of file by file: it belongs to the version those files are of.
fn version_key_of(entry: &HistoryEntry, drafts: &HashMap<String, Draft>) -> Option<String> {
    if let Some(id) = entry.download_id() {
        return Some(format!("dl:{}", id.to_ascii_lowercase()));
    }
    if entry.is_import()
        && let Some(file) = entry.detail("droppedPath")
    {
        let owner = drafts
            .iter()
            .filter(|(_, draft)| draft.version.file_paths.iter().any(|p| p == file))
            .max_by_key(|(key, draft)| (draft.last_import, *key));
        return match owner {
            Some((key, _)) => Some(key.clone()),
            None => Some(format!("path:{}", remote_parent_dir(file)?)),
        };
    }
    let name = release_key(entry.title()?);
    (!name.is_empty()).then(|| format!("rel:{name}"))
}

/// What the apps answer, as an HTTP 500, when they trip over missing data.
const NULL_REFERENCE: &str = "Object reference not set";

impl Client {
    /// Discovers versions for `target` from Sonarr/Radarr history, active media
    /// files, and current queue entries.
    pub fn discover_versions(&self, server: i64, target: Target) -> Result<Vec<DownloadedVersion>> {
        let history_path = match target {
            Target::Season { series, season } => {
                format!("/history/series?seriesId={series}&seasonNumber={season}")
            }
            Target::Movie { movie } => format!("/history/movie?movieId={movie}"),
        };
        let mut history: Vec<HistoryEntry> = self.slow().get(&history_path)?;
        history.retain(|e| e.is_grab() || e.is_import());
        // Oldest first: a later import of an episode took over from earlier ones.
        history.sort_by_key(HistoryEntry::at);

        let mut drafts: HashMap<String, Draft> = HashMap::new();
        let mut last_imports: HashMap<String, Import> = HashMap::new();
        for entry in &history {
            let Some(key) = version_key_of(entry, &drafts) else {
                continue;
            };
            let at = entry.at();
            let draft = drafts.entry(key.clone()).or_insert_with(|| {
                Draft::new(server, target, key.clone(), entry.download_id(), at)
            });
            let version = &mut draft.version;
            version.last_used = version.last_used.max(at);
            if version.quality.is_none() {
                version.quality = entry.quality.as_ref().and_then(quality_name);
            }
            if version.languages.is_empty() {
                version.languages = parse_languages(entry.languages.as_ref());
            }
            if entry.is_grab() {
                draft.grabbed_as = entry.title().map(String::from);
                if version.indexer.is_none() {
                    version.indexer = entry.detail("indexer").map(String::from);
                }
                if version.size == 0 {
                    version.size = parse_json_u64(&entry.data["size"]);
                }
                continue;
            }
            draft.last_import = at;
            draft.imported_as = entry.title().map(String::from);
            if let Some(file) = entry.detail("droppedPath")
                && !version.file_paths.iter().any(|p| p == file)
            {
                version.file_paths.push(file.to_string());
            }
            let path = entry
                .detail("importedPath")
                .map(normalize_path)
                .unwrap_or_default();
            let what = match (target, entry.episode_id) {
                (Target::Movie { .. }, _) => "movie".to_string(),
                (_, Some(episode)) => format!("episode {episode}"),
                (_, None) => path.clone(),
            };
            draft.imported.insert(what.clone());
            let import = Import {
                key,
                file: parse_json_u64(&entry.data["fileId"]) as i64,
                path,
            };
            last_imports.insert(what, import);
        }
        for draft in drafts.values_mut() {
            draft.name();
        }

        let active_files = self.active_files(target)?;
        mark_in_use(&mut drafts, &last_imports, &active_files);
        if !active_files.is_empty() && drafts.values().all(|d| d.version.in_use == InUse::No) {
            let current = unknown_current(server, target, &active_files);
            drafts.insert(current.version.version_key.clone(), current);
        }

        // Merge any finished or blocked downloads currently sitting in the queue.
        for dl in self.downloads_of(target).unwrap_or_default() {
            let Some(dl_id) = non_empty(dl.download_id.as_deref()) else {
                continue;
            };
            if dl.sizeleft > 0.0 && dl.state != super::DownloadState::ImportBlocked {
                continue;
            }
            let key = format!("dl:{}", dl_id.to_ascii_lowercase());
            let version = &mut drafts
                .entry(key.clone())
                .or_insert_with(|| {
                    Draft::new(server, target, key, Some(dl_id), crate::library::now())
                })
                .version;
            if version.quality.is_none() {
                version.quality = dl.quality;
            }
            if version.size == 0 {
                version.size = dl.size.max(0.0) as u64;
            }
            if version.release_title.is_empty() {
                version.release_title = dl.release;
            } else if version.torrent_title.is_none()
                && !dl.release.trim().is_empty()
                && release_key(&version.release_title) != release_key(&dl.release)
            {
                version.torrent_title = Some(dl.release);
            }
        }

        let mut versions: Vec<DownloadedVersion> =
            drafts.into_values().map(|d| d.version).collect();
        versions.sort_by(|a, b| {
            b.last_used
                .cmp(&a.last_used)
                .then_with(|| a.version_key.cmp(&b.version_key))
        });
        Ok(versions)
    }

    /// The files the library has of `target` now.
    fn active_files(&self, target: Target) -> Result<Vec<MediaFileInfo>> {
        let mut files: Vec<MediaFileInfo> = self.get(&match target {
            Target::Movie { movie } => format!("/moviefile?movieId={movie}"),
            Target::Season { series, .. } => format!("/episodefile?seriesId={series}"),
        })?;
        if let Target::Season { season, .. } = target {
            files.retain(|f| f.season_number == Some(season));
        }
        Ok(files)
    }

    /// The files of `version` that are still in the download folder, and its
    /// download's id while the app still follows it.
    fn fetch_version_import_items(
        &self,
        target: Target,
        version: &DownloadedVersion,
    ) -> Result<(Vec<ManualImportItem>, Option<String>)> {
        // A single file is asked for by itself: its folder may hold every
        // other download there is.
        let place = match &version.file_paths[..] {
            [only] => Some(only.as_str()),
            _ => version.folder_path.as_deref(),
        };
        let mut failed = None;
        // The app looked where the files were, and nothing is there.
        let mut gone = false;
        if let Some(place) = non_empty(place) {
            match self.manual_import_for(None, Some(place), target) {
                Ok(mut items) => {
                    let found = items.len();
                    if !version.file_paths.is_empty() {
                        let ours: HashSet<String> = version
                            .file_paths
                            .iter()
                            .map(|p| normalize_path(p))
                            .collect();
                        items.retain(|item| ours.contains(&normalize_path(&item.path)));
                    }
                    eprintln!(
                        "[versions] {place:?}: {found} file(s), {} of this version",
                        items.len()
                    );
                    if !items.is_empty() {
                        return Ok((items, None));
                    }
                    gone = true;
                }
                Err(e) => failed = Some(e),
            }
        }
        // By id, the app only answers for downloads it still follows.
        if let Some(id) = non_empty(version.download_id.as_deref()) {
            let items = match self.manual_import_for(Some(id), None, target) {
                // Some versions of Radarr trip over a download that was
                // removed from the client, instead of listing nothing.
                Err(e) if gone && format!("{e:#}").contains(NULL_REFERENCE) => Vec::new(),
                answer => answer?,
            };
            if !items.is_empty() {
                return Ok((items, Some(id.to_string())));
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok((Vec::new(), None)),
        }
    }

    /// Whether all of `version`'s files are still in the download folder.
    pub fn check_version_on_disk(
        &self,
        target: Target,
        version: &DownloadedVersion,
    ) -> Result<bool> {
        let (items, _) = self.fetch_version_import_items(target, version)?;
        Ok(items.len() >= version.file_paths.len().max(1))
    }

    /// Puts an already-downloaded `version` in the library, in place of what
    /// `target` has of the same episodes, and checks that it got there. The
    /// files are hardlinked or copied, never moved out of the download folder.
    pub fn switch_to_version(&self, target: Target, version: &DownloadedVersion) -> Result<String> {
        let (items, download_id) = self.fetch_version_import_items(target, version)?;
        if items.is_empty() {
            bail!("Its files are no longer in the download folder.");
        }
        if items.len() < version.file_paths.len() {
            bail!(
                "Only {} of its {} files are still in the download folder.",
                items.len(),
                version.file_paths.len()
            );
        }
        // Never "import" the library's own files, whatever the app answered.
        if download_id.is_none()
            && let Some(folder) = non_empty(version.folder_path.as_deref())
            && items.iter().any(|item| !path_in_folder(&item.path, folder))
        {
            bail!("Can't switch safely: the app listed files outside the download folder.");
        }
        let folder_name = version.folder_path.as_deref().and_then(remote_basename);
        eprintln!(
            "[versions] switching {target:?} to '{}' ({} file(s))",
            version.release_title,
            items.len(),
        );
        match target {
            Target::Season { series, season } => {
                let episodes = self.episodes(series)?;
                let mut plan = plan_manual_import_explained(
                    &items,
                    series,
                    season,
                    &episodes,
                    download_id.as_deref().unwrap_or(""),
                    true,
                )
                .and_then(|plan| plan.check_keeps_episodes(&episodes, season).map(|()| plan))
                .map_err(|reason| anyhow::anyhow!("Can't switch safely: {reason}"))?;
                if let Some(name) = folder_name {
                    for file in &mut plan.files {
                        if file["folderName"].as_str().unwrap_or("").is_empty() {
                            file["folderName"] = name.into();
                        }
                    }
                }
                self.import_over(target, &plan)?;
                Ok(format!("Switched {}.", episode_count(plan.mapped_episodes)))
            }
            Target::Movie { movie } => {
                let plan = plan_movie_import(&items, movie, download_id.as_deref(), folder_name)
                    .map_err(|reason| anyhow::anyhow!("Can't switch safely: {reason}"))?;
                self.import_over(target, &plan)?;
                Ok("Switched the movie.".into())
            }
        }
    }
}

/// Marks the versions the library's files are of: an episode is its last
/// import's, if that file is still there.
fn mark_in_use(
    drafts: &mut HashMap<String, Draft>,
    last_imports: &HashMap<String, Import>,
    active: &[MediaFileInfo],
) {
    let ids: HashSet<i64> = active.iter().map(|f| f.id).filter(|id| *id > 0).collect();
    let paths: HashSet<String> = active
        .iter()
        .filter_map(|f| non_empty(f.path.as_deref()).map(normalize_path))
        .collect();
    // By file id where the app gives one, as files get renamed.
    let is_here = |import: &Import| ids.contains(&import.file) || paths.contains(&import.path);
    for (key, draft) in drafts.iter_mut() {
        let here = draft
            .imported
            .iter()
            .filter_map(|what| last_imports.get(what))
            .filter(|import| is_here(import));
        let (ours, others): (Vec<&Import>, Vec<&Import>) = here.partition(|i| i.key == *key);
        draft.version.in_use = match (ours.is_empty(), others.is_empty()) {
            (true, _) => InUse::No,
            (false, true) => InUse::Fully,
            (false, false) => InUse::Partly,
        };
    }
    if drafts.values().any(|d| d.version.in_use != InUse::No) {
        return;
    }
    // Imported before the history starts: by the release's name.
    let releases: HashSet<String> = active
        .iter()
        .filter_map(|f| f.scene_name.as_deref().map(release_key))
        .filter(|k| !k.is_empty())
        .collect();
    let named = drafts
        .values_mut()
        .map(|d| &mut d.version)
        .filter(|v| {
            releases.contains(&release_key(&v.release_title))
                || (v.torrent_title.as_deref()).is_some_and(|t| releases.contains(&release_key(t)))
        })
        .max_by(|a, b| (a.last_used, &a.version_key).cmp(&(b.last_used, &b.version_key)));
    if let Some(version) = named {
        version.in_use = InUse::Fully;
    }
}

/// What the library has, when the history doesn't know where it's from.
fn unknown_current(server: i64, target: Target, active: &[MediaFileInfo]) -> Draft {
    let sample = &active[0];
    let title = non_empty(sample.scene_name.as_deref())
        .or_else(|| non_empty(sample.relative_path.as_deref()))
        .unwrap_or("Current version");
    let key = DownloadedVersion::make_version_key(None, title, None);
    let mut draft = Draft::new(server, target, key, None, crate::library::now());
    let version = &mut draft.version;
    version.release_title = title.to_string();
    version.quality = sample.quality.as_ref().and_then(quality_name);
    version.languages = parse_languages(sample.languages.as_ref());
    version.size = active.iter().map(|f| f.size).sum();
    version.in_use = InUse::Fully;
    draft
}

#[cfg(test)]
mod tests {
    use super::super::fake::{SEASON, Sonarr};
    use super::*;
    use crate::library::Db;
    use serde_json::json;

    /// The versions as the panel lists them: discovered, then saved.
    fn listed(sonarr: &Sonarr, db: &Db) -> Vec<DownloadedVersion> {
        let found = sonarr.client().discover_versions(1, SEASON).unwrap();
        db.sync_downloaded_versions(1, SEASON, &found).unwrap();
        db.downloaded_versions(1, SEASON).unwrap()
    }

    fn summary(versions: &[DownloadedVersion]) -> Vec<(&str, InUse)> {
        versions
            .iter()
            .map(|v| (v.release_title.as_str(), v.in_use))
            .collect()
    }

    fn version(versions: &[DownloadedVersion], title: &str) -> DownloadedVersion {
        let found = versions.iter().find(|v| v.release_title == title);
        found.expect(title).clone()
    }

    fn two_packs() -> Sonarr {
        Sonarr::with(3, |s| {
            s.download("A", "Show S01 Alpha", 1..=3);
            s.download("B", "Show S01 Bravo", 1..=3);
        })
    }

    #[test]
    fn remote_parent_dir_preserves_linux_and_windows_separators() {
        let parent = |path: &str| remote_parent_dir(path);
        assert_eq!(parent("/data/a/01.mkv").as_deref(), Some("/data/a"));
        assert_eq!(
            parent("D:\\Dl\\Show\\1.mkv").as_deref(),
            Some("D:\\Dl\\Show")
        );
        let common = |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
            common_parent_dir(&paths)
        };
        assert_eq!(
            common(&["/d/p/1.mkv", "/d/p/2.mkv"]).as_deref(),
            Some("/d/p")
        );
        assert_eq!(
            common(&["/d/p/a/1.mkv", "/d/p/b/2.mkv"]).as_deref(),
            Some("/d/p")
        );
    }

    #[test]
    fn switching_back_and_forth_keeps_the_list_as_it_was() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let (alpha, bravo) = ("Show S01 Alpha", "Show S01 Bravo");
        let versions = listed(&sonarr, &db);
        assert_eq!(
            summary(&versions),
            [(bravo, InUse::Fully), (alpha, InUse::No)]
        );
        for (to, from) in [(alpha, bravo), (bravo, alpha), (alpha, bravo)] {
            let versions = listed(&sonarr, &db);
            let said = sonarr
                .client()
                .switch_to_version(SEASON, &version(&versions, to))
                .unwrap();
            assert_eq!(said, "Switched 3 episodes.");
            assert_eq!(
                summary(&listed(&sonarr, &db)),
                [(to, InUse::Fully), (from, InUse::No)]
            );
        }
        // Sonarr replaces the files itself, one by one.
        assert!(!sonarr.deleted());
    }

    #[test]
    fn a_partly_failed_import_is_reported_as_such() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        sonarr.state.lock().unwrap().failing = [2, 3].into();
        let error = sonarr
            .client()
            .switch_to_version(SEASON, &alpha)
            .unwrap_err()
            .to_string();
        assert!(error.contains("only imported 1 of 3 episodes"), "{error}");
        assert!(error.contains("Still the old file: 2, 3"), "{error}");
        assert!(!sonarr.deleted());
        assert_eq!(sonarr.state.lock().unwrap().library.len(), 3);
        // The list says which episodes are whose, as far as it can.
        assert_eq!(
            summary(&listed(&sonarr, &db)),
            [
                ("Show S01 Alpha", InUse::Partly),
                ("Show S01 Bravo", InUse::Partly)
            ]
        );
    }

    #[test]
    fn weekly_episodes_are_each_in_use_and_switched_alone() {
        let sonarr = Sonarr::with(3, |s| {
            s.download("W1", "Show S01E01 Old", [1]);
            for n in 1..=3 {
                s.download(&format!("N{n}"), &format!("Show S01E0{n} New"), [n]);
            }
        });
        let db = Db::open_in_memory().unwrap();
        let versions = listed(&sonarr, &db);
        assert_eq!(
            summary(&versions),
            [
                ("Show S01E03 New", InUse::Fully),
                ("Show S01E02 New", InUse::Fully),
                ("Show S01E01 New", InUse::Fully),
                ("Show S01E01 Old", InUse::No),
            ]
        );
        let before = sonarr.state.lock().unwrap().library.clone();
        let old = version(&versions, "Show S01E01 Old");
        let said = sonarr.client().switch_to_version(SEASON, &old).unwrap();
        assert_eq!(said, "Switched 1 episode.");
        let after = sonarr.state.lock().unwrap().library.clone();
        assert_ne!(before[&1], after[&1]);
        assert_eq!((&before[&2], &before[&3]), (&after[&2], &after[&3]));
        // A lone file is asked for by itself, not by the folder it's in.
        let state = sonarr.state.lock().unwrap();
        let lists = state.asked.iter().filter(|a| a.contains("/manualimport"));
        assert!(lists.clone().count() > 0);
        assert!(
            lists.clone().all(|a| a.ends_with(".mkv")),
            "{:?}",
            state.asked
        );
    }

    #[test]
    fn refuses_a_version_that_lost_files() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        let client = sonarr.client();
        assert!(client.check_version_on_disk(SEASON, &alpha).unwrap());
        sonarr
            .state
            .lock()
            .unwrap()
            .disk
            .remove("/downloads/Show S01 Alpha/Show S01 Alpha - 02.mkv");
        assert!(!client.check_version_on_disk(SEASON, &alpha).unwrap());
        let error = client.switch_to_version(SEASON, &alpha).unwrap_err();
        assert!(
            error.to_string().contains("Only 2 of its 3 files"),
            "{error}"
        );
        assert!(!sonarr.imported());
    }

    #[test]
    fn waits_for_a_slow_import() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        sonarr.state.lock().unwrap().slow = 2;
        sonarr.client().switch_to_version(SEASON, &alpha).unwrap();
        let state = sonarr.state.lock().unwrap();
        let polls = state.asked.iter().filter(|a| *a == "GET /command/7");
        assert_eq!(polls.count(), 3);
    }

    #[test]
    fn a_pack_is_named_by_its_release_and_folder() {
        let sonarr = Sonarr::with(2, |s| {
            s.download("A", "Три нації багряного сонця [РГ]", 1..=2);
            for event in &mut s.history {
                if event["eventType"] == "grabbed" {
                    event["sourceTitle"] = "Nippon Sangoku (S1)".into();
                }
            }
        });
        let versions = sonarr.client().discover_versions(1, SEASON).unwrap();
        assert_eq!(versions[0].release_title, "Nippon Sangoku (S1)");
        assert_eq!(
            versions[0].torrent_title.as_deref(),
            Some("Три нації багряного сонця [РГ]")
        );
        assert_eq!(versions[0].indexer.as_deref(), Some("Nyaa"));
        assert_eq!(versions[0].size, 6000);
    }

    #[test]
    fn a_forgotten_version_stays_away_until_downloaded_again() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        db.forget_downloaded_version(1, SEASON, &alpha.version_key, alpha.last_used)
            .unwrap();
        assert_eq!(
            summary(&listed(&sonarr, &db)),
            [("Show S01 Bravo", InUse::Fully)]
        );
        sonarr
            .state
            .lock()
            .unwrap()
            .download("A", "Show S01 Alpha", 1..=3);
        assert_eq!(listed(&sonarr, &db).len(), 2);
    }

    #[test]
    fn finished_downloads_waiting_in_the_queue_are_listed() {
        let sonarr = Sonarr::with(1, |s| {
            s.queue.push(json!({
                "id": 2, "downloadId": "NEW", "seriesId": 417, "series": {"title": "Show"},
                "episode": {"seasonNumber": 1, "episodeNumber": 1}, "title": "Show S01 New",
                "trackedDownloadState": "importBlocked", "status": "completed",
                "size": 6300, "sizeleft": 0,
            }));
        });
        let versions = sonarr.client().discover_versions(1, SEASON).unwrap();
        assert_eq!(summary(&versions), [("Show S01 New", InUse::No)]);
        assert_eq!(versions[0].version_key, "dl:new");
    }

    #[test]
    fn a_failed_check_is_an_error_not_a_missing_file() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        let client = sonarr.client();
        drop(sonarr);
        assert!(client.check_version_on_disk(SEASON, &alpha).is_err());
    }

    #[test]
    fn a_download_removed_from_the_client_is_missing_even_if_the_app_trips_over_it() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let mut alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        alpha.download_id = Some("GONE".into());
        sonarr.state.lock().unwrap().trips_over = Some("GONE".into());
        let client = sonarr.client();
        assert!(client.check_version_on_disk(SEASON, &alpha).unwrap());
        sonarr.state.lock().unwrap().disk.clear();
        assert!(!client.check_version_on_disk(SEASON, &alpha).unwrap());
        // Nothing says so if it's not known where the files were.
        (alpha.folder_path, alpha.file_paths) = (None, Vec::new());
        assert!(client.check_version_on_disk(SEASON, &alpha).is_err());
    }

    #[test]
    fn never_imports_files_outside_the_download_folder() {
        let (sonarr, db) = (two_packs(), Db::open_in_memory().unwrap());
        let mut alpha = version(&listed(&sonarr, &db), "Show S01 Alpha");
        alpha.folder_path = Some("/downloads/Elsewhere".into());
        alpha.file_paths = vec!["/downloads/Show S01 Alpha/Show S01 Alpha - 01.mkv".into()];
        let error = sonarr.client().switch_to_version(SEASON, &alpha);
        assert!(error.unwrap_err().to_string().contains("outside"));
        assert!(!sonarr.imported());
    }

    #[test]
    fn a_movie_is_switched_and_checked() {
        let item = |path: &str, rejection: &str| -> ManualImportItem {
            serde_json::from_value(json!({
                "path": path, "relativePath": path.rsplit('/').next(),
                "quality": {"quality": {"id": 7}}, "languages": null,
                "rejections": [{"reason": rejection}],
            }))
            .unwrap()
        };
        let better = "Not an upgrade for existing movie file. Existing quality: Bluray-1080p";
        let plan = |items: &[ManualImportItem]| plan_movie_import(items, 42, None, Some("Heat"));
        let movie = item("/dl/Heat/Heat.1995.mkv", better);
        let found = plan(&[movie.clone(), item("/dl/Heat/sample.mkv", "Sample")]).unwrap();
        let file = &found.files[0];
        assert_eq!(file["path"], "/dl/Heat/Heat.1995.mkv");
        assert_eq!(
            (&file["movieId"], &file["folderName"]),
            (&json!(42), &json!("Heat"))
        );
        assert!(file.get("downloadId").is_none());
        assert!(plan(&[movie.clone(), item("/dl/Heat/Other.mkv", better)]).is_err());
        assert!(plan(&[item("/dl/Heat/Heat.1995.mkv", "No audio tracks detected")]).is_err());
        assert!(plan(&[]).is_err());
    }
}
