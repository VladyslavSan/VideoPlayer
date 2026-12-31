use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::parse::Parsed;
use super::{
    ChosenTrack, Item, MIN_RESUME_SECONDS, Source, SubtitlePref, SubtitleTuning, TrackPrefs,
    WATCHED_FRACTION,
};
use crate::jellyfin::Server;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS roots (path TEXT PRIMARY KEY);
CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    root TEXT NOT NULL,
    title TEXT NOT NULL,
    year INTEGER,
    show TEXT,
    season INTEGER,
    episode INTEGER,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    added INTEGER NOT NULL,
    duration REAL,
    position REAL NOT NULL DEFAULT 0,
    watched INTEGER NOT NULL DEFAULT 0,
    last_played INTEGER,
    -- NULL: not generated yet; '': generation failed.
    thumb TEXT
);
CREATE INDEX IF NOT EXISTS items_root ON items(root);
CREATE TABLE IF NOT EXISTS servers (
    id INTEGER PRIMARY KEY,
    url TEXT NOT NULL,
    name TEXT NOT NULL,
    server_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    user_name TEXT NOT NULL,
    -- Always '' now: tokens live in the system credential store. Versions
    -- before that stored them here; they are moved out on startup.
    token TEXT NOT NULL,
    UNIQUE (server_id, user_id)
);
CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- Remembered track choices. scope: 'general' or 'show:<name>'.
-- audio, subtitle: NULL = no choice yet, '' = subtitles off, else a
-- language code ('und' for a track without one); audio_title and
-- subtitle_title (added later): the track's title.
CREATE TABLE IF NOT EXISTS track_prefs (scope TEXT PRIMARY KEY, audio TEXT, subtitle TEXT);
-- Subtitle delay (seconds) and size (1.0 = normal) set for a show or a
-- movie. scope: 'show:<name>' or 'item:<library key>'.
CREATE TABLE IF NOT EXISTS subtitle_tuning (
    scope TEXT PRIMARY KEY,
    delay REAL NOT NULL,
    scale REAL NOT NULL
);
";

/// A video file found on disk.
pub struct FileInfo {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: i64,
    pub parsed: Parsed,
}

#[derive(Debug)]
pub struct Db {
    conn: Connection,
}

pub fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        Self::init(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        conn.execute_batch(SCHEMA)?;
        let db = Self { conn };
        db.add_column("track_prefs", "subtitle_title TEXT")?;
        db.add_column("track_prefs", "audio_title TEXT")?;
        db.renew_thumbs()?;
        Ok(db)
    }

    /// Adds a column (`name TYPE`) to a table made by an older version;
    /// those versions still read the table, never knowing of it.
    fn add_column(&self, table: &str, column: &str) -> Result<()> {
        let name = column.split_whitespace().next().unwrap_or(column);
        let has = self
            .conn
            .prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?
            .exists([table, name])?;
        if !has {
            self.conn
                .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column}"))?;
        }
        Ok(())
    }

    /// Thumbnails made by an older way of making them are made again, once
    /// (in the background, like new ones). 2: Dolby Vision and HDR frames
    /// with the same colours as playback (profile 5 was green and purple).
    fn renew_thumbs(&self) -> Result<()> {
        const THUMBS_VERSION: u32 = 2;
        let made_by = self
            .setting("thumbs_version")?
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1);
        if made_by < THUMBS_VERSION {
            self.conn
                .execute("UPDATE items SET thumb = NULL WHERE thumb IS NOT NULL", [])?;
            self.set_setting("thumbs_version", &THUMBS_VERSION.to_string())?;
        }
        Ok(())
    }

    /// Runs `f` in one transaction, which makes bulk scans much faster.
    /// `BEGIN IMMEDIATE` acquires the write lock up front so WAL readers
    /// upgrading to writes wait on `busy_timeout` instead of failing fast.
    pub fn transaction<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(self) {
            Ok(value) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn roots(&self) -> Result<Vec<PathBuf>> {
        let mut stmt = self.conn.prepare("SELECT path FROM roots ORDER BY path")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows
            .map(|r| r.map(PathBuf::from))
            .collect::<Result<_, _>>()?)
    }

    /// Returns true if the folder was not already in the library.
    pub fn add_root(&self, root: &Path) -> Result<bool> {
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO roots (path) VALUES (?1)",
            [path_key(root)],
        )?;
        Ok(n > 0)
    }

    /// Takes a folder out of the library, with its videos and their
    /// progress; the files themselves stay where they are.
    pub fn remove_root(&self, root: &Path) -> Result<()> {
        self.transaction(|db| {
            db.conn
                .execute("DELETE FROM items WHERE root = ?1", [path_key(root)])?;
            db.conn
                .execute("DELETE FROM roots WHERE path = ?1", [path_key(root)])?;
            Ok(())
        })
    }

    /// Inserts a file, or refreshes its metadata while keeping watch progress.
    /// A changed size or mtime means a new file, so its thumbnail is redone.
    pub fn upsert_file(&self, root: &Path, file: &FileInfo) -> Result<()> {
        let (title, year, show, season, episode) = match &file.parsed {
            Parsed::Movie { title, year } => (title.clone(), *year, None, None, None),
            Parsed::Episode {
                show,
                season,
                episode,
                title,
            } => (
                title
                    .clone()
                    .unwrap_or_else(|| format!("Episode {episode}")),
                None,
                Some(show.clone()),
                Some(*season),
                Some(*episode),
            ),
        };
        self.conn.execute(
            "INSERT INTO items (path, root, title, year, show, season, episode, size, mtime, added)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(path) DO UPDATE SET
                root = excluded.root, title = excluded.title, year = excluded.year,
                show = excluded.show, season = excluded.season, episode = excluded.episode,
                thumb = CASE WHEN items.size != excluded.size OR items.mtime != excluded.mtime
                             THEN NULL ELSE items.thumb END,
                size = excluded.size, mtime = excluded.mtime",
            params![
                path_key(&file.path),
                path_key(root),
                title,
                year,
                show,
                season,
                episode,
                file.size as i64,
                file.mtime,
                now(),
            ],
        )?;
        Ok(())
    }

    /// Deletes items under `root` whose paths were not seen in the latest scan.
    pub fn remove_missing(&self, root: &Path, present: &HashSet<String>) -> Result<usize> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM items WHERE root = ?1")?;
        let stale: Vec<i64> = stmt
            .query_map([path_key(root)], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .filter_map(Result::ok)
            .filter(|(_, path)| !present.contains(path))
            .map(|(id, _)| id)
            .collect();
        for id in &stale {
            self.conn.execute("DELETE FROM items WHERE id = ?1", [id])?;
        }
        Ok(stale.len())
    }

    pub fn items(&self) -> Result<Vec<Item>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, path, title, year, show, season, episode, duration, position,
                    watched, last_played, thumb, added
             FROM items
             ORDER BY show COLLATE NOCASE, season, episode, title COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], item_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    #[cfg(test)]
    pub fn item(&self, id: i64) -> Result<Option<Item>> {
        Ok(self.items()?.into_iter().find(|i| i.local_id() == Some(id)))
    }

    /// Records where playback stopped. Near the end, the item is marked
    /// watched and its position is reset so it starts over next time.
    pub fn save_progress(&self, id: i64, position: f64, duration: f64) -> Result<()> {
        let finished = duration > 0.0 && position >= duration * WATCHED_FRACTION;
        let position = if finished || position < MIN_RESUME_SECONDS {
            0.0
        } else {
            position
        };
        self.conn.execute(
            "UPDATE items SET position = ?2, duration = ?3, last_played = ?4,
                    watched = CASE WHEN ?5 THEN 1 ELSE watched END
             WHERE id = ?1",
            params![id, position, duration, now(), finished],
        )?;
        Ok(())
    }

    /// `None` records a failed attempt so it isn't retried on every launch.
    /// Marks a file watched or not; either way it starts from the beginning.
    #[cfg(test)]
    pub fn set_watched(&self, id: i64, watched: bool) -> Result<()> {
        self.set_watched_many(&[id], watched)
    }

    /// Marks several local files watched or not in a single transaction.
    pub fn set_watched_many(&self, ids: &[i64], watched: bool) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let at = watched.then(now);
        for &id in ids {
            tx.execute(
                "UPDATE items SET watched = ?2, position = 0, last_played = ?3 WHERE id = ?1",
                params![id, watched, at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_thumb(&self, id: i64, thumb: Option<&Path>) -> Result<()> {
        let value = thumb.map(path_key).unwrap_or_default();
        self.conn.execute(
            "UPDATE items SET thumb = ?2 WHERE id = ?1",
            params![id, value],
        )?;
        Ok(())
    }

    pub fn pending_thumbs(&self) -> Result<Vec<(i64, PathBuf)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM items WHERE thumb IS NULL ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, PathBuf::from(r.get::<_, String>(1)?)))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

impl Db {
    pub fn servers(&self) -> Result<Vec<Server>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, url, name, server_id, user_id, user_name, token FROM servers ORDER BY name",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Server {
                id: r.get(0)?,
                url: r.get(1)?,
                name: r.get(2)?,
                server_id: r.get(3)?,
                user_id: r.get(4)?,
                user_name: r.get(5)?,
                token: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Saves a sign-in, keyed by server and user. The token is not stored;
    /// callers put it in the credential store.
    pub fn save_server(&self, server: &Server) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO servers (url, name, server_id, user_id, user_name, token)
             VALUES (?1, ?2, ?3, ?4, ?5, '')
             ON CONFLICT(server_id, user_id) DO UPDATE SET
                url = excluded.url, name = excluded.name,
                user_name = excluded.user_name, token = ''",
            params![
                server.url,
                server.name,
                server.server_id,
                server.user_id,
                server.user_name,
            ],
        )?;
        Ok(self.conn.query_row(
            "SELECT id FROM servers WHERE server_id = ?1 AND user_id = ?2",
            params![server.server_id, server.user_id],
            |r| r.get(0),
        )?)
    }

    pub fn remove_server(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM servers WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Wipes a token left by an older version, once it has been moved out.
    pub fn clear_token(&self, id: i64) -> Result<()> {
        self.conn
            .execute("UPDATE servers SET token = '' WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn track_prefs(&self, scope: &str) -> Result<TrackPrefs> {
        type Text = Option<String>;
        let row: Option<(Text, Text, Text, Text)> = self
            .conn
            .query_row(
                "SELECT audio, audio_title, subtitle, subtitle_title
                 FROM track_prefs WHERE scope = ?1",
                [scope],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (audio, audio_title, subtitle, subtitle_title) = row.unwrap_or_default();
        // A track as saved: its language code ('und' for none) and title.
        let chosen = |lang: String, title| ChosenTrack {
            lang: (lang != "und").then_some(lang),
            title,
        };
        Ok(TrackPrefs {
            audio: audio.map(|lang| chosen(lang, audio_title)),
            subtitle: subtitle.map(|lang| match lang.as_str() {
                "" => SubtitlePref::Off,
                _ => SubtitlePref::Track(chosen(lang, subtitle_title)),
            }),
        })
    }

    pub fn save_audio_pref(&self, scope: &str, track: &ChosenTrack) -> Result<()> {
        let lang = track.lang.as_deref().unwrap_or("und");
        self.conn.execute(
            "INSERT INTO track_prefs (scope, audio, audio_title) VALUES (?1, ?2, ?3)
             ON CONFLICT(scope) DO UPDATE SET
                 audio = excluded.audio, audio_title = excluded.audio_title",
            params![scope, lang, track.title],
        )?;
        Ok(())
    }

    pub fn save_subtitle_pref(&self, scope: &str, pref: &SubtitlePref) -> Result<()> {
        let (lang, title) = match pref {
            SubtitlePref::Off => ("", None),
            SubtitlePref::Track(track) => (
                track.lang.as_deref().unwrap_or("und"),
                track.title.as_deref(),
            ),
        };
        self.conn.execute(
            "INSERT INTO track_prefs (scope, subtitle, subtitle_title) VALUES (?1, ?2, ?3)
             ON CONFLICT(scope) DO UPDATE SET
                 subtitle = excluded.subtitle, subtitle_title = excluded.subtitle_title",
            params![scope, lang, title],
        )?;
        Ok(())
    }

    /// The subtitle delay and size saved for `scope`, or the defaults.
    pub fn subtitle_tuning(&self, scope: &str) -> Result<SubtitleTuning> {
        Ok(self
            .conn
            .query_row(
                "SELECT delay, scale FROM subtitle_tuning WHERE scope = ?1",
                [scope],
                |r| {
                    Ok(SubtitleTuning {
                        delay: r.get(0)?,
                        scale: r.get(1)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Saves `tuning` for `scope`; the defaults just forget it.
    pub fn save_subtitle_tuning(&self, scope: &str, tuning: SubtitleTuning) -> Result<()> {
        if tuning.is_default() {
            self.conn
                .execute("DELETE FROM subtitle_tuning WHERE scope = ?1", [scope])?;
        } else {
            self.conn.execute(
                "INSERT INTO subtitle_tuning (scope, delay, scale) VALUES (?1, ?2, ?3)
                 ON CONFLICT(scope) DO UPDATE SET delay = excluded.delay, scale = excluded.scale",
                params![scope, tuning.delay, tuning.scale],
            )?;
        }
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    /// A random id for this installation, created on first use. Jellyfin
    /// uses it to tell this player's sessions apart from other devices.
    pub fn device_id(&self) -> Result<String> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'device_id'",
                [],
                |r| r.get(0),
            )
            .ok();
        if let Some(id) = existing {
            return Ok(id);
        }
        use std::hash::{BuildHasher, RandomState};
        let id = format!(
            "{:016x}{:016x}",
            RandomState::new().hash_one(now()),
            RandomState::new().hash_one(std::process::id())
        );
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES ('device_id', ?1)",
            [&id],
        )?;
        Ok(id)
    }
}

fn item_from_row(r: &Row) -> rusqlite::Result<Item> {
    let thumb: Option<String> = r.get(11)?;
    Ok(Item {
        library: None,
        source: Source::Local {
            id: r.get(0)?,
            path: PathBuf::from(r.get::<_, String>(1)?),
        },
        title: r.get(2)?,
        year: r.get(3)?,
        show: r.get(4)?,
        season: r.get(5)?,
        episode: r.get(6)?,
        duration: r.get(7)?,
        position: r.get(8)?,
        watched: r.get(9)?,
        last_played: r.get(10)?,
        thumb: thumb.filter(|t| !t.is_empty()).map(PathBuf::from),
        added: r.get(12)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, mtime: i64) -> FileInfo {
        let path = PathBuf::from(path);
        FileInfo {
            parsed: super::super::parse::parse_path(&path),
            path,
            size,
            mtime,
        }
    }

    #[test]
    fn upsert_keeps_progress_and_resets_thumb_on_change() -> Result<()> {
        let db = Db::open_in_memory()?;
        let root = Path::new("D:/Movies");
        db.upsert_file(root, &file("D:/Movies/Heat (1995).mkv", 100, 1))?;
        let id = db.items()?[0].local_id().unwrap();
        db.save_progress(id, 600.0, 6000.0)?;
        db.set_thumb(id, Some(Path::new("C:/thumbs/1.jpg")))?;

        // Rescan with the same file: progress and thumbnail survive.
        db.upsert_file(root, &file("D:/Movies/Heat (1995).mkv", 100, 1))?;
        let item = db.item(id)?.unwrap();
        assert_eq!(item.title, "Heat");
        assert_eq!(item.year, Some(1995));
        assert_eq!(item.position, 600.0);
        assert!(item.thumb.is_some());

        // File replaced on disk: thumbnail is regenerated, progress kept.
        db.upsert_file(root, &file("D:/Movies/Heat (1995).mkv", 200, 2))?;
        let item = db.item(id)?.unwrap();
        assert_eq!(item.position, 600.0);
        let Source::Local { path, .. } = item.source else {
            unreachable!()
        };
        assert_eq!(db.pending_thumbs()?, vec![(id, path)]);
        Ok(())
    }

    #[test]
    fn progress_rules() -> Result<()> {
        let db = Db::open_in_memory()?;
        db.upsert_file(Path::new("D:"), &file("D:/a.mkv", 1, 1))?;
        let id = db.items()?[0].local_id().unwrap();

        db.save_progress(id, 5.0, 1000.0)?;
        let item = db.item(id)?.unwrap();
        assert_eq!((item.position, item.watched), (0.0, false));
        assert_eq!(item.progress(), None);

        db.save_progress(id, 500.0, 1000.0)?;
        let item = db.item(id)?.unwrap();
        assert_eq!(item.progress(), Some(0.5));
        assert!(item.last_played.is_some());

        db.save_progress(id, 950.0, 1000.0)?;
        let item = db.item(id)?.unwrap();
        assert_eq!((item.position, item.watched), (0.0, true));
        Ok(())
    }

    #[test]
    fn remove_missing_only_touches_its_root() -> Result<()> {
        let db = Db::open_in_memory()?;
        let a = Path::new("D:/A");
        let b = Path::new("D:/B");
        db.upsert_file(a, &file("D:/A/one.mkv", 1, 1))?;
        db.upsert_file(a, &file("D:/A/two.mkv", 1, 1))?;
        db.upsert_file(b, &file("D:/B/three.mkv", 1, 1))?;

        let present = HashSet::from(["D:/A/one.mkv".to_string()]);
        assert_eq!(db.remove_missing(a, &present)?, 1);
        let titles: Vec<_> = db.items()?.into_iter().map(|i| i.title).collect();
        assert_eq!(titles, ["one", "three"]);
        Ok(())
    }

    #[test]
    fn failed_thumb_is_not_retried() -> Result<()> {
        let db = Db::open_in_memory()?;
        db.upsert_file(Path::new("D:"), &file("D:/a.mkv", 1, 1))?;
        let id = db.items()?[0].local_id().unwrap();
        db.set_thumb(id, None)?;
        assert!(db.pending_thumbs()?.is_empty());
        assert_eq!(db.item(id)?.unwrap().thumb, None);
        Ok(())
    }

    #[test]
    fn servers_upsert_by_user() -> Result<()> {
        let db = Db::open_in_memory()?;
        let mut server = Server {
            id: 0,
            url: "http://nas:8096".into(),
            name: "Home".into(),
            server_id: "s1".into(),
            user_id: "u1".into(),
            user_name: "me".into(),
            token: "secret".into(),
        };
        let id = db.save_server(&server)?;
        server.url = "https://nas.example".into();
        assert_eq!(db.save_server(&server)?, id);
        let saved = db.servers()?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, id);
        assert_eq!(saved[0].url, "https://nas.example");
        // Tokens never reach the database.
        assert_eq!(saved[0].token, "");
        db.remove_server(id)?;
        assert!(db.servers()?.is_empty());
        Ok(())
    }

    #[test]
    fn legacy_token_is_cleared() -> Result<()> {
        let db = Db::open_in_memory()?;
        db.conn.execute(
            "INSERT INTO servers (url, name, server_id, user_id, user_name, token)
             VALUES ('http://nas:8096', 'Home', 's1', 'u1', 'me', 'old-token')",
            [],
        )?;
        let saved = db.servers()?;
        assert_eq!(saved[0].token, "old-token");
        db.clear_token(saved[0].id)?;
        assert_eq!(db.servers()?[0].token, "");
        Ok(())
    }

    #[test]
    fn track_prefs_round_trip() -> Result<()> {
        let db = Db::open_in_memory()?;
        assert_eq!(db.track_prefs("show:X")?, TrackPrefs::default());
        db.save_audio_pref("show:X", &ChosenTrack::language("ukr"))?;
        db.save_subtitle_pref("show:X", &SubtitlePref::Off)?;
        assert_eq!(
            db.track_prefs("show:X")?,
            TrackPrefs {
                audio: Some(ChosenTrack::language("ukr")),
                subtitle: Some(SubtitlePref::Off)
            }
        );
        db.save_subtitle_pref("show:X", &SubtitlePref::language("eng"))?;
        let prefs = db.track_prefs("show:X")?;
        assert_eq!(prefs.audio, Some(ChosenTrack::language("ukr")));
        assert_eq!(prefs.subtitle, Some(SubtitlePref::language("eng")));
        // Show choices win; gaps come from the general ones.
        db.save_audio_pref("general", &ChosenTrack::language("eng"))?;
        db.save_subtitle_pref("general", &SubtitlePref::Off)?;
        let merged = TrackPrefs {
            audio: None,
            ..prefs
        }
        .or(db.track_prefs("general")?);
        assert_eq!(merged.audio, Some(ChosenTrack::language("eng")));
        assert_eq!(merged.subtitle, Some(SubtitlePref::language("eng")));
        Ok(())
    }

    #[test]
    fn a_subtitle_track_is_remembered_by_its_title_too() -> Result<()> {
        let db = Db::open_in_memory()?;
        let dubtitle = SubtitlePref::Track(ChosenTrack {
            lang: Some("eng".into()),
            title: Some("Dubtitle".into()),
        });
        db.save_subtitle_pref("show:X", &dubtitle)?;
        assert_eq!(db.track_prefs("show:X")?.subtitle, Some(dubtitle));
        let nameless = SubtitlePref::Track(ChosenTrack {
            lang: None,
            title: Some("Signs".into()),
        });
        db.save_subtitle_pref("show:X", &nameless)?;
        assert_eq!(db.track_prefs("show:X")?.subtitle, Some(nameless));
        // Turning them off forgets the title too.
        db.save_subtitle_pref("show:X", &SubtitlePref::Off)?;
        assert_eq!(db.track_prefs("show:X")?.subtitle, Some(SubtitlePref::Off));
        Ok(())
    }

    #[test]
    fn an_audio_track_is_remembered_by_its_title_too() -> Result<()> {
        let db = Db::open_in_memory()?;
        let dub = ChosenTrack {
            lang: Some("ukr".into()),
            title: Some("Amanogawa".into()),
        };
        db.save_audio_pref("show:X", &dub)?;
        db.save_subtitle_pref("show:X", &SubtitlePref::Off)?;
        let prefs = db.track_prefs("show:X")?;
        assert_eq!(prefs.audio, Some(dub));
        assert_eq!(prefs.subtitle, Some(SubtitlePref::Off));
        let nameless = ChosenTrack {
            lang: None,
            title: Some("Commentary".into()),
        };
        db.save_audio_pref("show:X", &nameless)?;
        assert_eq!(db.track_prefs("show:X")?.audio, Some(nameless));
        Ok(())
    }

    #[test]
    fn a_track_prefs_table_from_before_titles_gets_the_column() -> Result<()> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE track_prefs (scope TEXT PRIMARY KEY, audio TEXT, subtitle TEXT);
             INSERT INTO track_prefs VALUES ('show:X', 'jpn', 'eng');",
        )?;
        let db = Db::init(conn)?;
        let prefs = db.track_prefs("show:X")?;
        assert_eq!(prefs.audio, Some(ChosenTrack::language("jpn")));
        assert_eq!(prefs.subtitle, Some(SubtitlePref::language("eng")));
        // Opening it again leaves it be.
        db.add_column("track_prefs", "subtitle_title TEXT")?;
        Ok(())
    }

    #[test]
    fn subtitle_tuning_round_trip() -> Result<()> {
        let db = Db::open_in_memory()?;
        assert!(db.subtitle_tuning("show:X")?.is_default());
        let tuned = SubtitleTuning {
            delay: -0.4,
            scale: 1.3,
        };
        db.save_subtitle_tuning("show:X", tuned)?;
        assert_eq!(db.subtitle_tuning("show:X")?, tuned);
        // Per show: others keep the defaults.
        assert!(db.subtitle_tuning("show:Y")?.is_default());
        db.save_subtitle_tuning(
            "show:X",
            SubtitleTuning {
                delay: 0.2,
                ..tuned
            },
        )?;
        assert_eq!(db.subtitle_tuning("show:X")?.delay, 0.2);
        // Back to the defaults: nothing left to remember.
        db.save_subtitle_tuning("show:X", SubtitleTuning::default())?;
        let rows: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM subtitle_tuning", [], |r| r.get(0))?;
        assert_eq!(rows, 0);
        Ok(())
    }

    #[test]
    fn marking_watched() -> Result<()> {
        let db = Db::open_in_memory()?;
        let root = Path::new("D:/Movies");
        db.upsert_file(root, &file("D:/Movies/Film (2001).mkv", 1, 1))?;
        let id = db.items()?[0].local_id().unwrap();
        db.save_progress(id, 300.0, 1000.0)?;
        db.set_watched(id, true)?;
        let item = db.item(id)?.unwrap();
        assert!(item.watched && item.position == 0.0 && item.last_played.is_some());
        db.set_watched(id, false)?;
        assert!(!db.item(id)?.unwrap().watched);
        Ok(())
    }

    #[test]
    fn old_thumbnails_are_made_again_once() -> Result<()> {
        let db = Db::open_in_memory()?;
        db.conn.execute(
            "INSERT INTO items (path, root, title, size, mtime, added) VALUES ('C:/a.mkv', 'C:/', 'a', 1, 0, 0)",
            [],
        )?;
        let id = db.conn.last_insert_rowid();
        db.set_thumb(id, Some(Path::new("C:/thumbs/1.jpg")))?;
        db.set_setting("thumbs_version", "1")?;
        db.renew_thumbs()?;
        assert_eq!(db.pending_thumbs()?.len(), 1);
        db.set_thumb(id, Some(Path::new("C:/thumbs/1.jpg")))?;
        db.renew_thumbs()?;
        assert!(db.pending_thumbs()?.is_empty());
        Ok(())
    }

    #[test]
    fn settings_round_trip() -> Result<()> {
        let db = Db::open_in_memory()?;
        assert_eq!(db.setting("volume")?, None);
        db.set_setting("volume", "80")?;
        db.set_setting("volume", "65")?;
        assert_eq!(db.setting("volume")?.as_deref(), Some("65"));
        Ok(())
    }

    #[test]
    fn device_id_is_stable() -> Result<()> {
        let db = Db::open_in_memory()?;
        let id = db.device_id()?;
        assert_eq!(id.len(), 32);
        assert_eq!(db.device_id()?, id);
        Ok(())
    }

    #[test]
    fn roots_are_unique() -> Result<()> {
        let db = Db::open_in_memory()?;
        assert!(db.add_root(Path::new("D:/Movies"))?);
        assert!(!db.add_root(Path::new("D:/Movies"))?);
        assert_eq!(db.roots()?, vec![PathBuf::from("D:/Movies")]);
        Ok(())
    }

    #[test]
    fn removing_a_root_removes_its_items_only() -> Result<()> {
        let db = Db::open_in_memory()?;
        db.add_root(Path::new("D:/Movies"))?;
        db.add_root(Path::new("E:/Shows"))?;
        db.upsert_file(
            Path::new("D:/Movies"),
            &file("D:/Movies/Heat (1995).mkv", 1, 1),
        )?;
        db.upsert_file(
            Path::new("E:/Shows"),
            &file("E:/Shows/Lost S01E01.mkv", 1, 1),
        )?;
        db.remove_root(Path::new("D:/Movies"))?;
        assert_eq!(db.roots()?, vec![PathBuf::from("E:/Shows")]);
        let items = db.items()?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].show.as_deref(), Some("Lost"));
        Ok(())
    }

    #[test]
    fn concurrent_transactions_wait_instead_of_busy_failing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("library.db");
        let db1 = Db::open(&path)?;
        let db2 = Db::open(&path)?;
        db1.add_root(Path::new("D:/Movies"))?;

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let path2 = path.clone();
        let writer = std::thread::spawn(move || -> Result<()> {
            let db = Db::open(&path2)?;
            db.transaction(|db| {
                let _ = db.roots()?;
                entered_tx.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(150));
                db.set_setting("k1", "v1")
            })
        });

        entered_rx.recv().unwrap();
        // With BEGIN DEFERRED, reading before writing here would fail with SQLITE_BUSY.
        db2.transaction(|db| {
            let _ = db.roots()?;
            db.set_setting("k2", "v2")
        })?;
        writer.join().unwrap()?;
        assert_eq!(db1.setting("k1")?.as_deref(), Some("v1"));
        assert_eq!(db1.setting("k2")?.as_deref(), Some("v2"));
        Ok(())
    }
}
