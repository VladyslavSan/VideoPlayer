//! Automated episode mapping for Sonarr's `ManualImport` API when Sonarr
//! cannot parse filenames in a finished download (common with non-English /
//! Cyrillic packs or bare-numbered anime folders).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::replace::Import;
use super::{Client, Download, Episode, Kind, Subject, Target, encode};

/// How long an import may run before the app stops waiting for it.
pub const COMMAND_MAX: Duration = Duration::from_secs(3 * 60 * 60);
/// Answers missed in a row before the import counts as lost track of.
const COMMAND_UNANSWERED: u32 = 20;

/// "1 episode", "3 episodes".
pub fn episode_count(count: usize) -> String {
    format!("{count} episode{}", if count == 1 { "" } else { "s" })
}

/// Deserializes JSON `null` as `T::default()` (Sonarr v4 can return `null`
/// for list or integer fields on unparsed files).
fn null_as_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// One candidate file returned by `GET /api/v3/manualimport`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManualImportItem {
    pub path: String,
    #[serde(default)]
    pub relative_path: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub folder_name: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub episodes: Vec<ManualImportEpisode>,
    #[serde(default)]
    pub quality: Option<Value>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub languages: Vec<Value>,
    #[serde(default)]
    pub release_group: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub indexer_flags: i64,
    #[serde(default)]
    pub release_type: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub rejections: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ManualImportEpisode {
    pub id: i64,
    pub season_number: u32,
}

/// A validated, unambiguous `ManualImport` payload ready to submit to Sonarr.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPlan {
    pub files: Vec<Value>,
    pub mapped_episodes: usize,
    pub episode_ids: Vec<i64>,
}

impl ImportPlan {
    /// Verifies this plan imports a replacement for every episode currently
    /// owned by `old_here` in `season`, returning a human-readable reason if not.
    pub fn check_covers_old_files(
        &self,
        old_here: &[i64],
        episodes: &[Episode],
        season: u32,
    ) -> std::result::Result<(), String> {
        if old_here.is_empty() {
            return Ok(());
        }
        let plan_set: HashSet<i64> = self.episode_ids.iter().copied().collect();
        let season_eps: Vec<&Episode> = episodes
            .iter()
            .filter(|e| e.season_number == season)
            .collect();
        let has_file_ids = season_eps.iter().any(|e| e.episode_file_id > 0);
        if has_file_ids {
            let mut total: HashSet<i64> = HashSet::new();
            let mut covered: HashSet<i64> = HashSet::new();
            for &old_id in old_here {
                let mut matched_any = false;
                for ep in season_eps.iter().filter(|e| e.episode_file_id == old_id) {
                    matched_any = true;
                    total.insert(ep.id);
                    if plan_set.contains(&ep.id) {
                        covered.insert(ep.id);
                    }
                }
                if !matched_any {
                    return Err(format!(
                        "couldn't verify coverage for existing file {old_id}"
                    ));
                }
            }
            if covered.len() < total.len() {
                return Err(format!(
                    "download only covers {} of {} existing episode(s)",
                    covered.len(),
                    total.len()
                ));
            }
            Ok(())
        } else {
            let existing_ids: HashSet<i64> = season_eps
                .iter()
                .filter(|e| e.has_file)
                .map(|e| e.id)
                .collect();
            let covered = existing_ids.intersection(&plan_set).count();
            if covered < existing_ids.len() {
                return Err(format!(
                    "download only covers {covered} of {} existing episode(s)",
                    existing_ids.len()
                ));
            }
            if plan_set.len() < old_here.len() {
                return Err(format!(
                    "download only covers {} of {} existing file(s)",
                    plan_set.len(),
                    old_here.len()
                ));
            }
            Ok(())
        }
    }

    /// Verifies no episode loses its file without getting a new one: a file
    /// holding several episodes goes away as soon as one of them is imported.
    pub fn check_keeps_episodes(
        &self,
        episodes: &[Episode],
        season: u32,
    ) -> std::result::Result<(), String> {
        let here = || episodes.iter().filter(|e| e.season_number == season);
        let replaced: HashSet<i64> = here()
            .filter(|e| e.episode_file_id > 0 && self.episode_ids.contains(&e.id))
            .map(|e| e.episode_file_id)
            .collect();
        match here()
            .find(|e| replaced.contains(&e.episode_file_id) && !self.episode_ids.contains(&e.id))
        {
            Some(lost) => Err(format!(
                "episode {} shares a file with one being replaced, and this download doesn't have it",
                lost.episode_number
            )),
            None => Ok(()),
        }
    }

    /// True when this plan imports a replacement for every episode currently
    /// owned by `old_here` in `season`. Refuses partial replacements so old
    /// files are never deleted for episodes the download doesn't cover.
    #[cfg(test)]
    pub fn covers_old_files(&self, old_here: &[i64], episodes: &[Episode], season: u32) -> bool {
        self.check_covers_old_files(old_here, episodes, season)
            .is_ok()
    }
}

/// Outcome of Stage A explicit episode marker parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExplicitParse {
    Matched(Vec<u32>),
    WrongSeason,
    None,
}

/// Outcome of checking whether a blocked Sonarr download can be auto-imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoImportOutcome {
    Triggered(usize),
    Skipped,
}

impl Client {
    /// Files Sonarr sees inside a finished download folder.
    pub(super) fn manual_import_files(
        &self,
        download_id: &str,
        series_id: Option<i64>,
    ) -> Result<Vec<ManualImportItem>> {
        let mut path = format!(
            "/manualimport?downloadId={}&filterExistingFiles=false",
            encode(download_id)
        );
        if let Some(series_id) = series_id {
            path.push_str(&format!("&seriesId={series_id}"));
        }
        self.slow().get(&path)
    }

    /// Files Sonarr or Radarr sees for a download id and/or remote folder path.
    ///
    /// Upstream Sonarr and Radarr `ManualImportController.GetMediaFiles` ignore
    /// `folder` whenever `seriesId`/`movieId` is supplied without `downloadId`
    /// (returning existing library files instead), so target ids are only sent
    /// when `download_id` is non-empty.
    pub(super) fn manual_import_for(
        &self,
        download_id: Option<&str>,
        folder: Option<&str>,
        target: Target,
    ) -> Result<Vec<ManualImportItem>> {
        let mut path = "/manualimport?filterExistingFiles=false".to_string();
        let has_dl = download_id.is_some_and(|s| !s.is_empty());
        if let Some(dl) = download_id.filter(|s| !s.is_empty()) {
            path.push_str(&format!("&downloadId={}", encode(dl)));
        }
        if let Some(dir) = folder.filter(|s| !s.is_empty()) {
            path.push_str(&format!("&folder={}", encode(dir)));
        }
        if has_dl {
            match target {
                Target::Season { series, .. } => path.push_str(&format!("&seriesId={series}")),
                Target::Movie { movie } => path.push_str(&format!("&movieId={movie}")),
            }
        }
        self.slow().get(&path)
    }

    /// Computes a safe, unambiguous `ManualImport` plan without sending it.
    pub fn plan_auto_manual_import(
        &self,
        download_id: &str,
        series_id: i64,
        season: u32,
        allow_existing: bool,
    ) -> Result<Option<ImportPlan>> {
        Ok(self
            .plan_manual_import_explained(download_id, series_id, season, allow_existing)?
            .ok())
    }

    /// Computes a safe `ManualImport` plan, returning a clear user-facing
    /// reason when the download cannot be imported automatically.
    pub fn plan_manual_import_explained(
        &self,
        download_id: &str,
        series_id: i64,
        season: u32,
        allow_existing: bool,
    ) -> Result<std::result::Result<ImportPlan, String>> {
        if self.kind != Kind::Sonarr {
            return Ok(Err("ManualImport is only supported for Sonarr".into()));
        }
        let items = self.manual_import_files(download_id, Some(series_id))?;
        let episodes = self.episodes(series_id)?;
        Ok(plan_manual_import_explained(
            &items,
            series_id,
            season,
            &episodes,
            download_id,
            allow_existing,
        ))
    }

    /// Computes a replacement `ManualImport` plan and verifies coverage,
    /// returning a clear user-facing reason if unsafe.
    pub fn plan_replacement_manual_import_explained(
        &self,
        download_id: &str,
        series_id: i64,
        season: u32,
        old_here: &[i64],
    ) -> Result<std::result::Result<ImportPlan, String>> {
        if self.kind != Kind::Sonarr {
            return Ok(Err("ManualImport is only supported for Sonarr".into()));
        }
        let items = self.manual_import_files(download_id, Some(series_id))?;
        let episodes = self.episodes(series_id)?;
        let plan = match plan_manual_import_explained(
            &items,
            series_id,
            season,
            &episodes,
            download_id,
            true,
        ) {
            Ok(plan) => plan,
            Err(reason) => return Ok(Err(reason)),
        };
        if let Err(reason) = plan
            .check_covers_old_files(old_here, &episodes, season)
            .and_then(|()| plan.check_keeps_episodes(&episodes, season))
        {
            return Ok(Err(reason));
        }
        Ok(Ok(plan))
    }

    /// Submits a validated `ManualImport` command with the given `importMode`
    /// (`"copy"`, `"move"`, or `"auto"`), returning the queued command id when present.
    pub fn run_manual_import_with_mode(
        &self,
        files: &[Value],
        import_mode: &str,
    ) -> Result<Option<i64>> {
        let command = json!({
            "name": "ManualImport",
            "importMode": import_mode,
            "files": files,
        });
        let resp: Value = self.request("POST", "/command", Some(&command))?;
        Ok(resp["id"].as_i64())
    }

    /// Submits a validated `ManualImport` command in `"copy"` mode (hardlinks
    /// when enabled on the same filesystem and never moves files out of the
    /// download client).
    pub fn run_manual_import(&self, files: &[Value]) -> Result<()> {
        let _ = self.run_manual_import_with_mode(files, "copy")?;
        Ok(())
    }

    /// Starts importing `plan` over whatever `target` has now.
    ///
    /// Nothing is deleted beforehand: Sonarr and Radarr replace each old file
    /// themselves as its new one is imported, so a file that can't be read
    /// (or an app that stops) never costs the ones not reached yet.
    pub fn start_import(&self, target: Target, plan: &ImportPlan) -> Result<Import> {
        let before = self.files(target)?;
        let command = self.run_manual_import_with_mode(&plan.files, "copy")?;
        Ok(Import {
            command,
            episodes: plan.episode_ids.clone(),
            before,
        })
    }

    /// How a started import ended, or `None` while it goes on.
    pub fn import_ended(
        &self,
        target: Target,
        import: &Import,
    ) -> Result<Option<std::result::Result<(), String>>> {
        let ended = match import.command.map(|id| self.command_ended(id)) {
            None => Ok(()),
            Some(Ok(Some(ended))) => ended,
            Some(Ok(None)) => return Ok(None),
            // The app forgets old commands: what's there now tells, too.
            Some(Err(e)) => match self.check_imported(target, import) {
                Ok(Ok(())) => Ok(()),
                _ => return Err(e),
            },
        };
        match ended {
            Ok(()) => self.check_imported(target, import).map(Some),
            failed => Ok(Some(failed)),
        }
    }

    /// Checks that everything `import` was of really got a new file, as the
    /// app calls a command completed even when files in it failed.
    fn check_imported(
        &self,
        target: Target,
        import: &Import,
    ) -> Result<std::result::Result<(), String>> {
        let app = self.kind.name();
        let is_new = |file: i64| !import.before.contains(&file);
        let Target::Season { series, season } = target else {
            return Ok(match self.files(target)?.into_iter().any(is_new) {
                true => Ok(()),
                false => Err(format!(
                    "{app} finished, but didn't import the movie. Its log says why."
                )),
            });
        };
        let episodes = self.episodes(series)?;
        let missed: Vec<&Episode> = episodes
            .iter()
            .filter(|e| e.season_number == season && import.episodes.contains(&e.id))
            .filter(|e| !e.has_file || !is_new(e.episode_file_id))
            .collect();
        if missed.is_empty() {
            return Ok(Ok(()));
        }
        let numbers = |has_file: bool| -> Vec<String> {
            missed
                .iter()
                .filter(|e| e.has_file == has_file)
                .map(|e| e.episode_number.to_string())
                .collect()
        };
        let count = import.episodes.len();
        let mut problem = format!(
            "{app} only imported {} of {}.",
            count - missed.len(),
            episode_count(count)
        );
        let (kept, gone) = (numbers(true), numbers(false));
        if !kept.is_empty() {
            problem += &format!(" Still the old file: {}.", kept.join(", "));
        }
        if !gone.is_empty() {
            problem += &format!(" No file now: {}.", gone.join(", "));
        }
        Ok(Err(format!("{problem} {app}'s log says why.")))
    }

    /// Imports `plan` over whatever `target` has now, waits for the app to
    /// finish, and checks that it got there.
    pub fn import_over(&self, target: Target, plan: &ImportPlan) -> Result<()> {
        let import = self.start_import(target, plan)?;
        if let Some(id) = import.command {
            self.wait_for_command(id)?;
        }
        self.check_imported(target, &import)?
            .map_err(|problem| anyhow::anyhow!(problem))
    }

    /// Plans importing a finished download over what `target` has of the
    /// same: only the episodes the download is of, and each of them.
    pub fn plan_replacing(
        &self,
        target: Target,
        download: &Download,
    ) -> Result<std::result::Result<ImportPlan, String>> {
        let Some(id) = download.download_id.as_deref() else {
            return Ok(Err(format!(
                "{} didn't say which download this is",
                self.kind.name()
            )));
        };
        match target {
            Target::Season { series, season } => {
                let old = self.files_of_episodes(series, season, &download.subject)?;
                self.plan_replacement_manual_import_explained(id, series, season, &old)
            }
            Target::Movie { movie } => {
                let items = self.manual_import_for(Some(id), None, target)?;
                Ok(plan_movie_import(&items, movie, Some(id), None))
            }
        }
    }

    /// The files a season has of the episodes a download is of.
    pub fn files_of_episodes(
        &self,
        series: i64,
        season: u32,
        subject: &Subject,
    ) -> Result<Vec<i64>> {
        let Subject::Episodes { episodes: of, .. } = subject else {
            return Ok(Vec::new());
        };
        let mut files: Vec<i64> = self
            .episodes(series)?
            .iter()
            .filter(|e| e.season_number == season && e.episode_file_id > 0)
            .filter(|e| {
                of.iter()
                    .any(|(s, n, _)| (*s, *n) == (season, e.episode_number))
            })
            .map(|e| e.episode_file_id)
            .collect();
        files.sort_unstable();
        files.dedup();
        Ok(files)
    }

    /// How a command ended, or `None` while it goes on.
    fn command_ended(&self, id: i64) -> Result<Option<std::result::Result<(), String>>> {
        let command: Value = self.get(&format!("/command/{id}"))?;
        Ok(match command["status"].as_str().unwrap_or("") {
            "completed" => Some(Ok(())),
            status @ ("failed" | "aborted" | "cancelled" | "orphaned") => {
                let detail = command["message"]
                    .as_str()
                    .or_else(|| command["exception"].as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("its log says why");
                let app = self.kind.name();
                Some(Err(format!("{app}'s import {status}: {detail}")))
            }
            _ => None,
        })
    }

    /// Waits until the command has finished, however long the app needs: a
    /// season copied between disks takes many minutes.
    pub fn wait_for_command(&self, id: i64) -> Result<()> {
        self.wait_for_command_with(id, Duration::from_millis(500), COMMAND_MAX)
    }

    pub(super) fn wait_for_command_with(
        &self,
        id: i64,
        poll: Duration,
        timeout: Duration,
    ) -> Result<()> {
        let app = self.kind.name();
        let start = Instant::now();
        let mut unanswered = 0;
        loop {
            match self.command_ended(id) {
                Ok(Some(ended)) => return ended.map_err(|problem| anyhow::anyhow!(problem)),
                Ok(None) => unanswered = 0,
                // One missed answer doesn't mean the import stopped.
                Err(e) => {
                    unanswered += 1;
                    if unanswered >= COMMAND_UNANSWERED {
                        return Err(e.context(format!(
                            "{app} stopped answering; the import may still be running"
                        )));
                    }
                }
            }
            if start.elapsed() >= timeout {
                bail!("{app} is still importing; look at its Activity later.");
            }
            // Quick at first, for a hardlinked import; then easy on the app.
            let pause = if start.elapsed() < Duration::from_secs(30) {
                poll
            } else {
                poll * 4
            };
            std::thread::sleep(pause);
        }
    }

    /// Attempts to map and submit an unmapped Sonarr download once.
    pub fn try_auto_manual_import(
        &self,
        download_id: &str,
        series_id: i64,
        season: u32,
        allow_existing: bool,
    ) -> Result<AutoImportOutcome> {
        let Some(plan) =
            self.plan_auto_manual_import(download_id, series_id, season, allow_existing)?
        else {
            return Ok(AutoImportOutcome::Skipped);
        };
        eprintln!(
            "[manual-import] series {series_id} season {season} ({download_id}): importing {} episode(s)",
            plan.mapped_episodes
        );
        self.run_manual_import(&plan.files)?;
        Ok(AutoImportOutcome::Triggered(plan.mapped_episodes))
    }
}

/// Builds a strict 1-to-1 `ManualImport` plan for `season`, or `None` when
/// any candidate file is ambiguous, already mapped with a non-mapping problem,
/// or would silently overwrite an existing file when `!allow_existing`.
#[cfg(test)]
pub(super) fn plan_manual_import(
    items: &[ManualImportItem],
    series_id: i64,
    season: u32,
    episodes: &[Episode],
    download_id: &str,
    allow_existing: bool,
) -> Option<ImportPlan> {
    plan_manual_import_explained(
        items,
        series_id,
        season,
        episodes,
        download_id,
        allow_existing,
    )
    .ok()
}

/// Same as `plan_manual_import`, returning a concise user-facing reason on refusal.
pub(super) fn plan_manual_import_explained(
    items: &[ManualImportItem],
    series_id: i64,
    season: u32,
    episodes: &[Episode],
    download_id: &str,
    allow_existing: bool,
) -> std::result::Result<ImportPlan, String> {
    let season_episodes: Vec<&Episode> = episodes
        .iter()
        .filter(|e| e.season_number == season)
        .collect();
    if season_episodes.is_empty() {
        return Err(format!("no episodes found for Season {season}"));
    }

    // Only filter extras when Sonarr hasn't mapped them to a real episode
    // (or placed a Season 0 special in an extra directory) and the filename
    // doesn't carry an explicit episode marker.
    let candidates: Vec<&ManualImportItem> = items
        .iter()
        .filter(|item| {
            if is_extra_dir(item)
                && (item.episodes.is_empty()
                    || (season > 0 && item.episodes.iter().all(|e| e.season_number == 0)))
            {
                return false;
            }
            let explicit = parse_explicit_episodes(&cleaned_stem(file_label(item)), season);
            if explicit != ExplicitParse::None {
                return true;
            }
            if !item.episodes.is_empty() {
                return true;
            }
            !is_extra_filename(item)
        })
        .collect();
    if candidates.is_empty() {
        return Err("no importable video files found in download".into());
    }

    // Never remap a file Sonarr already identified as belonging to another season.
    if candidates.iter().any(|item| {
        !item.episodes.is_empty() && item.episodes.iter().any(|e| e.season_number != season)
    }) {
        return Err("download contains files from another season".into());
    }

    let is_mapped = |item: &ManualImportItem| -> bool {
        !item.episodes.is_empty() && item.episodes.iter().all(|e| e.season_number == season)
    };
    let has_unmapped = candidates.iter().any(|item| !is_mapped(item));
    if !allow_existing && !has_unmapped {
        return Err("Sonarr already mapped all files; check its rejection reason".into());
    }
    // Always enforce the rejection whitelist, even for replacements, so bad
    // files (e.g. "No audio", "Sample", "Corrupt") can never pass.
    if let Some(reason) = candidates
        .iter()
        .find_map(|item| first_blocking_rejection(item, allow_existing))
    {
        return Err(if reason.is_empty() {
            "rejected by Sonarr".into()
        } else {
            format!("rejected by Sonarr ({reason})")
        });
    }

    // Track per-candidate episode ids; fill already-mapped ones first.
    let mut resolved: Vec<Option<Vec<i64>>> = candidates
        .iter()
        .map(|item| {
            if is_mapped(item) {
                Some(item.episodes.iter().map(|e| e.id).collect())
            } else {
                None
            }
        })
        .collect();

    // Parse remaining unmapped candidates in stages.
    let unmapped_indices: Vec<usize> = resolved
        .iter()
        .enumerate()
        .filter_map(|(i, eps)| eps.is_none().then_some(i))
        .collect();

    let mut still_unmapped: Vec<(usize, String)> = Vec::new();
    for i in unmapped_indices {
        let stem = cleaned_stem(file_label(candidates[i]));
        match parse_explicit_episodes(&stem, season) {
            ExplicitParse::Matched(nums) => {
                let ids = resolve_episode_numbers(&nums, &season_episodes).ok_or_else(|| {
                    format!("filenames didn't match unique episodes in Season {season}")
                })?;
                resolved[i] = Some(ids);
            }
            ExplicitParse::WrongSeason => {
                return Err("filenames reference a different season".into());
            }
            ExplicitParse::None => still_unmapped.push((i, stem)),
        }
    }

    if still_unmapped.len() >= 2 {
        let stems: Vec<&str> = still_unmapped.iter().map(|(_, s)| s.as_str()).collect();
        let nums = parse_batch_diff(&stems)
            .ok_or_else(|| "couldn't match filenames to episodes unambiguously".to_string())?;
        for ((idx, _), num) in still_unmapped.into_iter().zip(nums) {
            let ids = resolve_episode_numbers(&[num], &season_episodes).ok_or_else(|| {
                format!("filenames didn't match unique episodes in Season {season}")
            })?;
            resolved[idx] = Some(ids);
        }
    } else if let Some((idx, stem)) = still_unmapped.pop() {
        let num = parse_single_remaining(&stem)
            .ok_or_else(|| "couldn't match filenames to episodes unambiguously".to_string())?;
        let ids = resolve_episode_numbers(&[num], &season_episodes)
            .ok_or_else(|| format!("filenames didn't match unique episodes in Season {season}"))?;
        resolved[idx] = Some(ids);
    }

    // Validate strict 1-to-1 invariants and build command payload.
    let mut used_ids: HashSet<i64> = HashSet::new();
    let mut files: Vec<Value> = Vec::with_capacity(candidates.len());
    for (item, ids) in candidates.into_iter().zip(resolved) {
        let episode_ids =
            ids.ok_or_else(|| "couldn't match filenames to episodes unambiguously".to_string())?;
        if episode_ids.is_empty() {
            return Err(format!(
                "filenames didn't match unique episodes in Season {season}"
            ));
        }
        let quality = item
            .quality
            .as_ref()
            .ok_or_else(|| "Sonarr couldn't determine video quality".to_string())?;
        for &id in &episode_ids {
            if !used_ids.insert(id) {
                return Err(format!(
                    "filenames didn't match unique episodes in Season {season}"
                ));
            }
            if !allow_existing
                && season_episodes
                    .iter()
                    .find(|e| e.id == id)
                    .is_some_and(|e| e.has_file)
            {
                return Err("one or more target episodes already have files".into());
            }
        }
        let mut entry = json!({
            "path": item.path,
            "folderName": item.folder_name.as_deref().unwrap_or(""),
            "seriesId": series_id,
            "episodeIds": episode_ids,
            "quality": quality,
            "languages": item.languages,
            "indexerFlags": item.indexer_flags,
        });
        if !download_id.is_empty() {
            entry["downloadId"] = json!(download_id);
        }
        if let Some(group) = item.release_group.as_deref().filter(|g| !g.is_empty()) {
            entry["releaseGroup"] = json!(group);
        }
        if let Some(release_type) = item.release_type.as_deref().filter(|t| !t.is_empty()) {
            entry["releaseType"] = json!(release_type);
        }
        files.push(entry);
    }

    let mut episode_ids: Vec<i64> = used_ids.into_iter().collect();
    episode_ids.sort_unstable();
    Ok(ImportPlan {
        mapped_episodes: episode_ids.len(),
        episode_ids,
        files,
    })
}

/// The `ManualImport` plan for a movie's download, or why there isn't a safe
/// one: exactly one video that isn't an extra, refused (if at all) only for
/// the file there is.
pub(super) fn plan_movie_import(
    items: &[ManualImportItem],
    movie: i64,
    download_id: Option<&str>,
    folder_name: Option<&str>,
) -> std::result::Result<ImportPlan, String> {
    let videos: Vec<&ManualImportItem> = match items {
        [only] => vec![only],
        _ => items
            .iter()
            .filter(|item| !(is_extra_dir(item) || is_extra_filename(item)))
            .collect(),
    };
    let [item] = videos[..] else {
        return Err(match videos.len() {
            0 => "no importable video file found in the download".into(),
            n => format!("the download has {n} videos, and it's unclear which is the movie"),
        });
    };
    if let Some(reason) = first_blocking_rejection(item, true) {
        return Err(if reason.is_empty() {
            "rejected by Radarr".into()
        } else {
            format!("rejected by Radarr ({reason})")
        });
    }
    let quality = item
        .quality
        .as_ref()
        .ok_or_else(|| "Radarr couldn't determine video quality".to_string())?;
    let non_empty = |text: &Option<String>| text.clone().filter(|t| !t.is_empty());
    let mut entry = json!({
        "path": item.path,
        "folderName": non_empty(&item.folder_name)
            .or_else(|| folder_name.map(String::from))
            .unwrap_or_default(),
        "movieId": movie,
        "quality": quality,
        "languages": item.languages,
        "indexerFlags": item.indexer_flags,
    });
    if let Some(group) = non_empty(&item.release_group) {
        entry["releaseGroup"] = json!(group);
    }
    if let Some(download_id) = download_id.filter(|id| !id.is_empty()) {
        entry["downloadId"] = json!(download_id);
    }
    Ok(ImportPlan {
        files: vec![entry],
        mapped_episodes: 0,
        episode_ids: Vec::new(),
    })
}

/// Returns the first rejection text on `item` that is NOT on our whitelist of
/// safe, ignorable parse/mapping (or, when `allow_existing`, replacement) rejections.
pub(super) fn first_blocking_rejection(
    item: &ManualImportItem,
    allow_existing: bool,
) -> Option<String> {
    item.rejections.iter().find_map(|r| {
        let raw = r
            .as_str()
            .or_else(|| r["reason"].as_str())
            .or_else(|| r["message"].as_str())
            .unwrap_or("")
            .trim();
        let lower = raw.to_ascii_lowercase();
        (!is_ignorable_rejection(&lower, allow_existing)).then(|| raw.to_string())
    })
}

fn is_ignorable_rejection(text: &str, allow_existing: bool) -> bool {
    if text.is_empty() {
        return false;
    }
    let parse_rejection = text.contains("unknown series")
        || text.contains("unknown movie")
        || text.contains("unable to parse")
        || text.contains("unable to identify")
        // What Sonarr says of any file whose name it can't read.
        || text.contains("invalid season or episode")
        || (text.contains("episode")
            && (text.contains("missing")
                || text.contains("not found")
                || text.contains("unable")
                || text.contains("unknown")));
    if parse_rejection {
        return true;
    }
    if allow_existing {
        return (text.contains("not a") && text.contains("upgrade"))
            || text.contains("already exists")
            || text.contains("existing file")
            || text.contains("cutoff")
            || text.contains("custom format")
            || text.contains("not wanted")
            || (text.contains("quality")
                && (text.contains("wanted")
                    || text.contains("profile")
                    || text.contains("upgrade")));
    }
    false
}

pub(super) fn file_label(item: &ManualImportItem) -> &str {
    item.relative_path
        .as_deref()
        .or(item.name.as_deref())
        .unwrap_or(&item.path)
}

/// True when any parent directory of `item` indicates extras/specials/samples.
pub(super) fn is_extra_dir(item: &ManualImportItem) -> bool {
    const EXTRA_DIRS: &[&str] = &[
        "sample",
        "samples",
        "trailer",
        "trailers",
        "extras",
        "extra",
        "bonus",
        "special",
        "specials",
        "sp",
        "ova",
        "oad",
        "ncop",
        "nced",
        "op",
        "ed",
        "opening",
        "ending",
        "creditless",
        "pv",
        "cm",
        "menu",
        "menus",
        "preview",
        "teaser",
        "recap",
        "featurettes",
    ];
    let rel = file_label(item).replace('\\', "/");
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    parts
        .iter()
        .rev()
        .skip(1)
        .any(|dir| EXTRA_DIRS.contains(&dir.to_lowercase().as_str()))
}

/// True for unambiguous extra filenames (never matches generic episode-title
/// words like "ending", "opening", "special", "extra", "bonus", "preview",
/// "teaser", "recap", or bare "op"/"ed"/"sp").
pub(super) fn is_extra_filename(item: &ManualImportItem) -> bool {
    const EXTRA_FILE_TOKENS: &[&str] = &[
        "sample",
        "samples",
        "trailer",
        "trailers",
        "ncop",
        "nced",
        "creditless",
        "ova",
        "oad",
        "pv",
        "cm",
        "menu",
        "menus",
    ];
    let rel = file_label(item).replace('\\', "/");
    let filename = rel.rsplit('/').next().unwrap_or(&rel);
    let stem = strip_extension(filename);
    let lower = stem.to_lowercase();
    lower.split(|c: char| !c.is_alphanumeric()).any(|tok| {
        if EXTRA_FILE_TOKENS.contains(&tok) {
            return true;
        }
        // Handle numbered extras like NCOP1, NCED02, OP1, ED2, SP01, OVA1.
        for prefix in ["ncop", "nced", "ova", "oad", "op", "ed", "sp", "pv", "cm"] {
            if let Some(rest) = tok.strip_prefix(prefix)
                && !rest.is_empty()
                && rest.chars().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
        false
    })
}

fn strip_extension(name: &str) -> &str {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 5 => stem,
        _ => base,
    }
}

/// Removes video/audio/codec/resolution/year/CRC noise so episode numbers stand out.
pub(super) fn cleaned_stem(name: &str) -> String {
    let stem = strip_extension(name);
    let mut s = stem.to_string();

    // Remove bracketed CRC32 tags ([A1B2C3D4]) and years ((2026) / [2026]).
    for (open, close) in [('[', ']'), ('(', ')')] {
        let mut out = String::with_capacity(s.len());
        let mut rest = s.as_str();
        while let Some(start) = rest.find(open) {
            out.push_str(&rest[..start]);
            let after_open = &rest[start + open.len_utf8()..];
            if let Some(end) = after_open.find(close) {
                let inside = after_open[..end].trim();
                if is_crc_or_year(inside) {
                    rest = &after_open[end + close.len_utf8()..];
                    out.push(' ');
                    continue;
                }
                out.push(open);
                out.push_str(&after_open[..end + close.len_utf8()]);
                rest = &after_open[end + close.len_utf8()..];
            } else {
                out.push(open);
                rest = after_open;
            }
        }
        out.push_str(rest);
        s = out;
    }

    // Replace punctuation with spaces while preserving dots inside codecs like H.265 / DDP5.1.
    let mut tokens: Vec<String> = Vec::new();
    for raw in s.split([' ', '\t', '_', '[', ']', '(', ')', '|']) {
        if raw.is_empty() {
            continue;
        }
        let lower = raw.to_ascii_lowercase();
        if is_noise_token(&lower) {
            continue;
        }
        // Further split dotted tokens unless the whole token is noise.
        for sub in raw.split('.') {
            if sub.is_empty() {
                continue;
            }
            let sub_lower = sub.to_ascii_lowercase();
            if is_noise_token(&sub_lower) {
                continue;
            }
            // Strip trailing revision tag like 01v2 -> 01.
            tokens.push(strip_version_suffix(sub));
        }
    }
    tokens.join(" ")
}

fn is_crc_or_year(inside: &str) -> bool {
    if inside.len() == 8 && inside.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if inside.len() == 4
        && inside.chars().all(|c| c.is_ascii_digit())
        && let Ok(y) = inside.parse::<u32>()
    {
        return (1900..=2099).contains(&y);
    }
    false
}

fn is_noise_token(tok: &str) -> bool {
    matches!(
        tok,
        "480p"
            | "576p"
            | "720p"
            | "1080p"
            | "1080i"
            | "2160p"
            | "4k"
            | "1920x1080"
            | "1280x720"
            | "3840x2160"
            | "x264"
            | "x265"
            | "h264"
            | "h265"
            | "h.264"
            | "h.265"
            | "hevc"
            | "avc"
            | "av1"
            | "10bit"
            | "8bit"
            | "10-bit"
            | "8-bit"
            | "5.1"
            | "7.1"
            | "2.0"
            | "aac2.0"
            | "ddp5.1"
            | "dd5.1"
            | "ddp"
            | "ac3"
            | "eac3"
            | "aac"
            | "flac"
            | "opus"
            | "web-dl"
            | "webdl"
            | "webrip"
            | "bdrip"
            | "bluray"
            | "remux"
            | "hdr"
            | "hdr10"
            | "dv"
    )
}

fn strip_version_suffix(tok: &str) -> String {
    if let Some((num, ver)) = tok.rsplit_once(['v', 'V'])
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit())
        && !ver.is_empty()
        && ver.chars().all(|c| c.is_ascii_digit())
    {
        return num.to_string();
    }
    tok.to_string()
}

/// Stage A: explicit season/episode markers (Latin and Cyrillic).
pub(super) fn parse_explicit_episodes(stem: &str, expected_season: u32) -> ExplicitParse {
    let lower = stem.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();

    // S01E01 / S01E01E02 / 1x05 (abort on any wrong season!)
    for tok in &tokens {
        if let Some(after_s) = tok.strip_prefix('s')
            && let Some((s_part, e_part)) = after_s.split_once('e')
            && !s_part.is_empty()
            && s_part.chars().all(|c| c.is_ascii_digit())
            && let Ok(s_num) = s_part.parse::<u32>()
        {
            let eps: Vec<u32> = e_part
                .split('e')
                .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                .filter_map(|p| p.parse::<u32>().ok())
                .collect();
            if !eps.is_empty() {
                return if s_num == expected_season {
                    ExplicitParse::Matched(eps)
                } else {
                    ExplicitParse::WrongSeason
                };
            }
        }
        if let Some((s_part, e_part)) = tok.split_once('x')
            && !s_part.is_empty()
            && !e_part.is_empty()
            && s_part.chars().all(|c| c.is_ascii_digit())
            && e_part.chars().all(|c| c.is_ascii_digit())
            && let (Ok(s_num), Ok(e_num)) = (s_part.parse::<u32>(), e_part.parse::<u32>())
        {
            return if s_num == expected_season {
                ExplicitParse::Matched(vec![e_num])
            } else {
                ExplicitParse::WrongSeason
            };
        }
    }

    // Standalone season markers pointing at another season ("S02", "Season 2", "Сезон 2").
    for tok in &tokens {
        if let Some(rest) = tok.strip_prefix('s')
            && !rest.is_empty()
            && rest.len() <= 2
            && rest.chars().all(|c| c.is_ascii_digit())
            && let Ok(s_num) = rest.parse::<u32>()
            && s_num != expected_season
        {
            return ExplicitParse::WrongSeason;
        }
    }
    for pair in tokens.windows(2) {
        if matches!(pair[0], "season" | "сезон")
            && pair[1].chars().all(|c| c.is_ascii_digit())
            && let Ok(s_num) = pair[1].parse::<u32>()
            && s_num != expected_season
        {
            return ExplicitParse::WrongSeason;
        }
        if matches!(pair[1], "season" | "сезон")
            && pair[0].chars().all(|c| c.is_ascii_digit())
            && let Ok(s_num) = pair[0].parse::<u32>()
            && s_num != expected_season
        {
            return ExplicitParse::WrongSeason;
        }
    }

    // E05 / Ep05
    for tok in &tokens {
        for prefix in ["ep", "e"] {
            if let Some(rest) = tok.strip_prefix(prefix)
                && !rest.is_empty()
                && rest.chars().all(|c| c.is_ascii_digit())
                && let Ok(ep) = rest.parse::<u32>()
            {
                return ExplicitParse::Matched(vec![ep]);
            }
        }
    }

    // Paired word markers: "Ep 05", "Episode 05", "Серія 05", "Серия 05", "Випуск 05".
    for pair in tokens.windows(2) {
        if matches!(
            pair[0],
            "ep" | "episode" | "серія" | "серия" | "випуск" | "выпуск"
        ) && let Ok(ep) = pair[1].parse::<u32>()
            && pair[1].chars().all(|c| c.is_ascii_digit())
        {
            return ExplicitParse::Matched(vec![ep]);
        }
        // "<ep> серія" / "<ep> серия"
        if matches!(pair[1], "серія" | "серия" | "випуск" | "выпуск")
            && pair[0].chars().all(|c| c.is_ascii_digit())
            && let Ok(ep) = pair[0].parse::<u32>()
        {
            return ExplicitParse::Matched(vec![ep]);
        }
    }

    // "<ep> з <total>" / "<ep> из <total>" / "<ep> of <total>"
    for triple in tokens.windows(3) {
        if matches!(triple[1], "з" | "из" | "of")
            && triple[0].chars().all(|c| c.is_ascii_digit())
            && triple[2].chars().all(|c| c.is_ascii_digit())
            && let (Ok(ep), Ok(total)) = (triple[0].parse::<u32>(), triple[2].parse::<u32>())
            && total > 0
            && ep <= total
        {
            return ExplicitParse::Matched(vec![ep]);
        }
    }

    ExplicitParse::None
}

/// Stage B: finds the single numeric slot that varies across all files in a pack
/// (ignoring constant numbers in the title like `86` or `Mob Psycho 100`).
fn parse_batch_diff(stems: &[&str]) -> Option<Vec<u32>> {
    let token_lists: Vec<Vec<&str>> = stems
        .iter()
        .map(|s| {
            s.split(|c: char| !c.is_alphanumeric())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .collect();

    // First try aligned numeric token slots when token counts match.
    let first_len = token_lists.first()?.len();
    if token_lists.iter().all(|t| t.len() == first_len) {
        let mut varying_slots: Vec<Vec<u32>> = Vec::new();
        for pos in 0..first_len {
            let mut nums = Vec::with_capacity(token_lists.len());
            let mut all_nums = true;
            for list in &token_lists {
                if list[pos].chars().all(|c| c.is_ascii_digit())
                    && let Ok(n) = list[pos].parse::<u32>()
                {
                    nums.push(n);
                } else {
                    all_nums = false;
                    break;
                }
            }
            if all_nums {
                let first = nums[0];
                if nums.iter().any(|&n| n != first) {
                    varying_slots.push(nums);
                }
            }
        }
        if varying_slots.len() == 1 {
            return varying_slots.pop();
        }
    }

    // Fallback: strip longest common char prefix & suffix across stems.
    let char_lists: Vec<Vec<char>> = stems.iter().map(|s| s.chars().collect()).collect();
    let min_len = char_lists.iter().map(Vec::len).min()?;
    let mut prefix = 0;
    while prefix < min_len
        && char_lists
            .iter()
            .all(|c| c[prefix] == char_lists[0][prefix])
    {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < min_len - prefix
        && char_lists
            .iter()
            .all(|c| c[c.len() - 1 - suffix] == char_lists[0][char_lists[0].len() - 1 - suffix])
    {
        suffix += 1;
    }
    // Expand outward while adjacent characters are ASCII digits (e.g. "01".."12" shares '0' or '1').
    while prefix > 0 && char_lists.iter().all(|c| c[prefix - 1].is_ascii_digit()) {
        prefix -= 1;
    }
    while suffix > 0
        && char_lists
            .iter()
            .all(|c| c[c.len() - suffix].is_ascii_digit())
    {
        suffix -= 1;
    }

    let mut out = Vec::with_capacity(char_lists.len());
    for chars in &char_lists {
        let mid: String = chars[prefix..chars.len() - suffix].iter().collect();
        let trimmed = mid.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        out.push(trimmed.parse::<u32>().ok()?);
    }
    Some(out)
}

/// Stage C: for a single remaining unmapped file, accept the lone integer left
/// after stripping season markers (`S01`, `Season 1`, `Сезон 1`).
fn parse_single_remaining(stem: &str) -> Option<u32> {
    let lower = stem.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let mut nums = Vec::new();
    let mut skip_next = false;
    for tok in tokens {
        if skip_next {
            skip_next = false;
            continue;
        }
        if matches!(
            tok,
            "season"
                | "сезон"
                | "part"
                | "pt"
                | "disc"
                | "disk"
                | "cd"
                | "vol"
                | "volume"
                | "cour"
                | "ver"
                | "version"
                | "часть"
                | "частина"
                | "диск"
                | "том"
        ) {
            skip_next = true;
            continue;
        }
        if let Some(rest) = tok.strip_prefix('s')
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        if tok.chars().all(|c| c.is_ascii_digit())
            && let Ok(n) = tok.parse::<u32>()
        {
            nums.push(n);
        }
    }
    (nums.len() == 1).then(|| nums[0])
}

fn resolve_episode_numbers(nums: &[u32], season_episodes: &[&Episode]) -> Option<Vec<i64>> {
    let mut ids = Vec::with_capacity(nums.len());
    for &n in nums {
        let ep = season_episodes
            .iter()
            .find(|e| e.episode_number == n)
            .or_else(|| {
                season_episodes
                    .iter()
                    .find(|e| e.absolute_episode_number == Some(n))
            })?;
        ids.push(ep.id);
    }
    Some(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn episode(id: i64, season: u32, number: u32, abs: Option<u32>, has_file: bool) -> Episode {
        Episode {
            id,
            season_number: season,
            episode_number: number,
            title: None,
            air_date_utc: None,
            has_file,
            overview: None,
            runtime: None,
            finale_type: None,
            absolute_episode_number: abs,
            episode_file_id: 0,
        }
    }

    fn item(path: &str, relative: &str) -> ManualImportItem {
        ManualImportItem {
            path: path.into(),
            relative_path: Some(relative.into()),
            name: None,
            folder_name: Some("pack".into()),
            episodes: Vec::new(),
            quality: Some(json!({"quality": {"id": 15, "name": "WEBRip-1080p"}})),
            languages: vec![json!({"id": 23, "name": "Ukrainian"})],
            release_group: Some("RG".into()),
            indexer_flags: 0,
            release_type: Some("seasonPack".into()),
            rejections: Vec::new(),
        }
    }

    #[test]
    fn maps_cyrillic_season_pack_and_ignores_extras() {
        let episodes: Vec<Episode> = (1..=12)
            .map(|n| episode(100 + n as i64, 1, n, Some(n), false))
            .collect();
        let mut items: Vec<ManualImportItem> = (1..=12)
            .map(|n| {
                item(
                    &format!("/downloads/pack/ep{n}.mkv"),
                    &format!("Три нації багряного сонця [РГ] - {n:02} [1080p x265].mkv"),
                )
            })
            .collect();
        items.push(item("/downloads/pack/NCOP.mkv", "Extras/NCOP.mkv"));
        items.push(item("/downloads/pack/S00E01.mkv", "Specials/S00E01.mkv"));
        items.push(item("/downloads/pack/sample.mkv", "sample.mkv"));

        let plan = plan_manual_import(&items, 417, 1, &episodes, "DL1", false).unwrap();
        assert_eq!(plan.mapped_episodes, 12);
        assert_eq!(plan.files.len(), 12);
        assert_eq!(plan.files[0]["episodeIds"], json!([101]));
        assert_eq!(plan.files[11]["episodeIds"], json!([112]));
        assert_eq!(plan.files[0]["seriesId"], 417);
        assert_eq!(plan.files[0]["downloadId"], "DL1");
    }

    #[test]
    fn batch_diff_ignores_constant_numbers_in_title() {
        let episodes = vec![
            episode(1, 1, 1, Some(1), false),
            episode(2, 1, 2, Some(2), false),
            episode(3, 1, 3, Some(3), false),
        ];
        let items = vec![
            item("/d/1.mkv", "Mob Psycho 100 [1080p] - 01.mkv"),
            item("/d/2.mkv", "Mob Psycho 100 [1080p] - 02.mkv"),
            item("/d/3.mkv", "Mob Psycho 100 [1080p] - 03.mkv"),
        ];
        let plan = plan_manual_import(&items, 9, 1, &episodes, "DL", false).unwrap();
        assert_eq!(plan.files[0]["episodeIds"], json!([1]));
        assert_eq!(plan.files[1]["episodeIds"], json!([2]));
        assert_eq!(plan.files[2]["episodeIds"], json!([3]));
    }

    #[test]
    fn resolves_absolute_numbering_for_season_two() {
        let episodes = vec![
            episode(201, 2, 1, Some(13), false),
            episode(202, 2, 2, Some(14), false),
            episode(203, 2, 3, Some(15), false),
        ];
        let items = vec![
            item("/d/13.mkv", "Show - 13 [1080p].mkv"),
            item("/d/14.mkv", "Show - 14 [1080p].mkv"),
            item("/d/15.mkv", "Show - 15 [1080p].mkv"),
        ];
        let plan = plan_manual_import(&items, 5, 2, &episodes, "DL", false).unwrap();
        assert_eq!(plan.files[0]["episodeIds"], json!([201]));
        assert_eq!(plan.files[2]["episodeIds"], json!([203]));
    }

    #[test]
    fn parses_cyrillic_explicit_markers() {
        let episodes = vec![
            episode(3, 1, 3, None, false),
            episode(4, 1, 4, None, false),
            episode(5, 1, 5, None, false),
        ];
        let items = vec![
            item("/d/3.mkv", "Серія 03.mkv"),
            item("/d/4.mkv", "04 з 12.mkv"),
            item("/d/5.mkv", "5 серия.mkv"),
        ];
        let plan = plan_manual_import(&items, 5, 1, &episodes, "DL", false).unwrap();
        assert_eq!(plan.files[0]["episodeIds"], json!([3]));
        assert_eq!(plan.files[1]["episodeIds"], json!([4]));
        assert_eq!(plan.files[2]["episodeIds"], json!([5]));
    }

    #[test]
    fn enforces_safety_guardrails() {
        let episodes = vec![
            episode(1, 1, 1, None, true), // already has a file
            episode(2, 1, 2, None, false),
        ];
        let items = vec![item("/d/1.mkv", "Серія 01.mkv")];
        // Regular auto-import refuses to overwrite existing file.
        assert!(plan_manual_import(&items, 5, 1, &episodes, "DL", false).is_none());
        // Replacement auto-import is allowed once explicitly requested.
        assert!(plan_manual_import(&items, 5, 1, &episodes, "DL", true).is_some());

        // Duplicate episode mapping is rejected.
        let dup = vec![
            item("/d/a.mkv", "Серія 02.mkv"),
            item("/d/b.mkv", "Episode 2.mkv"),
        ];
        assert!(plan_manual_import(&dup, 5, 1, &episodes, "DL", false).is_none());

        // Ambiguous single file with two unrelated integers is rejected.
        let ambiguous = vec![item("/d/a.mkv", "Show 86 Part 2.mkv")];
        assert!(plan_manual_import(&ambiguous, 5, 1, &episodes, "DL", false).is_none());

        // Already-mapped file with quality rejection is skipped when !allow_existing.
        let mut mapped = item("/d/2.mkv", "Show.S01E02.mkv");
        mapped.episodes = vec![ManualImportEpisode {
            id: 2,
            season_number: 1,
        }];
        mapped.rejections = vec![json!({"reason": "Not an upgrade for existing episode file(s)"})];
        assert!(plan_manual_import(&[mapped], 5, 1, &episodes, "DL", false).is_none());
    }

    #[test]
    fn try_auto_manual_import_posts_command_to_sonarr() {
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
                        "200 OK",
                        r#"[
                            {"path":"/dl/01.mkv","relativePath":"Три нації - 01 [1080p].mkv","folderName":"pack","quality":{"quality":{"id":15,"name":"WEBRip-1080p"}},"languages":[{"id":23,"name":"Ukrainian"}]},
                            {"path":"/dl/02.mkv","relativePath":"Три нації - 02 [1080p].mkv","folderName":"pack","quality":{"quality":{"id":15,"name":"WEBRip-1080p"}},"languages":[{"id":23,"name":"Ukrainian"}]}
                        ]"#,
                    ),
                    1 => reply(
                        &mut stream,
                        "200 OK",
                        r#"[
                            {"id":101,"seasonNumber":1,"episodeNumber":1,"hasFile":false},
                            {"id":102,"seasonNumber":1,"episodeNumber":2,"hasFile":false}
                        ]"#,
                    ),
                    _ => reply(&mut stream, "200 OK", "{}"),
                }
            }
        });

        let client = Client::new(Kind::Sonarr, &format!("http://{addr}"), "secret");
        let outcome = client
            .try_auto_manual_import("DL-ABC", 7, 1, false)
            .unwrap();
        server.join().unwrap();
        assert_eq!(outcome, AutoImportOutcome::Triggered(2));

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen[0].0.starts_with(
            "GET /api/v3/manualimport?downloadId=DL-ABC&filterExistingFiles=false&seriesId=7 "
        ));
        assert!(seen[1].0.starts_with("GET /api/v3/episode?seriesId=7 "));
        assert!(seen[2].0.starts_with("POST /api/v3/command "));
        let payload: Value = serde_json::from_str(&seen[2].1).unwrap();
        assert_eq!(payload["name"], "ManualImport");
        assert_eq!(payload["importMode"], "copy");
        assert_eq!(payload["files"].as_array().unwrap().len(), 2);
        assert_eq!(payload["files"][0]["episodeIds"], json!([101]));
        assert_eq!(payload["files"][1]["episodeIds"], json!([102]));
    }

    #[test]
    fn rejects_bad_files_even_for_replacements() {
        let episodes = vec![episode(1, 1, 1, None, true)];
        for reason in [
            "No audio",
            "No audio tracks",
            "Sample",
            "Corrupt archive",
            "Unwanted",
            "Password protected",
            "Not a valid video",
            "",
        ] {
            let mut bad = item("/d/1.mkv", "Show.S01E01.mkv");
            bad.rejections = vec![json!({"reason": reason})];
            assert!(
                plan_manual_import(&[bad], 5, 1, &episodes, "DL", true).is_none(),
                "expected rejection {reason:?} to block replacement import"
            );
        }

        // Upgrade / existing-file rejections are allowed for replacements.
        let mut upgrade = item("/d/1.mkv", "Show.S01E01.mkv");
        upgrade.rejections = vec![json!({"reason": "Not a quality revision upgrade"})];
        assert!(plan_manual_import(&[upgrade], 5, 1, &episodes, "DL", true).is_some());
    }

    #[test]
    fn imports_files_whose_names_sonarr_cannot_read() {
        let episodes: Vec<Episode> = (1..=3)
            .map(|n| episode(i64::from(n), 1, n, None, false))
            .collect();
        let items: Vec<ManualImportItem> = (1..=3)
            .map(|n| {
                let mut item = item(&format!("/d/{n}.mkv"), &format!("0{n}.mkv"));
                item.rejections = vec![json!({"reason": "Invalid season or episode"})];
                item
            })
            .collect();
        let plan = plan_manual_import(&items, 5, 1, &episodes, "DL", false).unwrap();
        assert_eq!(plan.episode_ids, [1, 2, 3]);
    }

    #[test]
    fn a_shared_file_is_only_replaced_whole() {
        let mut episodes: Vec<Episode> = (1..=3)
            .map(|n| episode(i64::from(n), 1, n, None, true))
            .collect();
        // Episodes 1 and 2 are one file.
        for (episode, file) in episodes.iter_mut().zip([10, 10, 11]) {
            episode.episode_file_id = file;
        }
        let plan = |ids: &[i64]| ImportPlan {
            files: Vec::new(),
            mapped_episodes: ids.len(),
            episode_ids: ids.to_vec(),
        };
        assert!(plan(&[3]).check_keeps_episodes(&episodes, 1).is_ok());
        assert!(plan(&[1, 2]).check_keeps_episodes(&episodes, 1).is_ok());
        assert!(plan(&[1]).check_keeps_episodes(&episodes, 1).is_err());
    }

    #[test]
    fn covers_old_files_rejects_partial_replacements() {
        let ep_with_file = |id: i64, num: u32, file_id: i64| Episode {
            id,
            season_number: 1,
            episode_number: num,
            title: None,
            air_date_utc: None,
            has_file: file_id > 0,
            overview: None,
            runtime: None,
            finale_type: None,
            absolute_episode_number: None,
            episode_file_id: file_id,
        };
        let episodes = vec![
            ep_with_file(1, 1, 10),
            ep_with_file(2, 2, 11),
            ep_with_file(3, 3, 12),
        ];
        let partial = ImportPlan {
            files: Vec::new(),
            mapped_episodes: 1,
            episode_ids: vec![1],
        };
        assert!(!partial.covers_old_files(&[10, 11, 12], &episodes, 1));
        assert!(partial.covers_old_files(&[10], &episodes, 1));

        let full = ImportPlan {
            files: Vec::new(),
            mapped_episodes: 3,
            episode_ids: vec![1, 2, 3],
        };
        assert!(full.covers_old_files(&[10, 11, 12], &episodes, 1));
        // Unknown old file id cannot be verified.
        assert!(!full.covers_old_files(&[10, 99], &episodes, 1));

        // Fallback when episode_file_id is 0 everywhere.
        let no_ids = vec![
            episode(1, 1, 1, None, true),
            episode(2, 1, 2, None, true),
            episode(3, 1, 3, None, true),
        ];
        assert!(!partial.covers_old_files(&[10, 11, 12], &no_ids, 1));
        assert!(full.covers_old_files(&[10, 11, 12], &no_ids, 1));
    }

    #[test]
    fn keeps_real_episodes_with_extra_like_titles() {
        let episodes = vec![
            episode(1, 1, 1, None, false),
            episode(2, 1, 2, None, false),
            episode(3, 1, 3, None, false),
        ];
        // Unmapped real episodes with "Ending" and "Special" in titles.
        let items = vec![
            item("/d/1.mkv", "Show.S01E01.The.Opening.mkv"),
            item("/d/2.mkv", "Show.S01E02.The.Ending.mkv"),
            item("/d/3.mkv", "Show.S01E03.Special.Delivery.mkv"),
        ];
        let plan = plan_manual_import(&items, 5, 1, &episodes, "DL", false).unwrap();
        assert_eq!(plan.episode_ids, vec![1, 2, 3]);

        // Even without explicit markers, generic title words aren't dropped,
        // while unambiguous extras (NCOP, sample) still are.
        let mut mapped_ending = item("/d/2.mkv", "The Ending.mkv");
        mapped_ending.episodes = vec![ManualImportEpisode {
            id: 2,
            season_number: 1,
        }];
        let mut mapped_special = item("/d/3.mkv", "Special Delivery.mkv");
        mapped_special.episodes = vec![ManualImportEpisode {
            id: 3,
            season_number: 1,
        }];
        let extra = item("/d/ncop.mkv", "NCOP1.mkv");
        let plan = plan_manual_import(
            &[
                item("/d/1.mkv", "Show.S01E01.mkv"),
                mapped_ending,
                mapped_special,
                extra,
            ],
            5,
            1,
            &episodes,
            "DL",
            true,
        )
        .unwrap();
        assert_eq!(plan.episode_ids, vec![1, 2, 3]);
    }

    #[test]
    fn refuses_season_two_files_and_part_two_misparse() {
        let s1 = vec![
            episode(1, 1, 1, None, false),
            episode(2, 1, 2, None, false),
            episode(3, 1, 3, None, false),
        ];
        // Unmapped S02E01..S02E03 must abort instead of falling through to batch diff.
        let s2_unmapped = vec![
            item("/d/1.mkv", "Show.S02E01.mkv"),
            item("/d/2.mkv", "Show.S02E02.mkv"),
            item("/d/3.mkv", "Show.S02E03.mkv"),
        ];
        assert!(plan_manual_import(&s2_unmapped, 5, 1, &s1, "DL", true).is_none());

        // Sonarr-mapped to season 2 must abort instead of remapping to season 1.
        let s2_mapped: Vec<ManualImportItem> = (1..=3)
            .map(|n| {
                let mut it = item(&format!("/d/{n}.mkv"), &format!("Show.S02E0{n}.mkv"));
                it.episodes = vec![ManualImportEpisode {
                    id: 200 + n,
                    season_number: 2,
                }];
                it
            })
            .collect();
        assert!(plan_manual_import(&s2_mapped, 5, 1, &s1, "DL", true).is_none());

        // "Show Part 2.mkv" must never map to episode 2.
        let part_two = vec![item("/d/p2.mkv", "Show Part 2.mkv")];
        assert!(plan_manual_import(&part_two, 5, 1, &s1, "DL", true).is_none());
    }

    #[test]
    fn deserializes_null_episodes_and_languages_from_sonarr() {
        let raw = r#"{
            "path": "/data/downloads/complete/tv-sonarr/Три нації [РГ]/01.mkv",
            "relativePath": "01.mkv",
            "folderName": "Три нації [РГ]",
            "episodes": null,
            "quality": {"quality": {"id": 15, "name": "WEBRip-1080p"}},
            "languages": null,
            "indexerFlags": null,
            "rejections": null
        }"#;
        let parsed: ManualImportItem = serde_json::from_str(raw).unwrap();
        assert!(parsed.episodes.is_empty());
        assert!(parsed.languages.is_empty());
        assert_eq!(parsed.indexer_flags, 0);
        assert!(parsed.rejections.is_empty());
    }

    #[test]
    fn manual_import_for_omits_target_id_on_folder_queries() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = lines.clone();
        let handle = thread::spawn(move || {
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen.lock()
                    .unwrap()
                    .push(req.lines().next().unwrap_or("").to_string());
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
                );
            }
        });

        let season = Target::Season {
            series: 417,
            season: 1,
        };
        let movie = Target::Movie { movie: 42 };
        let sonarr = Client::new(Kind::Sonarr, &format!("http://{addr}"), "k");
        let radarr = Client::new(Kind::Radarr, &format!("http://{addr}"), "k");
        let _ = sonarr.manual_import_for(None, Some("/data/downloads/show"), season);
        let _ = sonarr.manual_import_for(Some("DL1"), None, season);
        let _ = radarr.manual_import_for(None, Some("/data/downloads/movie"), movie);
        let _ = radarr.manual_import_for(Some("DL2"), None, movie);
        handle.join().unwrap();

        let lines = lines.lock().unwrap();
        assert!(lines[0].contains("folder="), "{}", lines[0]);
        assert!(!lines[0].contains("seriesId="), "{}", lines[0]);
        assert!(
            lines[1].contains("downloadId=DL1") && lines[1].contains("seriesId=417"),
            "{}",
            lines[1]
        );
        assert!(lines[2].contains("folder="), "{}", lines[2]);
        assert!(!lines[2].contains("movieId="), "{}", lines[2]);
        assert!(
            lines[3].contains("downloadId=DL2") && lines[3].contains("movieId=42"),
            "{}",
            lines[3]
        );
    }
}
