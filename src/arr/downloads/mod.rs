//! What Sonarr and Radarr are downloading for each Jellyfin server and what
//! they recently added. `Downloads` asks the set-up apps: every few seconds
//! while a page shows it, now and then otherwise (for the sidebar's count).
//! It also finds the library's show or movie a download is of.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use anyhow::bail;
use gpui::{App, Context, Entity};

use crate::arr::connections::{self, ConnectedApp, Connections, Id};
use crate::arr::{
    AutoImportOutcome, Client, Download, DownloadState, Kind, Subject, Target as ReplaceTarget,
    refused_as_no_better,
};
use crate::library::Library;

mod attention;
mod feeds;
mod titles;

pub use attention::Attention;
use feeds::Answer;
pub use feeds::{AppFeed, Entry, Feed, Feeds, Quiet, latest, quiet};
use titles::TitleCache;
pub use titles::{Target, TitleIndex};

/// How many history lines are asked for.
const RECENT_LIMIT: usize = 20;

/// The one-click action available on a `Can't import` download row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockedAction {
    ReplaceExisting,
    Import,
}

impl BlockedAction {
    pub fn label(self) -> &'static str {
        match self {
            BlockedAction::ReplaceExisting => "Replace existing",
            BlockedAction::Import => "Import",
        }
    }
}

/// Live progress/result of a user-triggered resolve action for one download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportActionState {
    Running,
    Triggered(String),
    Error(String),
}

/// True when Sonarr/Radarr refused a download because existing files are kept.
fn is_replacement_refusal(download: &Download) -> bool {
    if refused_as_no_better(download) {
        return true;
    }
    download.messages.iter().any(|m| {
        let lower = m.to_ascii_lowercase();
        (lower.contains("not a") && lower.contains("upgrade"))
            || lower.contains("already exists")
            || lower.contains("existing episode")
    })
}

/// Determines which in-app action (if any) can resolve a blocked download row.
pub fn blocked_action(kind: Kind, download: &Download) -> Option<BlockedAction> {
    if download.state != DownloadState::ImportBlocked {
        return None;
    }
    match kind {
        Kind::Sonarr => {
            if download.download_id.is_none()
                || download.series_id.is_none()
                || single_season(&download.subject).is_none()
            {
                return None;
            }
            if is_replacement_refusal(download) {
                Some(BlockedAction::ReplaceExisting)
            } else {
                Some(BlockedAction::Import)
            }
        }
        Kind::Radarr => (download.movie_id.is_some() && refused_as_no_better(download))
            .then_some(BlockedAction::ReplaceExisting),
    }
}

/// The set-up apps' queues and histories, kept current.
pub struct Downloads {
    connections: Entity<Connections>,
    library: Entity<Library>,
    /// What the apps last said; copied if it changes while a page holds it.
    feeds: Rc<Feeds>,
    /// The library's titles, for finding what a download is of.
    titles: TitleCache,
    attention: Attention,
    polling: bool,
    /// Download ids already checked once for automatic Sonarr `ManualImport`.
    auto_import_tried: HashSet<String>,
    /// Status of manual resolve clicks per `(app, download.id)`.
    import_actions: HashMap<(Id, String), ImportActionState>,
}

impl Downloads {
    /// Follows the apps of `connections` from when the first one is set up.
    pub fn new(
        connections: Entity<Connections>,
        library: Entity<Library>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.subscribe(&connections, |this, _, event, cx| {
            this.on_connections_event(event, cx)
        })
        .detach();
        Self {
            connections,
            library,
            feeds: Rc::default(),
            titles: TitleCache::default(),
            attention: Attention::default(),
            polling: false,
            auto_import_tried: HashSet::new(),
            import_actions: HashMap::new(),
        }
    }

    /// Status of an in-app resolve action for `download_id`, if any.
    pub fn import_action(&self, id: Id, download_id: &str) -> Option<&ImportActionState> {
        self.import_actions.get(&(id, download_id.to_string()))
    }

    /// Safely resolves a `Can't import` Sonarr or Radarr download in-app
    /// without opening Sonarr/Radarr's web UI.
    pub fn resolve_blocked(&mut self, id: Id, download: Download, cx: &mut Context<Self>) {
        let Some(client) = self.connections.read(cx).apps().client(id) else {
            return;
        };
        let key = (id, download.id.clone());
        if matches!(
            self.import_actions.get(&key),
            Some(ImportActionState::Running)
        ) {
            return;
        }
        self.import_actions
            .insert(key.clone(), ImportActionState::Running);
        cx.notify();
        let download_id = download.id.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { resolve_blocked_download(&client, &download) })
                .await;
            match result {
                Ok(msg) => {
                    eprintln!("[downloads] resolved blocked download ({download_id}): {msg}");
                    this.update(cx, |this, cx| {
                        this.import_actions
                            .insert(key, ImportActionState::Triggered(msg));
                        cx.notify();
                    })
                    .ok();
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(3))
                        .await;
                    this.update(cx, |this, cx| this.refresh(cx)).ok();
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    eprintln!("[downloads] resolve blocked ({download_id}): {msg}");
                    this.update(cx, |this, cx| {
                        this.import_actions
                            .insert(key, ImportActionState::Error(msg));
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// What the apps last said, to draw from.
    pub fn feeds(&self) -> Rc<Feeds> {
        self.feeds.clone()
    }

    /// Downloads in progress, for the sidebar.
    pub fn active(&self) -> usize {
        self.feeds.active()
    }

    /// One app's downloads in progress.
    pub fn active_for(&self, id: Id) -> usize {
        self.feeds.active_for(id)
    }

    /// Says who follows the downloads now, which sets how often they're asked.
    pub fn set_attention(&mut self, attention: Attention) {
        self.attention = attention;
    }

    /// The library's titles as of now, for many lookups in a row.
    pub fn titles(&self, cx: &App) -> Rc<TitleIndex> {
        self.titles.index(&self.library.read(cx).catalog())
    }

    /// The show or movie in the server's library a line is about.
    pub fn target(&self, server: i64, subject: &Subject, cx: &App) -> Option<Target> {
        self.titles(cx).target(server, subject)
    }

    fn on_connections_event(&mut self, event: &connections::Event, cx: &mut Context<Self>) {
        match *event {
            connections::Event::Synced => self.start_poll(cx),
            connections::Event::Saved { .. } => {
                self.start_poll(cx);
                // Already polling for another app: this one's count
                // shouldn't wait for the next round.
                self.refresh(cx);
            }
        }
    }

    /// Keeps the downloads current from now on, once any app is set up.
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        if self.polling || self.connections.read(cx).apps().connected().is_empty() {
            return;
        }
        self.polling = true;
        self.refresh(cx);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(attention::LOOKING).await;
                let alive = this.update(cx, |this, cx| {
                    let since_fetched = this.feeds.since_fetched(Instant::now());
                    if attention::is_due(this.attention, since_fetched) {
                        this.refresh(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Asks every set-up app for its queue (and, now and then, history).
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let apps = self.connections.read(cx).apps().connected();
        let connected: Vec<Id> = apps.iter().map(|app| app.id).collect();
        Rc::make_mut(&mut self.feeds).start_round(&connected, Instant::now());
        for app in apps {
            if Rc::make_mut(&mut self.feeds).start_loading(app.id) {
                self.ask(app, cx);
            }
        }
    }

    /// Asks one app, off the UI thread, and takes its answer.
    fn ask(&mut self, app: ConnectedApp, cx: &mut Context<Self>) {
        let ConnectedApp { id, client } = app;
        let previous = self.feeds.previous(id);
        let import_client = client.clone();
        cx.spawn(async move |this, cx| {
            let (downloads, recent) = cx
                .background_executor()
                .spawn(async move {
                    let downloads = client.downloads()?;
                    let ids: HashSet<String> = downloads.iter().map(|d| d.id.clone()).collect();
                    let stale = previous
                        .is_none_or(|previous| previous.history_is_stale(&ids, Instant::now()));
                    let recent = stale.then(|| client.recent(&ids, RECENT_LIMIT));
                    anyhow::Ok((downloads, recent))
                })
                .await
                .map_or_else(|e| (Err(e), None), |(d, r)| (Ok(d), r));
            this.update(cx, |this, cx| {
                let to_import = if id.kind == Kind::Sonarr
                    && let Ok(list) = &downloads
                {
                    this.pick_auto_imports(list)
                } else {
                    Vec::new()
                };
                if let Ok(list) = &downloads {
                    let present: HashSet<&str> = list.iter().map(|d| d.id.as_str()).collect();
                    this.import_actions.retain(|(app_id, dl_id), state| {
                        *app_id != id
                            || matches!(state, ImportActionState::Running)
                            || present.contains(dl_id.as_str())
                    });
                }
                let answer = Answer { downloads, recent };
                Rc::make_mut(&mut this.feeds).answered(id, answer, Instant::now());
                for (dl_id, series_id, season) in to_import {
                    this.spawn_auto_import(import_client.clone(), dl_id, series_id, season, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Picks blocked Sonarr downloads that haven't been tried for automatic
    /// `ManualImport` yet, recording each id so it's attempted at most once.
    fn pick_auto_imports(&mut self, downloads: &[Download]) -> Vec<(String, i64, u32)> {
        let mut out = Vec::new();
        for download in downloads {
            if download.state != DownloadState::ImportBlocked || refused_as_no_better(download) {
                continue;
            }
            let (Some(dl_id), Some(series_id)) =
                (download.download_id.as_deref(), download.series_id)
            else {
                continue;
            };
            let Some(season) = single_season(&download.subject) else {
                continue;
            };
            if self.auto_import_tried.insert(dl_id.to_string()) {
                out.push((dl_id.to_string(), series_id, season));
            }
        }
        out
    }

    fn spawn_auto_import(
        &self,
        client: Client,
        download_id: String,
        series_id: i64,
        season: u32,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let dl_id = download_id.clone();
            let result = cx
                .background_executor()
                .spawn(
                    async move { client.try_auto_manual_import(&dl_id, series_id, season, false) },
                )
                .await;
            match result {
                Ok(AutoImportOutcome::Triggered(n)) => {
                    eprintln!(
                        "[downloads] auto ManualImport triggered for {n} episode(s) ({download_id})"
                    );
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(5))
                        .await;
                    this.update(cx, |this, cx| this.refresh(cx)).ok();
                }
                Ok(AutoImportOutcome::Skipped) => {}
                Err(e) => {
                    eprintln!("[downloads] auto ManualImport failed ({download_id}): {e:#}");
                }
            }
        })
        .detach();
    }
}

/// The season number when all episodes of a download belong to one season.
fn single_season(subject: &Subject) -> Option<u32> {
    let Subject::Episodes { episodes, .. } = subject else {
        return None;
    };
    let first = episodes.first()?.0;
    episodes.iter().all(|(s, ..)| *s == first).then_some(first)
}

/// Executes a validated in-app replace or manual import for a blocked download.
fn resolve_blocked_download(client: &Client, download: &Download) -> anyhow::Result<String> {
    let Some(action) = blocked_action(client.kind, download) else {
        bail!("This download can't be resolved automatically.");
    };
    match client.kind {
        Kind::Sonarr => {
            let dl_id = download
                .download_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("Missing download id from Sonarr"))?;
            let series_id = download
                .series_id
                .ok_or_else(|| anyhow::anyhow!("Missing series id from Sonarr"))?;
            let season = single_season(&download.subject)
                .ok_or_else(|| anyhow::anyhow!("Download spans multiple seasons"))?;
            if action == BlockedAction::ReplaceExisting {
                let target = ReplaceTarget::Season {
                    series: series_id,
                    season,
                };
                let old_files = client.files(target)?;
                let plan = match client.plan_replacement_manual_import_explained(
                    dl_id, series_id, season, &old_files,
                )? {
                    Ok(plan) => plan,
                    Err(reason) => bail!("Can't replace safely: {reason}"),
                };
                for (deleted, &file_id) in old_files.iter().enumerate() {
                    if let Err(e) = client.delete_file(target, file_id) {
                        bail!(
                            "Deleted {deleted} old file(s), then failed deleting {file_id}: {e:#}"
                        );
                    }
                }
                if let Err(e) = client.run_manual_import(&plan.files) {
                    let _ = client.import_finished();
                    bail!("Deleted old files, but Sonarr ManualImport failed: {e:#}");
                }
                Ok(format!("Replacing {} episode(s)…", plan.mapped_episodes))
            } else {
                let plan =
                    match client.plan_manual_import_explained(dl_id, series_id, season, false)? {
                        Ok(plan) => plan,
                        Err(reason) => bail!("Can't import automatically: {reason}"),
                    };
                client.run_manual_import(&plan.files)?;
                Ok(format!("Importing {} episode(s)…", plan.mapped_episodes))
            }
        }
        Kind::Radarr => {
            let movie_id = download
                .movie_id
                .ok_or_else(|| anyhow::anyhow!("Missing movie id from Radarr"))?;
            let target = ReplaceTarget::Movie { movie: movie_id };
            let old_files = client.files(target)?;
            for (deleted, &file_id) in old_files.iter().enumerate() {
                if let Err(e) = client.delete_file(target, file_id) {
                    bail!("Deleted {deleted} old file(s), then failed deleting {file_id}: {e:#}");
                }
            }
            client.import_finished()?;
            Ok("Replacing existing file…".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn season_download(messages: &[&str]) -> Download {
        Download {
            id: "DL1".into(),
            download_id: Some("DL1".into()),
            series_id: Some(417),
            movie_id: None,
            subject: Subject::Episodes {
                show: "NIPPON SANGOKU".into(),
                year: Some(2026),
                episodes: (1..=12).map(|e| (1, e, None)).collect(),
            },
            release: "Три нації багряного сонця [РГ][1080p x265]".into(),
            quality: Some("WEBRip-1080p".into()),
            size: 6_300_000_000.0,
            sizeleft: 0.0,
            timeleft: None,
            state: DownloadState::ImportBlocked,
            messages: messages.iter().map(|m| m.to_string()).collect(),
            client: Some("qBittorrent".into()),
        }
    }

    #[test]
    fn blocked_action_classifies_sonarr_and_radarr_downloads() {
        let pure_upgrade = season_download(&[
            "One or more episodes expected in this release were not imported or missing from the release",
            "Not a quality revision upgrade for existing episode file(s)",
        ]);
        assert_eq!(
            blocked_action(Kind::Sonarr, &pure_upgrade),
            Some(BlockedAction::ReplaceExisting)
        );

        let mixed = season_download(&[
            "Not an upgrade for existing episode file(s)",
            "Unable to parse file",
        ]);
        assert_eq!(
            blocked_action(Kind::Sonarr, &mixed),
            Some(BlockedAction::ReplaceExisting)
        );

        let unmapped = season_download(&["Unable to parse file"]);
        assert_eq!(
            blocked_action(Kind::Sonarr, &unmapped),
            Some(BlockedAction::Import)
        );

        let mut downloading = pure_upgrade.clone();
        downloading.state = DownloadState::Downloading;
        assert_eq!(blocked_action(Kind::Sonarr, &downloading), None);

        let radarr_upgrade = Download {
            id: "M1".into(),
            download_id: Some("M1".into()),
            series_id: None,
            movie_id: Some(42),
            subject: Subject::Movie {
                title: "Heat".into(),
                year: Some(1995),
            },
            release: "Heat.1995.1080p".into(),
            quality: Some("Bluray-1080p".into()),
            size: 100.0,
            sizeleft: 0.0,
            timeleft: None,
            state: DownloadState::ImportBlocked,
            messages: vec!["Not an upgrade for existing movie file.".into()],
            client: None,
        };
        assert_eq!(
            blocked_action(Kind::Radarr, &radarr_upgrade),
            Some(BlockedAction::ReplaceExisting)
        );

        let mut radarr_other = radarr_upgrade;
        radarr_other.messages = vec!["No files found are eligible for import".into()];
        assert_eq!(blocked_action(Kind::Radarr, &radarr_other), None);
    }

    type RecordedRequests = Arc<Mutex<Vec<(String, String)>>>;

    fn spawn_fake_sonarr(
        max_requests: usize,
        manual_import_body: String,
        episodes_body: String,
        files_body: String,
    ) -> (String, RecordedRequests, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_srv = seen.clone();
        let handle = thread::spawn(move || {
            for _ in 0..max_requests {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let n = stream.read(&mut chunk).unwrap();
                    if n == 0 {
                        return;
                    }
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
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let req_body = String::from_utf8_lossy(&buf[header_end..header_end + content_len])
                    .into_owned();
                let (status, body) = if line.starts_with("GET /api/v3/episodefile") {
                    ("200 OK", files_body.as_str())
                } else if line.starts_with("GET /api/v3/manualimport") {
                    ("200 OK", manual_import_body.as_str())
                } else if line.starts_with("GET /api/v3/episode?seriesId=417") {
                    ("200 OK", episodes_body.as_str())
                } else if line.starts_with("DELETE /api/v3/episodefile/")
                    || line.starts_with("POST /api/v3/command")
                {
                    ("200 OK", "{}")
                } else {
                    ("500 Internal Server Error", r#"{"message":"unexpected"}"#)
                };
                seen_srv.lock().unwrap().push((line, req_body));
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });
        (format!("http://{addr}"), seen, handle)
    }

    #[test]
    fn resolve_blocked_replaces_full_cyrillic_season_pack() {
        let files_json: String = serde_json::Value::Array(
            (1..=12)
                .map(|n| serde_json::json!({"id": 14212 + n, "seasonNumber": 1}))
                .collect(),
        )
        .to_string();
        let eps_json: String = serde_json::Value::Array(
            (1..=12)
                .map(|n| {
                    serde_json::json!({
                        "id": 100 + n,
                        "seasonNumber": 1,
                        "episodeNumber": n,
                        "hasFile": true,
                        "episodeFileId": 14212 + n
                    })
                })
                .collect(),
        )
        .to_string();
        let import_json: String = serde_json::Value::Array(
            (1..=12)
                .map(|n| {
                    serde_json::json!({
                        "path": format!("/dl/ep{n:02}.mkv"),
                        "relativePath": format!("Три нації багряного сонця [РГ] - {n:02} [1080p x265].mkv"),
                        "folderName": "pack",
                        "episodes": [{"id": 100 + n, "seasonNumber": 1}],
                        "quality": {"quality": {"id": 15, "name": "WEBRip-1080p"}},
                        "languages": [{"id": 23, "name": "Ukrainian"}],
                        "rejections": [{"reason": "Not a quality revision upgrade for existing episode file(s)"}]
                    })
                })
                .collect(),
        )
        .to_string();

        // 1 episodefile + 1 manualimport + 1 episode + 12 deletes + 1 command = 16
        let (url, seen, handle) = spawn_fake_sonarr(16, import_json, eps_json, files_json);
        let client = Client::new(Kind::Sonarr, &url, "secret");
        let dl = season_download(&[
            "One or more episodes expected in this release were not imported or missing from the release",
            "Not a quality revision upgrade for existing episode file(s)",
        ]);
        let msg = resolve_blocked_download(&client, &dl).unwrap();
        handle.join().unwrap();

        assert_eq!(msg, "Replacing 12 episode(s)…");
        let seen = seen.lock().unwrap();
        let deletes = seen
            .iter()
            .filter(|(line, _)| line.starts_with("DELETE /api/v3/episodefile/"))
            .count();
        assert_eq!(deletes, 12);
        let (_, cmd_body) = seen
            .iter()
            .find(|(line, _)| line.starts_with("POST /api/v3/command"))
            .unwrap();
        let cmd: serde_json::Value = serde_json::from_str(cmd_body).unwrap();
        assert_eq!(cmd["name"], "ManualImport");
        assert_eq!(cmd["files"].as_array().unwrap().len(), 12);
    }

    #[test]
    fn resolve_blocked_refuses_partial_or_bad_replacement_without_deleting() {
        let files_json =
            r#"[{"id":10,"seasonNumber":1},{"id":11,"seasonNumber":1},{"id":12,"seasonNumber":1}]"#
                .to_string();
        let eps_json = r#"[
            {"id":101,"seasonNumber":1,"episodeNumber":1,"hasFile":true,"episodeFileId":10},
            {"id":102,"seasonNumber":1,"episodeNumber":2,"hasFile":true,"episodeFileId":11},
            {"id":103,"seasonNumber":1,"episodeNumber":3,"hasFile":true,"episodeFileId":12}
        ]"#
        .to_string();
        let partial_json = r#"[{
            "path":"/dl/ep01.mkv",
            "relativePath":"Show.S01E01.mkv",
            "folderName":"pack",
            "episodes":[{"id":101,"seasonNumber":1}],
            "quality":{"quality":{"id":15,"name":"WEBRip-1080p"}},
            "languages":[{"id":23,"name":"Ukrainian"}],
            "rejections":[{"reason":"Not a quality revision upgrade for existing episode file(s)"}]
        }]"#
        .to_string();

        let (url, seen, handle) = spawn_fake_sonarr(3, partial_json, eps_json, files_json);
        let client = Client::new(Kind::Sonarr, &url, "secret");
        let dl = season_download(&["Not a quality revision upgrade for existing episode file(s)"]);
        let err = resolve_blocked_download(&client, &dl).unwrap_err();
        handle.join().unwrap();

        assert!(
            err.to_string().contains("only covers 1 of 3"),
            "unexpected error: {err}"
        );
        let seen = seen.lock().unwrap();
        assert!(!seen.iter().any(|(l, _)| l.starts_with("DELETE ")));
        assert!(!seen.iter().any(|(l, _)| l.starts_with("POST ")));
    }
}
