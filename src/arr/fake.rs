//! A fake Sonarr for tests, doing what the real one does where it matters
//! to imports (`ManualImportService`, `UpgradeMediaFileService` and
//! `HistoryService` in its source):
//!
//! - files are listed by folder, by file or by a followed download's id, and
//!   a folder is ignored when a series id comes without a download id;
//! - each import replaces the episode's old file itself;
//! - a file that fails to import doesn't fail the command;
//! - the history has a line for each episode, without a download id when the
//!   import wasn't of a followed download.
//!
//! It answers as Radarr too, whose one movie is "episode" 0.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

use super::{Client, Kind, Target};

pub const SERIES: i64 = 417;
pub const MOVIE: Target = Target::Movie { movie: 42 };
pub const SEASON: Target = Target::Season {
    series: SERIES,
    season: 1,
};

/// The state of the fake, to set up and look into.
#[derive(Default)]
pub struct State {
    /// Files in the download folder, by path: the episode each is of.
    pub disk: BTreeMap<String, u32>,
    /// The library: an episode's file id and path.
    pub library: BTreeMap<u32, (i64, String)>,
    pub history: Vec<Value>,
    pub queue: Vec<Value>,
    /// Folders of the downloads still followed, by id.
    pub followed: BTreeMap<String, String>,
    /// Episodes whose import fails, which only the log tells of.
    pub failing: HashSet<u32>,
    /// What the file list says against every file, if anything.
    pub rejection: Option<String>,
    /// How often a command is "started" before it's done.
    pub slow: u32,
    /// Commands are forgotten, as after a restart.
    pub forgetful: bool,
    /// Asking for this download's files fails, as in some Radarr versions.
    pub trips_over: Option<String>,
    /// "GET /path?query" of everything asked.
    pub asked: Vec<String>,
    episodes: u32,
    next_file: i64,
    clock: u32,
}

impl State {
    fn now(&mut self) -> String {
        self.clock += 1;
        format!(
            "2026-12-01T10:{:02}:{:02}Z",
            self.clock / 60,
            self.clock % 60
        )
    }

    /// Grabs and imports `release`, a folder with a file for each episode.
    pub fn download(&mut self, id: &str, release: &str, episodes: impl IntoIterator<Item = u32>) {
        let folder = format!("/downloads/{release}");
        for episode in episodes {
            let file = format!("{folder}/{release} - {episode:02}.mkv");
            self.disk.insert(file.clone(), episode);
            let date = self.now();
            self.history.push(json!({
                "eventType": "grabbed", "date": date, "downloadId": id, "episodeId": 100 + episode,
                "sourceTitle": release, "data": {"indexer": "Nyaa", "size": "6000"},
            }));
            self.import(&file, episode, Some(id));
        }
    }

    fn import(&mut self, file: &str, episode: u32, download: Option<&str>) {
        self.next_file += 1;
        let name = file.rsplit('/').next().unwrap();
        // As with a naming format that doesn't tell versions apart.
        let path = format!("/media/Show/S01E{episode:02}.mkv");
        let date = self.now();
        let mut event = json!({
            "eventType": "downloadFolderImported", "date": date, "episodeId": 100 + episode,
            "sourceTitle": name.trim_end_matches(".mkv"),
            "data": {"droppedPath": file, "importedPath": path, "fileId": self.next_file.to_string()},
        });
        if let Some(id) = download {
            event["downloadId"] = json!(id);
        }
        self.history.push(event);
        self.library.insert(episode, (self.next_file, path));
    }

    fn files_at(&self, place: &str) -> Value {
        let folder = format!("{place}/");
        let listed = self
            .disk
            .iter()
            .filter(|(path, _)| *path == place || path.starts_with(&folder));
        listed
            .map(|(path, episode)| {
                let mapped = self.rejection.as_deref() != Some("Invalid season or episode");
                json!({
                    "path": path, "relativePath": path.rsplit('/').next(),
                    "episodes": if mapped { json!([{"id": 100 + episode, "seasonNumber": 1}]) } else { Value::Null },
                    "quality": {"quality": {"id": 3, "name": "WEBDL-1080p"}}, "languages": null,
                    "rejections": self.rejection.iter().map(|r| json!({"reason": r})).collect::<Vec<_>>(),
                })
            })
            .collect()
    }

    fn answer(&mut self, method: &str, path: &str, query: &str, body: &Value) -> Value {
        let param = |name: &str| {
            query
                .split('&')
                .filter_map(|p| p.split_once('='))
                .find(|(k, v)| *k == name && !v.is_empty())
                .map(|(_, v)| decode(v))
        };
        match (method, path) {
            ("GET", "/history/series") => json!(self.history),
            ("GET", "/queue/details") => json!(self.queue),
            ("GET", "/episodefile" | "/moviefile") => self
                .library
                .values()
                .map(|(id, path)| json!({"id": id, "seasonNumber": 1, "path": path, "size": 500}))
                .collect(),
            ("GET", "/episode") => (1..=self.episodes)
                .map(|n| {
                    let file = self.library.get(&n).map_or(0, |(id, _)| *id);
                    json!({"id": 100 + n, "seasonNumber": 1, "episodeNumber": n,
                           "hasFile": file > 0, "episodeFileId": file})
                })
                .collect(),
            ("GET", "/manualimport") => {
                match (param("downloadId"), param("seriesId").or(param("movieId"))) {
                    (Some(id), _) if self.trips_over.as_ref() == Some(&id) => {
                        json!({"message": "Object reference not set to an instance of an object."})
                    }
                    (Some(id), _) => match self.followed.get(&id) {
                        Some(folder) => self.files_at(folder),
                        None => json!([]),
                    },
                    (None, Some(_)) => json!([]),
                    (None, None) => self.files_at(&param("folder").unwrap_or_default()),
                }
            }
            ("POST", "/command") => {
                if body["name"] == "ManualImport" {
                    for file in body["files"].as_array().unwrap() {
                        let ids = file["episodeIds"].as_array().cloned();
                        for id in ids.unwrap_or_else(|| vec![json!(100)]) {
                            let episode = (id.as_u64().unwrap() - 100) as u32;
                            if !self.failing.contains(&episode) {
                                let path = file["path"].as_str().unwrap().to_string();
                                self.import(&path, episode, file["downloadId"].as_str());
                            }
                        }
                        self.queue.retain(|d| d["downloadId"] != file["downloadId"]);
                    }
                }
                json!({"id": 7, "status": "queued"})
            }
            ("GET", "/command/7") if self.forgetful => Value::Null,
            ("GET", "/command/7") if self.slow > 0 => {
                self.slow -= 1;
                json!({"id": 7, "status": "started"})
            }
            ("GET", "/command/7") => json!({"id": 7, "status": "completed"}),
            _ => json!({}),
        }
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// A running fake; it stops when dropped.
pub struct Sonarr {
    pub state: Arc<Mutex<State>>,
    url: String,
    server: Option<thread::JoinHandle<()>>,
}

impl Sonarr {
    /// A show with one season of `episodes`, set up by `set_up`.
    pub fn with(episodes: u32, set_up: impl FnOnce(&mut State)) -> Self {
        let mut state = State {
            episodes,
            ..State::default()
        };
        set_up(&mut state);
        let state = Arc::new(Mutex::new(state));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let shared = state.clone();
        let server = thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                if !serve(stream, &shared) {
                    return;
                }
            }
        });
        Self {
            state,
            url,
            server: Some(server),
        }
    }

    pub fn client(&self) -> Client {
        Client::new(Kind::Sonarr, &self.url, "secret")
    }

    /// The same, asked as Radarr.
    pub fn radarr(&self) -> Client {
        Client::new(Kind::Radarr, &self.url, "secret")
    }

    /// Whether anything was deleted.
    pub fn deleted(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.asked.iter().any(|line| line.starts_with("DELETE"))
    }

    /// Whether an import was asked for.
    pub fn imported(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.asked.iter().any(|line| line == "POST /command")
    }
}

impl Drop for Sonarr {
    fn drop(&mut self) {
        if let Ok(mut stream) = TcpStream::connect(self.url.trim_start_matches("http://")) {
            let _ = stream.write_all(b"STOP / HTTP/1.1\r\n\r\n");
        }
        if let Some(server) = self.server.take() {
            let _ = server.join();
        }
    }
}

/// Answers one request; false when it's the one to stop at.
fn serve(mut stream: TcpStream, state: &Mutex<State>) -> bool {
    let (mut request, mut chunk) = (Vec::new(), [0u8; 4096]);
    let (head, body) = loop {
        let Ok(n @ 1..) = stream.read(&mut chunk) else {
            return true;
        };
        request.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&request);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, value)| value.trim().parse().unwrap());
        if body.len() >= length {
            break (head.to_string(), body.to_string());
        }
    };
    let mut line = head.split_whitespace();
    let (method, address) = (line.next().unwrap(), line.next().unwrap());
    if method == "STOP" {
        return false;
    }
    let address = address.trim_start_matches("/api/v3");
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    let (status, answer) = {
        let mut state = state.lock().unwrap();
        state.asked.push(format!("{method} {}", decode(address)));
        let body = serde_json::from_str(&body).unwrap_or_default();
        let answer = state.answer(method, path, query, &body);
        let status = if answer["message"].is_string() {
            "500 Internal Server Error"
        } else if answer.is_null() {
            "404 Not Found"
        } else {
            "200 OK"
        };
        (status, answer.to_string())
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    true
}
