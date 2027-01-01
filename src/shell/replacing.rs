//! Replacing what's downloaded with a release picked by hand, followed
//! until it's done: the old file stays while the new release downloads,
//! and goes once the new one has finished (`arr::replace` says how). Asked
//! about every minute while the app is open, and told of by notification
//! when it's done or can't go on. Saved, so a replacement carries on after
//! a restart.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{AnyElement, Context, Entity, EventEmitter, div, prelude::*};

use super::MUTED;
use super::page_motion::Motion;
use super::preferences::Preferences;
use super::releases::note;
use crate::arr::connections::{Connections, Id};
use crate::arr::{
    AutoImportOutcome, Client, Download, DownloadState, ReplaceStep, Replacement, Target,
};
use crate::library::Db;
use crate::motion::APPEAR;
use crate::notify::{self, Notice};

/// How long how a replacement ended stays on its page.
const ENDED_SHOWN: Duration = Duration::from_secs(60);
/// How long after starting the replacements are first asked about.
const FIRST_CHECK: Duration = Duration::from_secs(20);
/// How often they're asked about after that.
const CHECK_EVERY: Duration = Duration::from_secs(60);

/// A replacement, by its server and what it replaces.
type Key = (i64, Target);

fn key_of(replacement: &Replacement) -> Key {
    (replacement.server, replacement.target)
}

/// Where a replacement's download is, as last seen.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Progress {
    /// Not in the queue yet.
    Waiting,
    /// How far along, when known (0..1).
    Downloading(Option<f32>),
    /// The old files are gone; the new ones are being imported.
    Importing,
}

/// A replacement's notification was clicked: show what it replaced.
pub(super) struct Opened {
    pub server: i64,
    pub target: Target,
}

/// A replacement that just ended: how, for a while, then fading out.
#[derive(Clone)]
struct Ended {
    text: String,
    /// Fading out since then.
    fading: Option<Instant>,
}

/// The replacements under way.
pub(super) struct Replacements {
    connections: Entity<Connections>,
    /// Where they're saved.
    db: Rc<Db>,
    list: Vec<Replacement>,
    progress: HashMap<Key, Progress>,
    /// Ones just ended, while their note fades out.
    ended: HashMap<Key, Ended>,
    /// The ones being asked about.
    checking: HashSet<Key>,
    /// Where a click on a notification goes.
    clicks: Option<UnboundedSender<Key>>,
}

impl EventEmitter<Opened> for Replacements {}

impl Replacements {
    pub(super) fn new(connections: Entity<Connections>, db: Rc<Db>) -> Self {
        let list = Preferences::of(&db).replacements();
        Self {
            connections,
            db,
            list,
            progress: HashMap::new(),
            ended: HashMap::new(),
            checking: HashSet::new(),
            clicks: None,
        }
    }

    /// Starts following the replacements: soon, then every minute.
    pub(super) fn keep_checking(&mut self, cx: &mut Context<Self>) {
        let (clicks, mut clicked) = unbounded::<Key>();
        self.clicks = Some(clicks);
        cx.spawn(async move |this, cx| {
            while let Some((server, target)) = clicked.next().await {
                let opened = Opened { server, target };
                if this.update(cx, |_, cx| cx.emit(opened)).is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_CHECK).await;
            while this.update(cx, |this, cx| this.check_all(cx)).is_ok() {
                cx.background_executor().timer(CHECK_EVERY).await;
            }
        })
        .detach();
    }

    /// Follows a release sent to replace what's downloaded. One sent for
    /// the same thing before is replaced by it, the files it replaces kept.
    pub(super) fn start(&mut self, mut replacement: Replacement, cx: &mut Context<Self>) {
        let key = key_of(&replacement);
        if let Some(earlier) = self.list.iter().position(|r| key_of(r) == key) {
            let earlier = self.list.remove(earlier);
            for id in earlier.old_files {
                if !replacement.old_files.contains(&id) {
                    replacement.old_files.push(id);
                }
            }
        }
        eprintln!(
            "[replacing] {}: {} replaces {} file(s) once it's downloaded",
            replacement.title,
            replacement.release,
            replacement.old_files.len()
        );
        self.ended.remove(&key);
        self.progress.insert(key, Progress::Waiting);
        self.list.push(replacement.clone());
        self.save();
        cx.notify();
        self.check(replacement, cx);
    }

    fn save(&self) {
        Preferences::of(&self.db).set_replacements(&self.list);
    }

    fn client(&self, server: i64, target: Target, cx: &Context<Self>) -> Option<Client> {
        let id = Id {
            server,
            kind: target.kind(),
        };
        self.connections.read(cx).apps().client(id)
    }

    fn check_all(&mut self, cx: &mut Context<Self>) {
        for replacement in self.list.clone() {
            self.check(replacement, cx);
        }
    }

    /// Asks where the replacement is, and takes the next step.
    fn check(&mut self, replacement: Replacement, cx: &mut Context<Self>) {
        let key = key_of(&replacement);
        let Some(client) = self.client(key.0, key.1, cx) else {
            return;
        };
        if !self.checking.insert(key) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { advance(&client, &replacement) })
                .await;
            this.update(cx, |this, cx| {
                this.checking.remove(&key);
                match result {
                    Ok((step, downloads, manual_import_tried)) => {
                        this.took(key, step, &downloads, manual_import_tried, cx)
                    }
                    Err(e) => eprintln!("[replacing] {}: {e:#}", key.1.kind().name()),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Takes in the step taken.
    fn took(
        &mut self,
        key: Key,
        step: ReplaceStep,
        downloads: &[Download],
        manual_import_tried: bool,
        cx: &mut Context<Self>,
    ) {
        let now = crate::library::now();
        // Stopped meanwhile (replaced by another): nothing to do.
        let Some(index) = self.list.iter().position(|r| key_of(r) == key) else {
            return;
        };
        let replacement = &mut self.list[index];
        if !downloads.is_empty() {
            replacement.seen = true;
        }
        if manual_import_tried {
            replacement.manual_import_attempted = true;
        }
        let app = key.1.kind().name();
        let ended = match step {
            ReplaceStep::Wait => {
                let progress = match (replacement.swapped, downloads.first()) {
                    (Some(_), _) => Progress::Importing,
                    (None, Some(download)) => Progress::Downloading(download.progress()),
                    (None, None) => Progress::Waiting,
                };
                self.progress.insert(key, progress);
                None
            }
            ReplaceStep::Swap(old) => {
                eprintln!(
                    "[replacing] {}: deleted {} old file(s)",
                    replacement.title,
                    old.len()
                );
                replacement.swapped = Some(now);
                self.progress.insert(key, Progress::Importing);
                None
            }
            ReplaceStep::Done => Some("Replaced with the release you picked.".to_string()),
            ReplaceStep::Lost => Some(
                "The release you picked didn't download, so you still have the one you had."
                    .to_string(),
            ),
            ReplaceStep::Stuck(why) => Some(format!("{why} Finish it in {app}'s Activity.")),
        };
        if let Some(body) = ended {
            let replacement = self.list.remove(index);
            eprintln!("[replacing] {}: {body}", replacement.title);
            let notice = Notice {
                title: replacement.title.clone(),
                body: body.clone(),
            };
            self.tell(&notice, key);
            self.progress.remove(&key);
            let ended = Ended {
                text: body,
                fading: None,
            };
            self.ended.insert(key, ended);
            self.forget_once_read(key, cx);
        }
        self.save();
        cx.notify();
    }

    /// Lets an ended replacement's note stay a while, then fade out,
    /// unless another replacement started meanwhile.
    fn forget_once_read(&mut self, key: Key, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ENDED_SHOWN).await;
            this.update(cx, |this, cx| {
                if let Some(ended) = this.ended.get_mut(&key) {
                    ended.fading = Some(Instant::now());
                    cx.notify();
                }
            })
            .ok();
            cx.background_executor().timer(APPEAR.time()).await;
            this.update(cx, |this, cx| {
                if this.ended.remove(&key).is_some() {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Shows a notification; a click on it opens what was replaced.
    fn tell(&self, notice: &Notice, key: Key) {
        let clicks = self.clicks.clone();
        notify::show(notice, move || {
            if let Some(clicks) = &clicks {
                clicks.unbounded_send(key).ok();
            }
        });
    }

    /// The note under what's being replaced: where it's at, and how it
    /// ended for a while after. It fades in, changes in place, and fades
    /// out.
    pub(super) fn note(&self, server: i64, target: Target, motion: &Motion) -> Option<AnyElement> {
        let key = (server, target);
        let (text, fading) = match self.list.iter().find(|r| key_of(r) == key) {
            Some(replacement) => {
                let app = target.kind().name();
                let progress = self.progress.get(&key).copied();
                let text = status(progress.unwrap_or(Progress::Waiting), replacement.seen, app);
                (text, None)
            }
            None => {
                let ended = self.ended.get(&key)?;
                (ended.text.clone(), ended.fading)
            }
        };
        // The same note throughout: its words crossfade as they change.
        let id = format!("replacing-{server}-{target:?}");
        let text = motion.changing_text(format!("{id}-text"), text, |text| {
            note(text.to_string(), MUTED)
        });
        let shown = motion.arriving(id, div().child(text));
        Some(motion.fading_out(fading, div().child(shown)))
    }
}

/// What the note says while it goes on.
fn status(progress: Progress, seen: bool, app: &str) -> String {
    let doing = match progress {
        Progress::Waiting if seen => format!("{app} is on it"),
        Progress::Waiting => format!("waiting for {app} to start the download"),
        Progress::Downloading(Some(done)) => format!("downloading · {:.0}%", done * 100.0),
        Progress::Downloading(None) => "downloading".to_string(),
        Progress::Importing => {
            return format!("Replacing: downloaded; {app} is putting it in place of yours.");
        }
    };
    format!("Replacing with the release you picked: {doing}. Yours stays until it's downloaded.")
}

/// Asks where the replacement is and, once its download has finished but
/// was refused as no better, deletes the old files and has it imported.
/// For blocked Sonarr season downloads, also tries one automated
/// `ManualImport` when filenames can be mapped 1-to-1 unambiguously.
fn advance(
    client: &Client,
    replacement: &Replacement,
) -> anyhow::Result<(ReplaceStep, Vec<Download>, bool)> {
    let downloads = client.downloads_of(replacement.target)?;
    let files = client.files(replacement.target)?;
    let now = crate::library::now();
    let mut step = crate::arr::replace_step(replacement, &downloads, &files, now);
    let matching: Vec<Download> = replacement
        .matching(&downloads)
        .into_iter()
        .cloned()
        .collect();
    let mut manual_import_tried = false;

    if let ReplaceStep::Swap(old) = &step {
        for id in old {
            client.delete_file(replacement.target, *id)?;
        }
        client.import_finished()?;
    } else if let Target::Season { series, season } = replacement.target
        && !replacement.manual_import_attempted
        && let Some(dl_id) = matching
            .iter()
            .find(|d| d.state == DownloadState::ImportBlocked)
            .and_then(|d| d.download_id.as_deref())
    {
        if replacement.swapped.is_some() {
            // Case A: old files already deleted, yet Sonarr still blocks import.
            manual_import_tried = true;
            if let AutoImportOutcome::Triggered(n) =
                client.try_auto_manual_import(dl_id, series, season, true)?
            {
                eprintln!(
                    "[replacing] {}: triggered ManualImport for {n} episode(s)",
                    replacement.title
                );
                step = ReplaceStep::Wait;
            }
        } else if matches!(step, ReplaceStep::Stuck(_)) {
            // Case B: mixed refusal (e.g. "not an upgrade" + unparsed file).
            // Only delete old files if a safe 1-to-1 import plan exists first.
            if let Some(plan) = client.plan_auto_manual_import(dl_id, series, season, true)? {
                let old_here: Vec<i64> = replacement
                    .old_files
                    .iter()
                    .copied()
                    .filter(|id| files.contains(id))
                    .collect();
                for id in &old_here {
                    client.delete_file(replacement.target, *id)?;
                }
                eprintln!(
                    "[replacing] {}: deleted {} old file(s) and triggered ManualImport for {} episode(s)",
                    replacement.title,
                    old_here.len(),
                    plan.mapped_episodes
                );
                client.run_manual_import(&plan.files)?;
                manual_import_tried = true;
                step = ReplaceStep::Swap(old_here);
            } else {
                manual_import_tried = true;
            }
        }
    }

    Ok((step, matching, manual_import_tried))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_says_where_the_download_is() {
        assert_eq!(
            status(Progress::Downloading(Some(0.43)), true, "Radarr"),
            "Replacing with the release you picked: downloading · 43%. Yours stays until it's downloaded."
        );
        assert_eq!(
            status(Progress::Waiting, false, "Sonarr"),
            "Replacing with the release you picked: waiting for Sonarr to start the download. \
             Yours stays until it's downloaded."
        );
        assert_eq!(
            status(Progress::Importing, true, "Radarr"),
            "Replacing: downloaded; Radarr is putting it in place of yours."
        );
    }
}
