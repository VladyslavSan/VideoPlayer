# Sonarr & Radarr Release Behaviors

VideoPlayer sits in front of upstream Sonarr and Radarr instances that we do not fork or host. This spec documents the backend quirks we rely on, how VideoPlayer absorbs them for the user, and the tests that enforce each contract.

## 1. Interactive Release Grab & Stale Search Cache

### Backend quirk
- Sonarr and Radarr expose two endpoints for grabbing releases:
  - `POST /api/v3/release/push` runs the automatic decision engine and has **no override flag**. Releases rejected for custom format score, cutoff, or monitoring rules are dropped instead of downloaded.
  - `POST /api/v3/release` (`{ "guid": ..., "indexerId": ... }`) is the only API that force-grabs a rejected release, matching the interactive search UI.
- `GET /api/v3/release` only keeps results in a temporary **in-memory cache** inside Sonarr/Radarr. If the user waits too long before clicking **Download**, `POST /api/v3/release` returns HTTP `404`.
- `POST /api/v3/release` also returns HTTP `404` when Sonarr/Radarr cannot parse or map the release automatically:
  - Sonarr: `"Unable to parse episodes in the release, will need to be manually provided"` or `"Unable to find matching series and episodes, will need to be manually provided"`.
  - Radarr: `"Unable to find matching movie, will need to be manually provided"`.
  - Both upstream `ReleaseController.DownloadRelease` handlers accept a retry with `"shouldOverride": true` plus explicit target fields:
    - Sonarr requires non-null `seriesId`, non-empty `episodeIds`, `quality`, and `languages`.
    - Radarr requires non-null `movieId`, `quality`, and `languages`.

### Our behavior
- `Client::grab_for(target, release)` (`src/arr/mod.rs`) performs one initial `POST /api/v3/release`.
- On a manual-override `404` (`is_manual_override_404`, matching `"will need to be manually provided"`), VideoPlayer transparently:
  1. Fetches the season's episode IDs via `GET /api/v3/episode?seriesId=<id>` (Sonarr) — or uses `movieId` (Radarr). For Sonarr seasons, `override_season_episode_ids` sends:
     - Only the explicitly parsed episode ID(s) when `release.title` carries explicit markers (e.g. `S01E02`, `Серія 02`).
     - All episode IDs in `season` **only** when `release.full_season` is `true` or the title explicitly marks a season pack (`(S1)`, `S01`, `Season 1`, `Сезон 1`, `complete`, `season pack`, `full season`, or an explicit range like `01-12`), and no episode is counted: `S2 - 05` is the fifth only, `1-5 з 12` the first five, `12 з 12` all of them (`numbered_episodes`).
     - Empty (failing with Sonarr's original error) for wrong-season titles or ambiguous non-pack releases so a single episode is never grabbed as a whole season.
  2. Builds the override payload via `override_grab_body` (`shouldOverride: true`, target ID(s), and the release's `quality` and `languages`).
  3. Logs the override retry to `app.log` and retries `POST /api/v3/release` once.
- On a stale-cache `404` (`is_stale_release_404`), VideoPlayer transparently:
  1. Logs the cache-expiration retry to `app.log`.
  2. Re-runs `GET /api/v3/release` once for `target` to repopulate Sonarr/Radarr's cache.
  3. Looks up the release in the fresh results (`find_matching_release`) in strict priority order:
     1. Exact `(indexer_id, guid)` match.
     2. Unique `(indexer_id, page())` match (when `infoUrl` is an `http://` or `https://` URL) to tolerate rotated GUIDs from expiring tokens.
     3. Unique `(indexer_id, title, size)` match (only when `size > 0`).
  4. Retries `POST /api/v3/release` **at most once** with the matched release's current `guid` — and if that retried grab responds with a manual-override `404`, chains into the `shouldOverride: true` retry above.
- `Releases::grab` (`src/shell/releases/mod.rs`) updates the open release list with the refreshed results on both `GrabOutcome::Sent { refreshed: Some(..), .. }` and `GrabOutcome::Gone { refreshed }`:
  - Clears `panel.indexer` if the previously selected indexer no longer appears in the refreshed list.
  - Marks the actually accepted `guid` as `Sent ✓`, starts replacement tracking (if `replaces`), and emits `Sent { key }` only when the grab succeeded.
  - Shows `"That release is no longer offered by the indexer; the list has been refreshed."` on `GrabOutcome::Gone`.

### Edge cases
- **Missing override metadata:** If `release.quality` is `None` or a Sonarr season has no episodes, `override_grab_body` returns `None` and VideoPlayer surfaces Sonarr/Radarr's original error message instead of sending an invalid override request.
- **Fail fast on other `404`s:** `404`s that are neither manual-override nor stale-cache (e.g. `"Indexer disabled"`) skip both re-searching and override retries and surface immediately.
- **No guessing on ambiguity:** If neither exact `(indexer_id, guid)` nor a *unique* fallback match exists, `find_matching_release` returns `None` and reports `GrabOutcome::Gone` rather than grabbing the wrong torrent.
- **Single retry limit:** Even if a refreshed `POST /api/v3/release` still returns a stale-cache `404` (or the override retry fails), VideoPlayer does not loop.

## 2. API Error Reporting & Logging

### Backend quirk
- Sonarr/Radarr return HTTP `404` both when a server URL is wrong and when a specific API operation fails (missing series, expired release cache, unparsed release).
- Error payloads vary across endpoints and versions: JSON objects with `"message"`, ASP.NET validation-error arrays with `[0].errorMessage`, or empty/HTML bodies.

### Our behavior
- `Client::send_raw` (`src/arr/mod.rs`) reads non-2xx response bodies and logs `[sonarr|radarr] <METHOD> <path> -> HTTP <code>[: <snippet>]` to `app.log` (truncated to 200 chars).
- `api_error` / `error_message` format user-facing errors:
  - `401` → `"{name} didn't accept the API key"`.
  - `404` → returns the parsed JSON `message` when meaningful (ignoring bare `"NotFound"` / `"Not Found"`). Otherwise:
    - `/system/status` → `"no {name} at {base}; check the address"`.
    - `/release` → `"that release is no longer in {name}'s search cache (or couldn't be matched); search again"`.
    - Other paths → `"{name} answered HTTP 404 for {path}[: {snippet}]"`.
  - Other status codes → `"{name} answered HTTP {code}: {msg}"` (or raw snippet when non-JSON).
- `Releases::grab` also logs grab failures to `app.log` before displaying `panel.error`.

### Edge cases
- `"no {name} at {base}; check the address"` is reserved for `/system/status` so valid servers are never misreported as unreachable during release grabs or other API calls.

## 3. Add-Form Post-Add Choice (`Start searching now` vs `Just add it`)

### Backend quirk
- Sonarr and Radarr accept an add-time flag controlling whether to immediately search indexers after adding a show or movie (`searchForMissingEpisodes` / `searchForMovie`). Resetting it on every form open forces users who prefer curating releases manually to toggle it off every single time.

### Our behavior
- The choice is persisted in SQLite settings under `arr_add_search` via `Preferences::add_search` / `Preferences::set_add_search` (`src/shell/preferences.rs`).
- Defaults to `true` (`Start searching now`) when unset or unreadable.
- Loaded into `Finder` in `Pages::new` (`src/shell/arr/mod.rs`), preserved across `Finder::retype` calls, applied in `Pages::fill_form` (`src/shell/arr/finder.rs`), and saved immediately whenever the user clicks either chip.

### Edge cases
- Unreleased Radarr movies (`coming == true`) show the notify option (`Notify me when it's out` vs `Just add it`) and force `search = false` regardless of `arr_add_search`, without overwriting the saved `arr_add_search` preference.

## 4. Enforcing Tests

- `src/arr/mod.rs`:
  - `tests::formats_api_errors_without_blaming_the_address`
  - `tests::distinguishes_stale_cache_404_from_other_errors`
  - `tests::detects_manual_override_404_and_builds_override_body`
  - `tests::matches_refreshed_release_safely`
  - `tests::grab_for_recovers_from_stale_cache_and_fails_fast_on_parse_error`
  - `tests::override_season_episode_ids_guards_single_episodes`
- `src/shell/preferences.rs`:
  - `tests::nothing_saved_gives_the_defaults`
  - `tests::add_search_preference_is_remembered`
- `src/shell/arr/finder.rs`:
  - `tests::retyping_keeps_the_remembered_add_search_choice`
