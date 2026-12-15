//! What a search needs to know about the video playing: its name, its
//! IMDb/TMDB ids and its hash. Working these out takes requests (a
//! Jellyfin video is hashed and looked up on its server), so it's done
//! once, in the background, when subtitles are first searched for.

use std::path::PathBuf;

use super::{Query, hash};
use crate::jellyfin;

/// Where the video's hash comes from.
#[derive(Clone)]
pub enum HashFrom {
    /// A file on this computer.
    File(PathBuf),
    /// The original file on a server, with the header its requests need.
    Web {
        url: String,
        header: Option<String>,
    },
    Nothing,
}

/// Where the video's ids come from.
#[derive(Clone)]
pub enum IdsFrom {
    /// Its Jellyfin item: the movie's ids, or the show's for an episode.
    Jellyfin {
        client: jellyfin::Client,
        user_id: String,
        item_id: String,
    },
    Nothing,
}

/// The video playing, as far as finding its subtitles goes.
#[derive(Clone)]
pub struct Video {
    /// The movie's name, or the show's for an episode.
    pub title: String,
    pub year: Option<u16>,
    /// Season and episode, for an episode.
    pub episode: Option<(u16, u16)>,
    pub hash_from: HashFrom,
    pub ids_from: IdsFrom,
}

/// What was worked out about the video: the query, but for its language.
#[derive(Debug, Clone, PartialEq)]
pub struct Known(Query);

impl Known {
    /// The search for the video's subtitles in `language`.
    pub fn query(&self, language: &str) -> Query {
        Query {
            language: language.to_string(),
            ..self.0.clone()
        }
    }
}

impl Video {
    /// Works out the video's hash and ids, as far as it can: what fails is
    /// logged and left out (a search by name still finds something).
    pub fn look_up(&self) -> Known {
        let hash = match &self.hash_from {
            HashFrom::File(path) => hash::of_file(path),
            HashFrom::Web { url, header } => hash::of_web(url, header.as_deref()),
            HashFrom::Nothing => Ok(None),
        }
        .unwrap_or_else(|e| {
            eprintln!("[subtitles] hashing the video: {e:#}");
            None
        });
        let mut query = Query {
            hash,
            episode: self.episode,
            title: self.title.clone(),
            year: self.year,
            ..Query::default()
        };
        if let IdsFrom::Jellyfin {
            client,
            user_id,
            item_id,
        } = &self.ids_from
        {
            match client.intro_lookup(user_id, item_id) {
                Ok(lookup) => {
                    query.imdb = lookup.imdb;
                    query.tmdb = lookup.tmdb;
                    query.episode = lookup.episode.or(query.episode);
                }
                Err(e) => eprintln!("[subtitles] the video's ids: {e:#}"),
            }
        }
        Known(query)
    }
}
