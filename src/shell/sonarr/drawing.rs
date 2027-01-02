//! What a page draws of Sonarr: the seasons it has something to say
//! about, its notes under a show's seasons, and each season's words and
//! buttons. A `Drawing` is taken when a page is drawn; its buttons ask
//! the `Shows` it came from.

use std::rc::Rc;
use std::time::Instant;

use gpui::{AnyElement, App, Context, Entity, SharedString, div, prelude::*, px, rgb};

use super::{Answer, SeasonKey, Shows, State, status};
use crate::arr::connections::{Apps, Id};
use crate::arr::{self, Kind, SeasonSummary};
use crate::shell::episode_list::EpisodeLine;
use crate::shell::page_motion::Motion;
use crate::shell::releases::{self, ListKey};
use crate::shell::replacing::Replacements;
use crate::shell::season_block::SonarrSay;
use crate::shell::{ERROR, MUTED, widgets};

/// What Sonarr says about the shows, as of when a page is drawn.
pub(in crate::shell) struct Drawing {
    pub(super) shows: Entity<Shows>,
    pub(super) state: Rc<State>,
    apps: Rc<Apps>,
    /// The seasons' release lists.
    lists: releases::Drawing,
    /// Where the seasons being replaced are followed.
    replacements: Entity<Replacements>,
}

impl Drawing {
    pub(in crate::shell) fn of(shows: &Entity<Shows>, cx: &App) -> Self {
        let model = shows.read(cx);
        Self {
            shows: shows.clone(),
            state: model.state.clone(),
            apps: model.connections.read(cx).apps(),
            lists: releases::Drawing::of(&model.releases, cx),
            replacements: model.releases.read(cx).replacements().clone(),
        }
    }

    /// Whether the show's server has a Sonarr the show can be asked of.
    fn has_sonarr(&self, show: &str) -> bool {
        self.state.series(show).is_some_and(|(server, _)| {
            let sonarr = Id {
                server,
                kind: Kind::Sonarr,
            };
            self.apps.client(sonarr).is_some()
        })
    }

    /// The seasons Sonarr has something to say about: missing episodes,
    /// downloads, a Download pressed, or a watch.
    pub(in crate::shell) fn wanted_seasons(&self, show: &str) -> Vec<&SeasonSummary> {
        let Some(Answer::Ready(found)) = self.state.answers.get(show) else {
            return Vec::new();
        };
        if !self.has_sonarr(show) {
            return Vec::new();
        }
        found
            .seasons
            .iter()
            .filter(|s| {
                let key = SeasonKey {
                    show: show.to_string(),
                    season: s.number,
                };
                s.wanted() || self.state.requests.contains_key(&key) || self.has_watch(&key)
            })
            .collect()
    }

    /// A season's episodes as Sonarr knows them.
    pub(in crate::shell) fn episodes(&self, show: &str, season: u16) -> Vec<EpisodeLine> {
        match self.state.answers.get(show) {
            Some(Answer::Ready(found)) => found
                .episodes
                .get(&u32::from(season))
                .cloned()
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Every season Sonarr knows of (for a show Jellyfin doesn't have).
    pub(in crate::shell) fn all_seasons(&self, show: &str) -> Vec<&SeasonSummary> {
        match self.state.answers.get(show) {
            Some(Answer::Ready(found)) => found.seasons.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// A library season Sonarr has nothing to say about but what it has:
    /// its buttons (Choose Release, to replace it) and their lists, without
    /// words.
    pub(in crate::shell) fn quiet_season<V: 'static>(
        &self,
        show: &str,
        number: u16,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> Option<SonarrSay> {
        if !self.has_sonarr(show) {
            return None;
        }
        let season = self
            .all_seasons(show)
            .into_iter()
            .find(|s| s.number == u32::from(number))?;
        let say = self.season_say(show, season, motion, cx);
        Some(SonarrSay {
            status: None,
            ..say
        })
    }

    /// Lines under the season list: Sonarr's state, and the next air date.
    pub(in crate::shell) fn notes(&self, show: &str, motion: &Motion) -> Vec<AnyElement> {
        if !self.has_sonarr(show) {
            return Vec::new();
        }
        let note = |text: String, color: u32| div().text_sm().text_color(rgb(color)).child(text);
        match self.state.answers.get(show) {
            None => Vec::new(),
            Some(Answer::Loading) => vec![motion.waiting(
                format!("sonarr-checking-{show}"),
                note("Checking Sonarr…".into(), MUTED),
            )],
            Some(Answer::Absent) => vec![motion.arriving(
                format!("sonarr-absent-{show}"),
                note(
                    "Sonarr doesn't have this show, so it can't download more of it.".into(),
                    MUTED,
                ),
            )],
            Some(Answer::Failed(e)) => {
                vec![motion.arriving(format!("sonarr-failed-{show}"), note(e.to_string(), ERROR))]
            }
            Some(Answer::Ready(found)) => found
                .next
                .iter()
                .map(|next| {
                    let airs = arr::format_date(next.airs);
                    motion.arriving(
                        format!("sonarr-next-{show}"),
                        note(format!("Next episode: {}, airs {airs}", next.label), MUTED),
                    )
                })
                .collect(),
        }
    }

    /// Where replacing the season's episodes is at, while it goes on.
    fn replacing_note<V: 'static>(
        &self,
        show: &str,
        season: u32,
        motion: &Motion,
        cx: &Context<V>,
    ) -> Option<AnyElement> {
        let (server, _) = self.state.series(show)?;
        let Some(Answer::Ready(found)) = self.state.answers.get(show) else {
            return None;
        };
        let target = arr::Target::Season {
            series: found.series,
            season,
        };
        self.replacements.read(cx).note(server, target, motion)
    }

    /// A season's row as Sonarr has it: words, colour, buttons (Choose
    /// Release, Download, Notify) and its watch and release list.
    pub(in crate::shell) fn season_say<V: 'static>(
        &self,
        show: &str,
        season: &SeasonSummary,
        motion: &Motion,
        cx: &mut Context<V>,
    ) -> SonarrSay {
        let number = season.number;
        let key = SeasonKey {
            show: show.to_string(),
            season: number,
        };
        let request = self.state.requests.get(&key);
        let status = status::season_status(season, request, Instant::now());
        let list = ListKey::Season {
            show: show.to_string(),
            season: number,
        };
        let mut buttons = Vec::new();
        // Downloaded seasons — or seasons with remembered versions even when
        // Sonarr currently has 0 files — can open Versions without searching.
        let has_saved_versions = self.state.series(show).is_some_and(|(server, _)| {
            matches!(
                self.state.answers.get(show),
                Some(Answer::Ready(found))
                    if self.lists.has_versions(
                        server,
                        arr::Target::Season {
                            series: found.series,
                            season: number,
                        },
                    )
            )
        });
        if season.downloaded > 0 || has_saved_versions || self.lists.is_viewing_versions(&list) {
            let (shows, show) = (self.shows.clone(), show.to_string());
            buttons.push(
                self.lists
                    .versions_button(&list, false, motion, cx, move |_, _, cx| {
                        let show = show.clone();
                        shows.update(cx, |shows, cx| shows.toggle_versions(show, number, cx));
                    }),
            );
        }
        // Something to get, or downloaded episodes to replace; an open list
        // can always be closed again.
        let choosable = season.downloading == 0 && (season.missing > 0 || season.downloaded > 0);
        if choosable || self.lists.is_choosing(&list) {
            let (shows, show) = (self.shows.clone(), show.to_string());
            buttons.push(
                self.lists
                    .choose_button(&list, false, motion, cx, move |_, _, cx| {
                        let show = show.clone();
                        shows.update(cx, |shows, cx| shows.toggle_releases(show, number, cx));
                    }),
            );
        }
        if let Some(label) = status.button {
            let (shows, show) = (self.shows.clone(), show.to_string());
            buttons.push(widgets::button(
                SharedString::from(format!("sonarr-season-{number}")),
                label,
                cx,
                move |_, _, cx| {
                    let show = show.clone();
                    shows.update(cx, |shows, cx| shows.download_season(show, number, cx));
                },
            ));
        }
        buttons.extend(self.watch_button(&key, season, motion, cx));
        let panels: Vec<AnyElement> = [
            self.replacing_note(show, number, motion, cx),
            self.watch_panel(&key, motion, cx),
            (self.lists.panel(&list, motion, cx))
                .map(|list| div().pl(px(24.0)).child(list).into_any_element()),
        ]
        .into_iter()
        .flatten()
        .collect();
        let panel = (!panels.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_4()
                .children(panels)
                .into_any_element()
        });
        SonarrSay {
            status: Some(status.text),
            color: status.color,
            buttons,
            panel,
        }
    }
}
