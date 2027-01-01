# Sonarr & Radarr Imports & Replacements

VideoPlayer sits in front of upstream Sonarr and Radarr instances that we do not fork or host. This spec documents how replacements stay linked to their downloads across mismatched tracker/torrent names and how unmapped Sonarr downloads are imported automatically.

## 1. Cross-Language / Mismatched Replacement Matching

### Backend quirk
- Indexers often report an English or romanized release title (e.g. `Nippon Sangoku (S1) (2026) WEBRip Ai Rem 1080p ...`), while qBittorrent/Sonarr report the torrent's internal folder/display name in another language (e.g. Cyrillic `Три нації багряного сонця [РГ][1080p x265]`).
- Sonarr/Radarr refuse replacement downloads with `"Not a quality revision upgrade..."` / `"Not an upgrade..."` / `"Not a Custom Format upgrade..."`, accompanied by the summary line `"One or more episodes expected in this release were not imported or missing..."`.
- Previously, `Replacement::matches` stripped all non-ASCII characters and matched only by release title, so cross-language torrents were never recognized and the old files were never deleted to unblock the swap.

### Our behavior
- `release_key` (`src/arr/replace.rs`) preserves Unicode alphanumeric characters (lowercased) instead of ASCII-only.
- Before calling `grab_for` for a replacement, `Releases::grab` (`src/shell/releases/mod.rs`) snapshots `prior_downloads` — the queue `Download::id`s already present for that target.
- `Replacement::matching(downloads)` resolves the replacement's download(s) by:
  1. Pinned `matched_download` exclusively once set (pinned in `Replacements::took` the first time a single download matches), so later unrelated downloads (such as a weekly RSS episode) can never hijack the replacement.
  2. Title match (`self.matches(d)`).
  3. Before the download has ever been seen (`!self.seen`), if `prior_downloads` was recorded, the **single** newly appeared download whose `id` is not in `prior_downloads` — except a single-episode download is never matched as a multi-episode season replacement (`old_files.len() > 1`).
- `step()` and `advance()` both use `Replacement::matching`.
- While `replacement.swapped == Some(at)` and `now - at < IMPORTS_WITHIN`, `step()` continues returning `Step::Wait` even if the queue item is still `State::ImportBlocked`, so slow imports (over 60 s) are never falsely reported as failed.

### Edge cases
- **Ambiguous new downloads:** If 2 or more unknown downloads appear after the snapshot, `Replacement::matching` returns empty and `step()` waits rather than guessing and deleting the wrong files.
- **Legacy saved replacements:** `prior_downloads`, `manual_import_attempted`, and `matched_download` are `#[serde(default)]`, so existing saved replacements load cleanly without migration.

## 2. Automated Sonarr `ManualImport`

### Backend quirk
- When a finished download uses non-English/Cyrillic filenames or bare anime numbering (`01`..`12`), Sonarr blocks the download (`trackedDownloadState: importBlocked`) even though every episode file is valid.
- Sonarr exposes:
  - `GET /api/v3/manualimport?downloadId=<id>&filterExistingFiles=false&seriesId=<id>` to list files and metadata (`quality`, `languages`, `folderName`, `releaseGroup`, `releaseType`, parsed `episodes`, `rejections`).
  - `POST /api/v3/command` with `{ "name": "ManualImport", "importMode": "auto", "files": [...] }` to import explicitly mapped files.

### Our behavior
- `plan_manual_import` (`src/arr/manual_import.rs`) computes a validated 1-to-1 import plan:
  1. Protects real episodes from extras filtering: files Sonarr already mapped (unless in an extra directory and mapped only to Season 0 while `season > 0`) and files carrying explicit episode markers are never dropped. Only unmapped files in extra folders (`Extras/`, `Specials/`, `NCOP/`, `Sample/`, etc.) or with unambiguous extra filename tokens (`sample`, `trailer`, `ncop`, `nced`, `creditless`, `ova`, `oad`, `pv`, `cm`, `menu`, or numbered variants like `NCOP1` / `OP1` / `ED2` / `SP01` / `OVA1`) are skipped. Generic episode-title words (`ending`, `opening`, `special`, `extra`, `bonus`, `preview`, `teaser`, `recap`) are not matched in filenames.
  2. Aborts (`None`) if any candidate was mapped by Sonarr to a season other than `season`, so Season 2 files are never remapped into Season 1.
  3. Enforces a rejection **whitelist** unconditionally (even when `allow_existing == true`): only parse/mapping rejections (plus upgrade/existing-file/cutoff/custom-format/quality-profile rejections for replacements) are ignorable. Any defect rejection (`"No audio"`, `"Sample"`, `"Corrupt"`, `"Unwanted"`, unknown/empty text) aborts the plan.
  4. Strips noise tokens (resolutions, codecs, audio channels, years, 8-hex CRC32 tags, `v2` revision suffixes) and parses unmapped files in three stages:
     - **Stage A (explicit markers):** `S01E01` / `S01E01E02`, `1x05`, `E05` / `Ep 05` / `Episode 05`, Cyrillic `Серія 05` / `Серия 05` / `Випуск 05` (prefix or suffix), and `04 з 12` / `04 из 12` / `04 of 12`. Any wrong-season marker (`S02E01`, `2x01`, `S02`, `Season 2`, `Сезон 2`) aborts immediately (`ExplicitParse::WrongSeason` → `None`) instead of falling through.
     - **Stage B (batch diff across `>= 2` files):** isolates the single varying numeric slot across aligned tokens (or stripped common char prefix/suffix), ignoring constant numbers in titles like `Mob Psycho 100` or `86`.
     - **Stage C (single remaining file):** strips season and non-episode qualifiers (`S01`, `Season 1`, `Сезон 1`, `part`, `pt`, `disc`, `disk`, `cd`, `vol`, `volume`, `cour`, `ver`, `version`, `часть`, `частина`, `диск`, `том`) and accepts the lone remaining integer.
  5. Resolves parsed episode numbers against `season` episodes by `episode_number`, falling back to `absolute_episode_number` (anime Season 2+).
  6. For replacements, `plan_replacement_manual_import` calls `ImportPlan::covers_old_files` to verify the plan replaces **every** episode owned by `old_here` (via `episode_file_id`, with a `has_file` + count fallback when `episode_file_id` is 0 everywhere) before any old file is deleted.
- Where it runs automatically:
  - **Replacements (`src/shell/replacing.rs`):**
    - After old files are already deleted (`swapped.is_some()`), if Sonarr still blocks import for a non-upgrade reason, runs `try_auto_manual_import(..., allow_existing = true)` once.
    - Before deleting old files (`swapped.is_none()`), if a mixed refusal would leave the replacement `Stuck`, checks `plan_replacement_manual_import(..., &old_here)` **first** and only deletes old files when a valid, full-coverage 1-to-1 plan exists. Delete/import errors are handled cleanly without deleting blindly or retrying.
    - Any error from Sonarr during planning or triggering `ManualImport` is caught and logged, `manual_import_attempted = true` is persisted, and the user is notified rather than retrying every minute forever.
  - **Regular downloads (`src/arr/downloads/mod.rs`):**
    - For any blocked single-season Sonarr download (excluding pure `"not a ... upgrade"` refusals), attempts `try_auto_manual_import(..., allow_existing = false)` once per `download_id`. On trigger, schedules a queue refresh after 5 seconds.
  - **Downloads page & Activity tab (`src/arr/downloads/mod.rs`, `src/shell/downloads/rows.rs`):**
    - Blocked (`State::ImportBlocked`) rows show a one-click **Replace existing** (when Sonarr/Radarr refused for upgrade/existing-file reasons) or **Import** button (for unmapped Sonarr downloads).
    - Runs the same hardened planning checks (`plan_replacement_manual_import_explained` / `plan_manual_import_explained`) with full old-file episode coverage verification before deleting any existing file, showing inline progress (`Working…` / `Replacing N episode(s)…`) or the exact refusal reason on error.
    - Clicking the button stops event propagation so it resolves in place without navigating away.

### Edge cases
- **No silent overwrites:** When `allow_existing == false`, `plan_manual_import` returns `None` if all candidate files were already mapped by Sonarr, if any candidate has a non-whitelisted rejection, or if any target episode already has `has_file == true`.
- **No partial replacements:** Even when `allow_existing == true`, any non-whitelisted rejection (e.g. `"No audio"`) or missing coverage for any episode in `old_here` aborts without deleting old files.
- **Strict 1-to-1 mapping:** Missing `quality`, any unmapped non-extra file, wrong-season marker/mapping, an unresolvable episode number, or duplicate episode IDs across files aborts the plan (`None`).
- **Single-attempt limit:** `manual_import_attempted` (replacements, persisted even on Sonarr HTTP errors) and `auto_import_tried` (regular downloads) guarantee at most one `ManualImport` attempt per download/replacement; failures are logged to `app.log` and never loop.

## 3. Enforcing Tests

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
  - `tests::rejects_bad_files_even_for_replacements`
  - `tests::covers_old_files_rejects_partial_replacements`
  - `tests::keeps_real_episodes_with_extra_like_titles`
  - `tests::refuses_season_two_files_and_part_two_misparse`
- `src/shell/replacing.rs`:
  - `tests::bad_or_partial_download_deletes_no_old_files`
  - `tests::sonarr_error_marks_manual_import_attempted`
- `src/arr/downloads/mod.rs`:
  - `tests::blocked_action_classifies_sonarr_and_radarr_downloads`
  - `tests::resolve_blocked_replaces_full_cyrillic_season_pack`
  - `tests::resolve_blocked_refuses_partial_or_bad_replacement_without_deleting`
