# Sonarr & Radarr Imports & Replacements

VideoPlayer sits in front of upstream Sonarr and Radarr instances that we do not fork or host. This spec documents how replacements stay linked to their downloads across mismatched tracker/torrent names and how unmapped Sonarr downloads are imported automatically.

## 1. Cross-Language / Mismatched Replacement Matching

### Backend quirk
- Indexers often report an English or romanized release title (e.g. `Nippon Sangoku (S1) (2026) WEBRip Ai Rem 1080p ...`), while qBittorrent/Sonarr report the torrent's internal folder/display name in another language (e.g. Cyrillic `Три нації багряного сонця [РГ][1080p x265]`).
- Sonarr/Radarr refuse replacement downloads with `"Not a quality revision upgrade..."` / `"Not an upgrade..."` / `"Not a Custom Format upgrade..."`, accompanied by the summary line `"One or more episodes expected in this release were not imported or missing..."`.
- Previously, `Replacement::matches` stripped all non-ASCII characters and matched only by release title, so cross-language torrents were never recognized and never replaced anything.

### Our behavior
- `release_key` (`src/arr/replace.rs`) preserves Unicode alphanumeric characters (lowercased) instead of ASCII-only.
- Before calling `grab_for` for a replacement, `Releases::grab` (`src/shell/releases/mod.rs`) snapshots `prior_downloads` — the queue `Download::id`s already present for that target.
- `Replacement::matching(downloads)` resolves the replacement's download(s) by:
  1. Pinned `matched_download` exclusively once set (pinned in `Replacements::took` the first time a single download matches), so later unrelated downloads (such as a weekly RSS episode) can never hijack the replacement.
  2. Title match (`self.matches(d)`).
  3. Before the download has ever been seen (`!self.seen`), if `prior_downloads` was recorded, the **single** newly appeared download whose `id` is not in `prior_downloads` — except a single-episode download is never matched as a multi-episode season replacement (`old_files.len() > 1`).
- `step()` and `advance()` both use `Replacement::matching`.
- A started import is followed by its command (section 2), for up to 3 hours. For replacements saved by older versions, which only have `swapped == Some(at)`, `step()` continues returning `Step::Wait` even if the queue item is still `State::ImportBlocked`, while `now - at < IMPORTS_WITHIN`.

### Edge cases
- **Ambiguous new downloads:** If 2 or more unknown downloads appear after the snapshot, `Replacement::matching` returns empty and `step()` waits rather than guessing and replacing the wrong files.
- **Legacy saved replacements:** `prior_downloads`, `manual_import_attempted`, and `matched_download` are `#[serde(default)]`, so existing saved replacements load cleanly without migration.

## 2. Automated Sonarr `ManualImport`

### Backend quirk
- When a finished download uses non-English/Cyrillic filenames or bare anime numbering (`01`..`12`), Sonarr blocks the download (`trackedDownloadState: importBlocked`) even though every episode file is valid.
- Sonarr exposes:
  - `GET /api/v3/manualimport?downloadId=<id>&filterExistingFiles=false&seriesId=<id>` to list files and metadata (`quality`, `languages`, `folderName`, `releaseGroup`, `releaseType`, parsed `episodes`, `rejections`).
  - `POST /api/v3/command` with `{ "name": "ManualImport", "importMode": "copy", "files": [...] }` to import explicitly mapped files (`"copy"` hardlinks when **Use Hardlinks instead of Copy** is enabled on the same volume and never moves files out of qBittorrent; upstream Sonarr/Radarr have no `"symlink"`/`"hardlink"` enum).
  - Sonarr v4 may return JSON `null` for `episodes`, `languages`, `rejections`, or `indexerFlags` on unparsed files; `ManualImportItem` deserializes `null` as empty/`0` via `null_as_default`.
  - **Important upstream quirk:** In both Sonarr and Radarr `ManualImportController.GetMediaFiles`, passing `seriesId`/`movieId` **without** `downloadId` silently ignores `folder` and returns existing library files instead. Therefore `manual_import_for` only includes `seriesId`/`movieId` when `downloadId` is non-empty. When scanning by `folder` without `seriesId`/`movieId`, Sonarr/Radarr may emit `"Unknown Series"` / `"Unknown Movie"` rejections (both whitelisted) and omit `folderName` (filled from the folder basename in `switch_to_version`).

### Our behavior
- `plan_manual_import` (`src/arr/manual_import.rs`) computes a validated 1-to-1 import plan:
  1. Protects real episodes from extras filtering: files Sonarr already mapped (unless in an extra directory and mapped only to Season 0 while `season > 0`) and files carrying explicit episode markers are never dropped. Only unmapped files in extra folders (`Extras/`, `Specials/`, `NCOP/`, `Sample/`, etc.) or with unambiguous extra filename tokens (`sample`, `trailer`, `ncop`, `nced`, `creditless`, `ova`, `oad`, `pv`, `cm`, `menu`, or numbered variants like `NCOP1` / `OP1` / `ED2` / `SP01` / `OVA1`) are skipped. Generic episode-title words (`ending`, `opening`, `special`, `extra`, `bonus`, `preview`, `teaser`, `recap`) are not matched in filenames.
  2. Aborts (`None`) if any candidate was mapped by Sonarr to a season other than `season`, so Season 2 files are never remapped into Season 1.
  3. Enforces a rejection **whitelist** unconditionally (even when `allow_existing == true`): only parse/mapping rejections, among them `"Invalid season or episode"`, which is what Sonarr says of every file name it can't read (plus upgrade/existing-file/cutoff/custom-format/quality-profile rejections for replacements) are ignorable. Any defect rejection (`"No audio"`, `"Sample"`, `"Corrupt"`, `"Unwanted"`, unknown/empty text) aborts the plan.
  4. Strips noise tokens (resolutions, codecs, audio channels, years, 8-hex CRC32 tags, `v2` revision suffixes) and parses unmapped files in three stages:
     - **Stage A (explicit markers):** `S01E01` / `S01E01E02`, `1x05`, `E05` / `Ep 05` / `Episode 05`, Cyrillic `Серія 05` / `Серия 05` / `Випуск 05` (prefix or suffix), and `04 з 12` / `04 из 12` / `04 of 12`. Any wrong-season marker (`S02E01`, `2x01`, `S02`, `Season 2`, `Сезон 2`) aborts immediately (`ExplicitParse::WrongSeason` → `None`) instead of falling through.
     - **Stage B (batch diff across `>= 2` files):** isolates the single varying numeric slot across aligned tokens (or stripped common char prefix/suffix), ignoring constant numbers in titles like `Mob Psycho 100` or `86`.
     - **Stage C (single remaining file):** strips season and non-episode qualifiers (`S01`, `Season 1`, `Сезон 1`, `part`, `pt`, `disc`, `disk`, `cd`, `vol`, `volume`, `cour`, `ver`, `version`, `часть`, `частина`, `диск`, `том`) and accepts the lone remaining integer.
  5. Resolves parsed episode numbers against `season` episodes by `episode_number`, falling back to `absolute_episode_number` (anime Season 2+).
  6. For replacements, `plan_replacement_manual_import_explained` verifies the plan replaces **every** episode owned by `old_here` (`ImportPlan::check_covers_old_files`, via `episode_file_id`, with a `has_file` + count fallback when it is 0 everywhere) and that no other episode shares a replaced file (`check_keeps_episodes`).
- Where it runs automatically:
  - **Replacements (`src/shell/replacing.rs`):**
    - Once the download is refused, as no better or for its file names, `advance()` plans importing it over what there is (`Client::plan_replacing`, shared with the Downloads page): only the episodes the download is of, each of which it must cover. A refused plan ends the replacement with the reason, the old files untouched.
    - Nothing is ever deleted through the API. The import is started once (`Client::start_import`) and saved with the replacement (`Replacement::importing`), so it's followed across restarts (`Client::import_ended`), and done only when everything in it has a new file.
    - Any error from Sonarr during planning or triggering `ManualImport` is caught and logged, `manual_import_attempted = true` is persisted, and the user is notified rather than retrying every minute forever.
  - **Regular downloads (`src/arr/downloads/mod.rs`):**
    - For any blocked single-season Sonarr download (excluding pure `"not a ... upgrade"` refusals), attempts `try_auto_manual_import(..., allow_existing = false)` once per `download_id`. On trigger, schedules a queue refresh after 5 seconds.
  - **Downloads page & Activity tab (`src/arr/downloads/mod.rs`, `src/shell/downloads/rows.rs`):**
    - Blocked (`State::ImportBlocked`) rows show a one-click **Replace existing** (when Sonarr/Radarr refused for upgrade/existing-file reasons) or **Import** button (for unmapped Sonarr downloads).
    - **Replace existing** replaces the episodes the download is of, leaving the rest of the season alone; Radarr's is a `ManualImport` too. Runs the same planning checks, then `import_over` (section 3), showing `Working…`, then how much was imported or the exact problem.
    - Clicking the button stops event propagation so it resolves in place without navigating away.

### Edge cases
- **No silent overwrites:** When `allow_existing == false`, `plan_manual_import` returns `None` if all candidate files were already mapped by Sonarr, if any candidate has a non-whitelisted rejection, or if any target episode already has `has_file == true`.
- **No partial replacements:** Even when `allow_existing == true`, any non-whitelisted rejection (e.g. `"No audio"`) or missing coverage for any episode in `old_here` aborts without deleting old files.
- **Strict 1-to-1 mapping:** Missing `quality`, any unmapped non-extra file, wrong-season marker/mapping, an unresolvable episode number, or duplicate episode IDs across files aborts the plan (`None`).
- **Single-attempt limit:** `manual_import_attempted` (replacements, persisted even on Sonarr HTTP errors) and `auto_import_tried` (regular downloads) guarantee at most one `ManualImport` attempt per download/replacement; failures are logged to `app.log` and never loop.

## 3. Downloaded Versions & Switching

### Backend quirks
- Download clients such as qBittorrent keep finished torrents on disk for seeding, so a version that was replaced in the library can be imported again with `ManualImport`, without downloading it.
- History (`GET /api/v3/history/series?seriesId=…&seasonNumber=…`, `GET /api/v3/history/movie?movieId=…`) has the release's name on `grabbed`, and on `downloadFolderImported` one line **per episode**, titled by file, with `droppedPath`, `importedPath` and the library's `fileId`.
- An import that isn't of a followed download (which switching back is) is logged **without a `downloadId`**.
- `ManualImport` replaces each old file itself as the new one is imported (`UpgradeMediaFileService`), recycling it and keeping the episode monitored. Deleting files through the API first does neither, and loses them all if the import then fails.
- The command is `completed` even when files in it failed to import; only the app's log says so.
- `folder` may also be a single file, which spares scanning a download folder shared by everything.

### Our behavior
- **Finding versions** (`Client::discover_versions`, `src/arr/versions.rs`): history events are grouped by `downloadId`. Imports without one belong to the version whose files they import; files of no known version are grouped by their folder. A pack is named by its release and its folder, never by one of its files. Finished downloads waiting in the queue are listed too.
- **What's in use** (`mark_in_use`): an episode is its last import's, if that file is still in the library. A version is `Fully`, `Partly` or not in use, so a season downloaded week by week has every episode's version current.
- **The ledger** (`downloaded_versions` in `library.db`) keeps versions the apps have since forgotten. `Db::sync_downloaded_versions` takes in each discovery at once. Forgotten versions are remembered in `forgotten_versions`, as the apps' histories still have them, and come back only if they're used again.
- **On disk or not** (`check_version_on_disk`): all of its files must still be there. A check that failed says "Couldn't check", not "Removed". The exception: some Radarr versions answer HTTP 500 ("Object reference not set") for a download removed from the client; if nothing is at the recorded path either, it's "Removed".
- **Switching** (`switch_to_version`): refuses if any of its files is gone, if the files can't be matched to episodes one to one, if the app finds something wrong with them, or if an episode sharing a file with a replaced one would be lost. Only the episodes the version has are replaced.
- **Importing** (`Client::import_over`), shared with **Replace existing** and **Import** on the Downloads page: nothing is deleted beforehand. It waits for the command as long as that takes (up to 3 hours, and through missed answers), then checks that every episode has a new file, and otherwise says which kept the old one and which have none.
- **Following a switch** (`Releases::switch_version`, `src/shell/releases/mod.rs`): one at a time for each movie or season, kept apart from the panel, so closing the panel loses neither its progress nor how it ended. Jellyfin is then asked to scan, and its library fetched again.
- **Versions** opens the list without searching the indexers, also for a season or movie without files that has remembered versions. **Search Releases** only searches, marking releases that are in use or downloaded.
- Downloads of something Jellyfin lacks lead to its Sonarr or Radarr page (`downloads::tracked_target`).

## 4. Enforcing Tests

- `src/arr/replace.rs`:
  - `tests::matches_cyrillic_torrent_name_via_prior_downloads_snapshot`
  - `tests::release_key_handles_cyrillic_titles`
  - `tests::post_swap_import_blocked_waits_until_timeout`
  - `tests::pinned_download_prevents_hijack_and_ignores_single_episode_for_pack`
- `src/arr/manual_import.rs`:
  - `tests::maps_cyrillic_season_pack_and_ignores_extras`
  - `tests::batch_diff_ignores_constant_numbers_in_title`
  - `tests::resolves_absolute_numbering_for_season_two`
  - `tests::parses_cyrillic_explicit_markers`
  - `tests::enforces_safety_guardrails`
  - `tests::try_auto_manual_import_posts_command_to_sonarr`
  - `tests::imports_files_whose_names_sonarr_cannot_read`
  - `tests::a_shared_file_is_only_replaced_whole`
  - `tests::deserializes_null_episodes_and_languages_from_sonarr`
  - `tests::manual_import_for_omits_target_id_on_folder_queries`
  - `tests::rejects_bad_files_even_for_replacements`
  - `tests::covers_old_files_rejects_partial_replacements`
  - `tests::keeps_real_episodes_with_extra_like_titles`
  - `tests::refuses_season_two_files_and_part_two_misparse`
- `src/shell/replacing.rs`:
  - `tests::bad_or_partial_download_deletes_no_old_files`
  - `tests::sonarr_error_marks_manual_import_attempted`
  - `tests::a_refused_release_is_imported_over_the_old_files_without_deleting_them`
  - `tests::a_single_episode_replaces_only_that_episode`
  - `tests::what_did_not_get_imported_is_told`
  - `tests::a_pack_missing_an_episode_is_left_alone`
  - `tests::an_import_finished_while_sonarr_restarted_still_counts`
- `src/arr/downloads/mod.rs`:
  - `tests::blocked_action_classifies_sonarr_and_radarr_downloads`
  - `tests::replaces_a_season_without_deleting_it_first`
  - `tests::replaces_one_episode_and_leaves_the_rest`
  - `tests::refuses_a_pack_with_episodes_missing_or_bad_files`
  - `tests::imports_files_sonarr_cannot_name_and_says_what_failed`
- `src/library/db.rs`:
  - `tests::downloaded_versions_upsert_merge_current_and_delete`
- `src/arr/downloads/titles.rs`:
  - `tests::tracked_target_resolves_sonarr_and_radarr_fallbacks`
- `src/arr/versions.rs` (on `src/arr/fake.rs`, a Sonarr that behaves as its source does):
  - `tests::switching_back_and_forth_keeps_the_list_as_it_was`
  - `tests::a_partly_failed_import_is_reported_as_such`
  - `tests::weekly_episodes_are_each_in_use_and_switched_alone`
  - `tests::refuses_a_version_that_lost_files`
  - `tests::waits_for_a_slow_import`
  - `tests::a_pack_is_named_by_its_release_and_folder`
  - `tests::a_forgotten_version_stays_away_until_downloaded_again`
  - `tests::finished_downloads_waiting_in_the_queue_are_listed`
  - `tests::a_failed_check_is_an_error_not_a_missing_file`
  - `tests::never_imports_files_outside_the_download_folder`
  - `tests::a_movie_is_switched_and_checked`
- `src/jellyfin/client.rs`:
  - `tests::refresh_library_posts_with_authorization_header`
