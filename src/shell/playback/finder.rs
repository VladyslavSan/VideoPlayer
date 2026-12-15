//! What the player is given to find subtitles on OpenSubtitles: where the
//! video's hash and ids come from, the account, and the language to search
//! in first.

use gpui::{App, Context};

use super::NowPlaying;
use crate::library::{Item, Source, SubtitlePref, TrackPrefs};
use crate::opensubtitles::{self, HashFrom, IdsFrom, Language, Video};
use crate::player::SubtitleFinder;
use crate::shell::subtitle_account;

/// The language to search in first: the one searched in last, else the
/// remembered subtitles', else English.
fn first_language(searched: Option<&str>, prefs: &TrackPrefs) -> &'static Language {
    let remembered = match &prefs.subtitle {
        Some(SubtitlePref::Track(track)) => track.lang.as_deref(),
        _ => None,
    };
    searched
        .and_then(opensubtitles::language)
        .or_else(|| remembered.and_then(opensubtitles::language_for_track))
        .unwrap_or(&opensubtitles::LANGUAGES[0])
}

impl NowPlaying {
    /// The finder for `video`, with the account signed in now.
    pub(super) fn subtitle_finder(&self, video: Video, prefs: &TrackPrefs) -> SubtitleFinder {
        let searched = self.preferences().subtitle_search_language();
        SubtitleFinder {
            video,
            api_key: subtitle_account::api_key(&self.profile),
            account: subtitle_account::account(&self.profile),
            folder: self.profile.paths.found_subtitles(),
            language: first_language(searched.as_deref(), prefs),
        }
    }

    /// A library item as OpenSubtitles knows it: a file here is hashed
    /// where it is, a Jellyfin one through its server, which also has its
    /// ids.
    pub(super) fn video_of(&self, item: &Item, cx: &Context<Self>) -> Video {
        let (hash_from, ids_from) = match &item.source {
            Source::Local { path, .. } => (HashFrom::File(path.clone()), IdsFrom::Nothing),
            Source::Jellyfin { server, id } => self.jellyfin_sources(*server, id, cx),
        };
        let episode = item.season.zip(item.episode);
        Video {
            title: item.show.clone().unwrap_or_else(|| item.title.clone()),
            year: if episode.is_some() { None } else { item.year },
            episode,
            hash_from,
            ids_from,
        }
    }

    fn jellyfin_sources(&self, server: i64, id: &str, cx: &App) -> (HashFrom, IdsFrom) {
        let (Some(client), Some(user_id)) = (self.client(server, cx), self.user_id(server, cx))
        else {
            return (HashFrom::Nothing, IdsFrom::Nothing);
        };
        let hash_from = HashFrom::Web {
            url: client.stream_url(id),
            header: client.stream_header(),
        };
        let ids_from = IdsFrom::Jellyfin {
            client,
            user_id,
            item_id: id.to_string(),
        };
        (hash_from, ids_from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::ChosenTrack;

    #[test]
    fn the_first_language_is_the_last_searched_then_the_remembered() {
        let ukrainian = TrackPrefs {
            audio: None,
            subtitle: Some(SubtitlePref::Track(ChosenTrack::language("ukr"))),
        };
        assert_eq!(first_language(Some("de"), &ukrainian).code, "de");
        assert_eq!(first_language(None, &ukrainian).code, "uk");
        assert_eq!(
            first_language(Some("xx"), &TrackPrefs::default()).code,
            "en"
        );
    }
}
