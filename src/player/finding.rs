//! Finding subtitles on OpenSubtitles while a video plays: searching in a
//! language, downloading the one picked and loading it. What's downloaded
//! is for this playback only: its files are deleted when the player goes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use gpui::Context;

use super::panels::Panel;
use super::{Player, PlayerEvent};
use crate::opensubtitles::{self, Account, Client, Found, Known, Language, Video};
use crate::ui::menu;
use crate::video::{ExternalSubtitle, TrackKind};

/// What the player needs to find subtitles for its video.
pub struct SubtitleFinder {
    pub video: Video,
    /// The app key; None when Settings has none.
    pub api_key: Option<String>,
    /// The signed-in user, who gets more downloads a day; None downloads
    /// without an account.
    pub account: Option<Account>,
    /// Where downloaded subtitles are kept while the video plays.
    pub folder: PathBuf,
    /// The language searched first.
    pub language: &'static Language,
}

/// How a search in one language went.
#[derive(Debug, Clone)]
pub(super) enum Outcome {
    Searching { since: Instant },
    Found(Vec<Found>),
    Failed(String),
}

/// A line under the results: how a download went.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Note {
    pub(super) text: String,
    pub(super) problem: bool,
}

/// Which language's results the panel lists, and which it listed before,
/// since when: the old list fades out as the new one fades in.
#[derive(Debug, Clone, Copy)]
pub(super) struct ListShown {
    pub(super) key: Option<&'static str>,
    pub(super) before: Option<&'static str>,
    pub(super) at: Instant,
}

/// Subtitles searched for and downloaded during this playback.
pub(super) struct Finding {
    finder: Option<SubtitleFinder>,
    pub(super) language: &'static Language,
    /// The video's hash and ids, once worked out.
    known: Option<Known>,
    pub(super) outcomes: HashMap<&'static str, Outcome>,
    /// The file being downloaded.
    pub(super) downloading: Option<i64>,
    /// Files downloaded and loaded.
    pub(super) loaded: HashSet<i64>,
    pub(super) note: Option<Note>,
    /// The language menu, opened with the language searched.
    pub(super) menu: menu::Shown<&'static Language>,
    /// Downloaded files, deleted with the player.
    files: Vec<PathBuf>,
    /// What the panel listed when last drawn.
    list: RefCell<ListShown>,
}

impl Drop for Finding {
    fn drop(&mut self) {
        for file in &self.files {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Why nothing can be searched, if so.
fn cannot_search(finder: Option<&SubtitleFinder>) -> Option<&'static str> {
    match finder {
        None => Some("Subtitles can't be searched for this video."),
        Some(finder) if finder.api_key.is_none() => {
            Some("Add an OpenSubtitles API key in Settings → Playback to search for subtitles.")
        }
        Some(_) => None,
    }
}

/// What's said after a download: how many are left today.
fn downloaded_note(remaining: Option<i64>) -> String {
    match remaining {
        Some(1) => "Loaded. 1 OpenSubtitles download left today.".into(),
        Some(n) if n >= 0 => format!("Loaded. {n} OpenSubtitles downloads left today."),
        _ => "Loaded.".into(),
    }
}

/// A downloaded subtitle's track name: where it came from and its release.
fn track_title(found: &Found) -> String {
    let name: String = found.name().chars().take(60).collect();
    format!("OpenSubtitles · {name}")
}

impl Finding {
    pub(super) fn new(finder: Option<SubtitleFinder>) -> Self {
        let language = finder
            .as_ref()
            .map_or(&opensubtitles::LANGUAGES[0], |f| f.language);
        Self {
            finder,
            language,
            known: None,
            outcomes: HashMap::new(),
            downloading: None,
            loaded: HashSet::new(),
            note: None,
            menu: menu::Shown::default(),
            files: Vec::new(),
            list: RefCell::new(ListShown {
                key: None,
                before: None,
                at: Instant::now(),
            }),
        }
    }

    /// The panel lists `key`'s results now (None: no list): what it listed
    /// before and since when, for the change to dissolve.
    pub(super) fn list_shown(&self, key: Option<&'static str>) -> ListShown {
        let mut list = self.list.borrow_mut();
        if list.key != key {
            *list = ListShown {
                key,
                before: list.key,
                at: Instant::now(),
            };
        }
        *list
    }

    /// The results found in the language with `code`.
    pub(super) fn results(&self, code: &str) -> &[Found] {
        match self.outcomes.get(code) {
            Some(Outcome::Found(found)) => found,
            _ => &[],
        }
    }

    /// Why nothing can be searched, if so.
    pub(super) fn cannot_search(&self) -> Option<&'static str> {
        cannot_search(self.finder.as_ref())
    }

    /// How the search in the language picked went, if it was made.
    pub(super) fn outcome(&self) -> Option<&Outcome> {
        self.outcomes.get(self.language.code)
    }

    /// Opens the language menu, or closes it if it's open.
    pub(super) fn toggle_menu(&mut self) {
        if !self.menu.close() {
            self.menu.open(self.language);
        }
    }
}

/// Whether a subtitle file can be downloaded right now (nothing else is
/// downloading, and it has not already been downloaded and loaded).
fn can_download(downloading: Option<i64>, loaded: &HashSet<i64>, file_id: i64) -> bool {
    downloading.is_none() && !loaded.contains(&file_id)
}

impl Player {
    /// "Find subtitles…": the panel of OpenSubtitles' subtitles opens in
    /// the tracks panel's place, and the search starts.
    pub(super) fn open_finding(&mut self, cx: &mut Context<Self>) {
        if !self.panels.is_open(Panel::Subtitles) {
            self.panels.toggle(Panel::Subtitles);
        }
        self.search_subtitles(cx);
    }

    /// The search failed: it's made again.
    pub(super) fn retry_subtitle_search(&mut self, cx: &mut Context<Self>) {
        self.search_subtitles(cx);
    }

    /// Back to the tracks panel.
    pub(super) fn close_finding(&mut self) {
        self.finding.menu.close();
        self.toggle_panel(Panel::Tracks);
    }

    /// Searches in the language picked, unless that's been done.
    fn search_subtitles(&mut self, cx: &mut Context<Self>) {
        let language = self.finding.language;
        let failed = matches!(self.finding.outcome(), Some(Outcome::Failed(_)));
        if self.finding.outcome().is_some() && !failed {
            return;
        }
        let Some(finder) = &self.finding.finder else {
            return;
        };
        let Some(api_key) = finder.api_key.clone() else {
            return;
        };
        let video = finder.video.clone();
        let known = self.finding.known.clone();
        self.finding.outcomes.insert(
            language.code,
            Outcome::Searching {
                since: Instant::now(),
            },
        );
        cx.spawn(async move |this, cx| {
            let (known, found) = cx
                .background_executor()
                .spawn(async move {
                    let known = known.unwrap_or_else(|| video.look_up());
                    let found = Client::new(&api_key).search(&known.query(language.code));
                    (known, found)
                })
                .await;
            this.update(cx, |this, cx| {
                this.finding.known = Some(known);
                let outcome = match found {
                    Ok(found) => Outcome::Found(found),
                    Err(e) => {
                        eprintln!("[subtitles] searching: {e:#}");
                        Outcome::Failed(e.to_string())
                    }
                };
                this.finding.outcomes.insert(language.code, outcome);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Searches in another language, and remembers it for next time.
    pub(super) fn pick_finding_language(
        &mut self,
        language: &'static Language,
        cx: &mut Context<Self>,
    ) {
        self.finding.menu.close();
        if self.finding.language != language {
            self.finding.language = language;
            self.finding.note = None;
            cx.emit(PlayerEvent::SubtitleSearchLanguage(language.code));
        }
        self.search_subtitles(cx);
    }

    /// Downloads `found`, then loads it and turns it on.
    pub(super) fn load_found(&mut self, found: Found, cx: &mut Context<Self>) {
        if !can_download(
            self.finding.downloading,
            &self.finding.loaded,
            found.file_id,
        ) {
            return;
        }
        let Some(finder) = &self.finding.finder else {
            return;
        };
        let Some(api_key) = finder.api_key.clone() else {
            return;
        };
        let account = finder.account.clone();
        let folder = finder.folder.clone();
        self.finding.downloading = Some(found.file_id);
        self.finding.note = None;
        cx.spawn(async move |this, cx| {
            let fetched = cx
                .background_executor()
                .spawn({
                    let found = found.clone();
                    async move {
                        let file =
                            Client::new(&api_key).download(account.as_ref(), found.file_id)?;
                        std::fs::create_dir_all(&folder)?;
                        let path = opensubtitles::file_for(&folder, &found, &file.file_name);
                        std::fs::write(&path, &file.bytes)?;
                        anyhow::Ok((path, file.remaining))
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.finding.downloading = None;
                match fetched {
                    Ok((path, remaining)) => {
                        this.finding.files.push(path.clone());
                        this.finding.loaded.insert(found.file_id);
                        this.finding.note = Some(Note {
                            text: downloaded_note(remaining),
                            problem: false,
                        });
                        this.add_found_subtitle(&found, path, cx);
                    }
                    Err(e) => {
                        eprintln!("[subtitles] downloading: {e:#}");
                        this.finding.note = Some(Note {
                            text: e.to_string(),
                            problem: true,
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Adds a downloaded subtitle file to the video and turns it on, as if
    /// it had been picked in the tracks panel.
    fn add_found_subtitle(&mut self, found: &Found, path: PathBuf, cx: &mut Context<Self>) {
        let subtitle = ExternalSubtitle {
            url: path.to_string_lossy().into_owned(),
            title: Some(track_title(found)),
            lang: Some(found.language.clone()),
        };
        if let Err(e) = self.tracks.add_found(&self.video, subtitle) {
            eprintln!("[subtitles] {e:#}");
            self.finding.note = Some(Note {
                text: "The subtitles were downloaded but couldn't be loaded.".into(),
                problem: true,
            });
            return;
        }
        self.tracks.read(&self.video);
        let added = self.tracks.of(TrackKind::Subtitle).map(|t| t.id).max();
        self.select_subtitle(added, cx);
        self.toast(match opensubtitles::language(&found.language) {
            Some(language) => format!("Subtitles: {} from OpenSubtitles", language.name),
            None => "Subtitles from OpenSubtitles".to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_says_how_many_are_left() {
        assert_eq!(
            downloaded_note(Some(19)),
            "Loaded. 19 OpenSubtitles downloads left today."
        );
        assert_eq!(
            downloaded_note(Some(1)),
            "Loaded. 1 OpenSubtitles download left today."
        );
        assert_eq!(downloaded_note(None), "Loaded.");
    }

    #[test]
    fn without_a_key_the_panel_says_where_to_add_one() {
        assert!(cannot_search(None).is_some());
        let finder = SubtitleFinder {
            video: Video {
                title: "Movie".into(),
                year: None,
                episode: None,
                hash_from: opensubtitles::HashFrom::Nothing,
                ids_from: opensubtitles::IdsFrom::Nothing,
            },
            api_key: None,
            account: None,
            folder: PathBuf::from("subs"),
            language: &opensubtitles::LANGUAGES[0],
        };
        assert!(
            cannot_search(Some(&finder))
                .unwrap()
                .contains("Settings → Playback")
        );
        let finder = SubtitleFinder {
            api_key: Some("key".into()),
            ..finder
        };
        assert_eq!(cannot_search(Some(&finder)), None);
    }

    #[test]
    fn loaded_or_in_flight_subtitle_is_not_downloaded_again() {
        let loaded = HashSet::from([42]);
        assert!(can_download(None, &loaded, 7));
        assert!(!can_download(None, &loaded, 42));
        assert!(!can_download(Some(9), &loaded, 7));
    }
}
