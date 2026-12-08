use crate::scraper::ytmusic::{WatchTracking, YTMusicHomeFeed, YTMusicSearchResults};
use crate::spectrum::SPECTRUM_BANDS;
use innertube_rs::{MusicAlbumView, MusicArtistPage, MusicTrackItem};
use ratatui::style::Color;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    Nav,
    Content,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Screen {
    Main,
    Player,
}

pub(super) enum HomeEntry {
    Track {
        video_id: String,
        playlist_id: Option<String>,
        title: String,
        artist: String,
        album: Option<String>,
        art_url: Option<String>,
    },
    Album {
        browse_id: String,
        title: String,
        artist: String,
    },
    Playlist {
        browse_id: String,
        title: String,
        author: String,
    },
}

impl HomeEntry {
    pub(super) fn title(&self) -> &str {
        match self {
            Self::Track { title, .. }
            | Self::Album { title, .. }
            | Self::Playlist { title, .. } => title,
        }
    }

    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Track { .. } => "Song",
            Self::Album { .. } => "Album",
            Self::Playlist { .. } => "Playlist",
        }
    }

    pub(super) fn detail(&self) -> &str {
        match self {
            Self::Track { artist, .. } | Self::Album { artist, .. } => artist,
            Self::Playlist { author, .. } => author,
        }
    }

    pub(super) fn playback_track(&self) -> Option<PlaybackTrack> {
        let Self::Track {
            video_id,
            title,
            artist,
            album,
            art_url,
            ..
        } = self
        else {
            return None;
        };
        Some(PlaybackTrack {
            video_id: video_id.clone(),
            title: title.clone(),
            artist: artist.clone(),
            album: album.clone(),
            art_url: art_url.clone(),
            duration: None,
            views: None,
            likes: None,
        })
    }

    pub(super) fn playlist_id(&self) -> Option<&str> {
        match self {
            Self::Track { playlist_id, .. } => playlist_id.as_deref(),
            Self::Album { .. } | Self::Playlist { .. } => None,
        }
    }

    pub(super) fn browse_message(&self) -> String {
        match self {
            Self::Album {
                browse_id, title, ..
            } => format!("Album browsing planned: {title} ({browse_id})"),
            Self::Playlist {
                browse_id, title, ..
            } => format!("Playlist browsing planned: {title} ({browse_id})"),
            Self::Track { .. } => "Track is playable.".to_owned(),
        }
    }
}

pub(super) struct HomeShelf {
    pub(super) title: String,
    pub(super) items: Vec<HomeEntry>,
}

pub(super) struct SearchItem {
    pub(super) kind: &'static str,
    pub(super) title: String,
    pub(super) detail: String,
    pub(super) video_id: Option<String>,
    pub(super) browse_id: Option<String>,
    pub(super) album: Option<String>,
    pub(super) art_url: Option<String>,
}

impl SearchItem {
    /// Artist credit string used for SoundProof lookup, when one is meaningful.
    pub(super) fn soundproof_credit(&self) -> Option<&str> {
        match self.kind {
            "Song" | "Video" | "Album" => {
                Some(self.detail.as_str()).filter(|credit| !credit.is_empty())
            }
            "Artist" => Some(self.title.as_str()).filter(|credit| !credit.is_empty()),
            _ => None,
        }
    }
}

pub(super) struct ArtistPage {
    pub(super) name: String,
    pub(super) description: Option<String>,
    pub(super) subscribers: Option<String>,
    pub(super) shelves: Vec<ArtistShelf>,
}

pub(super) struct AlbumPage {
    pub(super) title: String,
    pub(super) artist: String,
    pub(super) year: Option<String>,
    pub(super) description: Option<String>,
    pub(super) tracks: Vec<PlaybackTrack>,
}

pub(super) struct ArtistShelf {
    pub(super) title: &'static str,
    pub(super) items: Vec<ArtistEntry>,
}

#[derive(Clone)]
pub(super) enum ArtistEntry {
    Track {
        kind: &'static str,
        track: PlaybackTrack,
    },
    Album {
        browse_id: String,
        title: String,
        detail: String,
    },
    Playlist {
        browse_id: String,
        title: String,
        detail: String,
    },
    Artist {
        browse_id: String,
        title: String,
        detail: String,
    },
}

impl ArtistEntry {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::Track { kind, .. } => kind,
            Self::Album { .. } => "Album",
            Self::Playlist { .. } => "Playlist",
            Self::Artist { .. } => "Artist",
        }
    }

    pub(super) fn title(&self) -> &str {
        match self {
            Self::Track { track, .. } => &track.title,
            Self::Album { title, .. }
            | Self::Playlist { title, .. }
            | Self::Artist { title, .. } => title,
        }
    }

    pub(super) fn detail(&self) -> &str {
        match self {
            Self::Track { track, .. } => &track.artist,
            Self::Album { detail, .. }
            | Self::Playlist { detail, .. }
            | Self::Artist { detail, .. } => detail,
        }
    }
}

#[derive(Clone)]
pub(super) struct PlaybackTrack {
    pub(super) video_id: String,
    pub(super) title: String,
    pub(super) artist: String,
    pub(super) album: Option<String>,
    pub(super) art_url: Option<String>,
    pub(super) duration: Option<String>,
    pub(super) views: Option<u64>,
    pub(super) likes: Option<u64>,
}

#[derive(Default)]
pub(super) struct PlaybackState {
    pub(super) queue: Vec<PlaybackTrack>,
    pub(super) queue_index: Option<usize>,
    pub(super) queue_loading: bool,
    pub(super) queue_error: Option<String>,
    pub(super) track: Option<PlaybackTrack>,
    pub(super) status: PlaybackStatus,
    pub(super) position: f64,
    pub(super) duration: f64,
    pub(super) error: Option<String>,
    pub(super) diagnostics: Vec<String>,
    pub(super) stream_url: Option<String>,
    pub(super) stream_copied: bool,
    pub(super) watch_tracking: Option<WatchTracking>,
    pub(super) watch_atr_sent: bool,
    pub(super) spectrum: [f32; SPECTRUM_BANDS],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueueShift {
    Up,
    Down,
}

impl PlaybackState {
    /// Reports whether `index` is a song the listener has not reached yet.
    pub(super) fn is_upcoming(&self, index: usize) -> bool {
        self.queue_index
            .is_some_and(|current| index > current && index < self.queue.len())
    }

    /// Places the upcoming song at `index` directly after the current one, keeping every other
    /// song in its existing relative order.
    pub(super) fn play_next(&mut self, index: usize) -> Option<PlaybackTrack> {
        let current = self.queue_index?;
        if !self.is_upcoming(index) || index == current + 1 {
            return None;
        }
        let track = self.queue.remove(index);
        self.queue.insert(current + 1, track.clone());
        Some(track)
    }

    /// Moves the upcoming song at `index` one slot toward the current song or toward the end of
    /// the queue and reports the position it now holds.
    pub(super) fn shift_upcoming(&mut self, index: usize, shift: QueueShift) -> Option<usize> {
        let current = self.queue_index?;
        if !self.is_upcoming(index) {
            return None;
        }
        let target = match shift {
            QueueShift::Up if index > current + 1 => index - 1,
            QueueShift::Down if index + 1 < self.queue.len() => index + 1,
            _ => return None,
        };
        self.queue.swap(index, target);
        Some(target)
    }
}
#[derive(Default)]
pub(super) enum PlaybackStatus {
    #[default]
    Idle,
    Resolving,
    Loading,
    Playing,
    Paused,
    Stopped,
    Error,
}

pub(super) struct Notification {
    pub(super) title: &'static str,
    pub(super) message: String,
    pub(super) color: Option<Color>,
    pub(super) mode: NotificationMode,
    pub(super) expires_at: Instant,
}

pub(super) enum NotificationMode {
    Trim,
    Wrap,
}

impl Notification {
    pub(super) fn info(title: &'static str, message: impl Into<String>) -> Self {
        Self::new(title, message, None, NotificationMode::Trim)
    }

    pub(super) fn success(title: &'static str, message: impl Into<String>) -> Self {
        Self::new(title, message, Some(Color::Green), NotificationMode::Trim)
    }

    pub(super) fn warning(title: &'static str, message: impl Into<String>) -> Self {
        Self::new(title, message, Some(Color::Yellow), NotificationMode::Trim)
    }

    pub(super) fn error(title: &'static str, message: impl Into<String>) -> Self {
        Self::new(title, message, Some(Color::Red), NotificationMode::Wrap)
    }

    fn new(
        title: &'static str,
        message: impl Into<String>,
        color: Option<Color>,
        mode: NotificationMode,
    ) -> Self {
        Self {
            title,
            message: message.into(),
            color,
            mode,
            expires_at: Instant::now() + Duration::from_secs(5),
        }
    }
}

pub(super) fn home_shelves(feed: YTMusicHomeFeed) -> Vec<HomeShelf> {
    let mut shelves = feed
        .feed
        .shelves
        .into_iter()
        .map(|shelf| {
            let mut items = shelf
                .tracks
                .into_iter()
                .map(|track| {
                    let artist = track
                        .artists
                        .into_iter()
                        .map(|artist| artist.name)
                        .collect::<Vec<_>>()
                        .join(", ");
                    HomeEntry::Track {
                        video_id: track.video_id,
                        playlist_id: None,
                        title: track.title,
                        artist: if artist.is_empty() {
                            "Unknown artist".to_owned()
                        } else {
                            artist
                        },
                        album: track.album.map(|album| album.title),
                        art_url: track.thumbnail,
                    }
                })
                .collect::<Vec<_>>();
            items.extend(shelf.albums.into_iter().map(|album| HomeEntry::Album {
                browse_id: album.browse_id,
                title: album.title,
                artist: album.artist.unwrap_or_else(|| "Unknown artist".to_owned()),
            }));
            items.extend(shelf.playlists.into_iter().map(|playlist| {
                let play_target = feed.play_targets.iter().find(|target| {
                    target.item_id == playlist.browse_id && target.title == playlist.title
                });
                if let Some(target) = play_target
                    && target.video_id.as_deref() == Some(playlist.browse_id.as_str())
                    && let Some(video_id) = &target.video_id
                {
                    let artist = playlist
                        .author
                        .as_deref()
                        .and_then(|author| {
                            author
                                .strip_prefix("Song • ")
                                .or_else(|| author.strip_prefix("Video • "))
                        })
                        .or(playlist.author.as_deref())
                        .unwrap_or("Unknown artist")
                        .to_owned();
                    HomeEntry::Track {
                        video_id: video_id.clone(),
                        playlist_id: target.playlist_id.clone(),
                        title: playlist.title,
                        artist,
                        album: None,
                        art_url: playlist.thumbnail,
                    }
                } else {
                    HomeEntry::Playlist {
                        browse_id: playlist.browse_id,
                        title: playlist.title,
                        author: playlist
                            .author
                            .unwrap_or_else(|| "YouTube Music".to_owned()),
                    }
                }
            }));
            HomeShelf {
                title: shelf.title,
                items,
            }
        })
        .collect::<Vec<_>>();
    if let Some(index) = shelves
        .iter()
        .position(|shelf| shelf.title.eq_ignore_ascii_case("Quick picks"))
    {
        let quick_picks = shelves.remove(index);
        shelves.insert(0, quick_picks);
    }
    shelves
}

pub(super) fn search_items(results: YTMusicSearchResults) -> Vec<SearchItem> {
    let top_result = results.top_result;
    let results = results.sections;
    let tracks = results
        .songs
        .into_iter()
        .map(|track| ("Song", track))
        .chain(results.videos.into_iter().map(|track| ("Video", track)));
    let mut items = tracks
        .map(|(kind, track)| {
            let artists = track
                .artists
                .into_iter()
                .map(|artist| artist.name)
                .collect::<Vec<_>>()
                .join(", ");
            SearchItem {
                kind,
                title: track.title,
                detail: if artists.is_empty() {
                    "Unknown artist".to_owned()
                } else {
                    artists
                },
                video_id: Some(track.video_id),
                browse_id: None,
                album: track.album.map(|album| album.title),
                art_url: track.thumbnail,
            }
        })
        .collect::<Vec<_>>();
    items.extend(results.albums.into_iter().map(|album| SearchItem {
        kind: "Album",
        title: album.title,
        detail: album.artist.unwrap_or_else(|| "Unknown artist".to_owned()),
        video_id: None,
        browse_id: Some(album.browse_id),
        album: None,
        art_url: None,
    }));
    items.extend(results.artists.into_iter().map(|artist| SearchItem {
        kind: "Artist",
        title: artist.name,
        detail: artist.subscribers.unwrap_or_default(),
        video_id: None,
        browse_id: Some(artist.browse_id),
        album: None,
        art_url: None,
    }));
    items.extend(results.playlists.into_iter().map(|playlist| {
        SearchItem {
            kind: "Playlist",
            title: playlist.title,
            detail: playlist
                .author
                .unwrap_or_else(|| "YouTube Music".to_owned()),
            video_id: None,
            browse_id: Some(playlist.browse_id),
            album: None,
            art_url: None,
        }
    }));
    if let Some(top) = top_result {
        let kind = match top.kind.as_str() {
            "Song" => "Song",
            "Video" => "Video",
            "Album" => "Album",
            "Artist" => "Artist",
            "Playlist" => "Playlist",
            _ => "Top result",
        };
        items.retain(|item| match (&top.video_id, &item.video_id) {
            (Some(top_id), Some(item_id)) => top_id != item_id,
            _ => item.title != top.title || item.kind != kind,
        });
        items.insert(
            0,
            SearchItem {
                kind,
                title: top.title,
                detail: top.detail,
                video_id: top.video_id,
                browse_id: top.browse_id,
                album: None,
                art_url: top.art_url,
            },
        );
    }
    items
}

pub(super) fn artist_page(page: MusicArtistPage) -> ArtistPage {
    let artist_name = page.name.clone();
    let mut shelves = Vec::new();
    push_artist_tracks(&mut shelves, "Top songs", "Song", page.top_songs);
    push_artist_tracks(&mut shelves, "Videos", "Video", page.videos);
    if !page.albums.is_empty() {
        shelves.push(ArtistShelf {
            title: "Albums",
            items: page
                .albums
                .into_iter()
                .map(|album| ArtistEntry::Album {
                    browse_id: album.browse_id,
                    title: album.title,
                    detail: album_detail(album.artist, album.year, &artist_name),
                })
                .collect(),
        });
    }
    if !page.singles.is_empty() {
        shelves.push(ArtistShelf {
            title: "Singles & EPs",
            items: page
                .singles
                .into_iter()
                .map(|album| ArtistEntry::Album {
                    browse_id: album.browse_id,
                    title: album.title,
                    detail: album_detail(album.artist, album.year, &artist_name),
                })
                .collect(),
        });
    }
    if !page.featured_on.is_empty() {
        shelves.push(ArtistShelf {
            title: "Featured on",
            items: page
                .featured_on
                .into_iter()
                .map(|playlist| ArtistEntry::Playlist {
                    browse_id: playlist.browse_id,
                    title: playlist.title,
                    detail: playlist
                        .author
                        .unwrap_or_else(|| "YouTube Music".to_owned()),
                })
                .collect(),
        });
    }
    if !page.similar_artists.is_empty() {
        shelves.push(ArtistShelf {
            title: "Similar artists",
            items: page
                .similar_artists
                .into_iter()
                .map(|artist| ArtistEntry::Artist {
                    browse_id: artist.browse_id,
                    title: artist.name,
                    detail: artist.subscribers.unwrap_or_default(),
                })
                .collect(),
        });
    }
    ArtistPage {
        name: page.name,
        description: page.description,
        subscribers: page.subscribers,
        shelves,
    }
}

pub(super) fn album_page(page: MusicAlbumView) -> AlbumPage {
    let artist = page
        .artist
        .clone()
        .unwrap_or_else(|| "Unknown artist".to_owned());
    let tracks = page
        .tracks
        .into_iter()
        .map(|track| {
            let mut track = music_track(track);
            if track.artist == "Unknown artist" {
                track.artist.clone_from(&artist);
            }
            if track.album.is_none() {
                track.album = Some(page.title.clone());
            }
            track
        })
        .collect();
    AlbumPage {
        title: page.title,
        artist,
        year: page.year,
        description: page.description,
        tracks,
    }
}

fn push_artist_tracks(
    shelves: &mut Vec<ArtistShelf>,
    title: &'static str,
    kind: &'static str,
    tracks: Vec<MusicTrackItem>,
) {
    if tracks.is_empty() {
        return;
    }
    shelves.push(ArtistShelf {
        title,
        items: tracks
            .into_iter()
            .map(|track| ArtistEntry::Track {
                kind,
                track: music_track(track),
            })
            .collect(),
    });
}

fn music_track(track: MusicTrackItem) -> PlaybackTrack {
    let artist = track
        .artists
        .into_iter()
        .map(|artist| artist.name)
        .collect::<Vec<_>>()
        .join(", ");
    PlaybackTrack {
        video_id: track.video_id,
        title: track.title,
        artist: if artist.is_empty() {
            "Unknown artist".to_owned()
        } else {
            artist
        },
        album: track.album.map(|album| album.title),
        art_url: track.thumbnail,
        duration: track.duration,
        views: None,
        likes: None,
    }
}

fn album_detail(artist: Option<String>, year: Option<String>, fallback_artist: &str) -> String {
    match (artist, year) {
        (Some(artist), Some(year)) => format!("{artist} · {year}"),
        (Some(artist), None) => artist,
        (None, Some(year)) => format!("{fallback_artist} · {year}"),
        (None, None) => fallback_artist.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scraper::ytmusic::{HomePlayTarget, MusicSearchTopResult};
    use innertube_rs::{
        MusicAlbumItem, MusicAlbumRef, MusicAlbumView, MusicArtistItem, MusicArtistPage,
        MusicArtistRef, MusicHomeFeed, MusicPlaylistItem, MusicSearchResults, MusicShelf,
        MusicTrackItem,
    };

    #[test]
    fn maps_artist_page_sections_and_playable_tracks() {
        let page = artist_page(MusicArtistPage {
            id: "UCartist".to_owned(),
            name: "Neon Sage".to_owned(),
            description: Some("Electronic pop".to_owned()),
            subscribers: Some("1.2M subscribers".to_owned()),
            top_songs: vec![MusicTrackItem {
                video_id: "song-id".to_owned(),
                title: "Midnight".to_owned(),
                artists: vec![MusicArtistRef {
                    name: "Neon Sage".to_owned(),
                    browse_id: Some("UCartist".to_owned()),
                }],
                album: Some(MusicAlbumRef {
                    title: "After Dark".to_owned(),
                    browse_id: Some("MPREalbum".to_owned()),
                }),
                duration: Some("3:45".to_owned()),
                thumbnail: Some("https://example.com/song.jpg".to_owned()),
                ..Default::default()
            }],
            albums: vec![MusicAlbumItem {
                browse_id: "MPREalbum".to_owned(),
                title: "After Dark".to_owned(),
                artist: Some("Neon Sage".to_owned()),
                year: Some("2026".to_owned()),
                ..Default::default()
            }],
            similar_artists: vec![MusicArtistItem {
                browse_id: "UCsimilar".to_owned(),
                name: "Blue Static".to_owned(),
                subscribers: Some("42K subscribers".to_owned()),
                ..Default::default()
            }],
            ..Default::default()
        });

        assert_eq!(page.name, "Neon Sage");
        assert_eq!(page.shelves.len(), 3);
        assert_eq!(page.shelves[0].title, "Top songs");
        let ArtistEntry::Track { kind, track } = &page.shelves[0].items[0] else {
            panic!("top song should stay playable");
        };
        assert_eq!(*kind, "Song");
        assert_eq!(track.video_id, "song-id");
        assert_eq!(track.artist, "Neon Sage");
        assert_eq!(track.album.as_deref(), Some("After Dark"));
        assert_eq!(track.duration.as_deref(), Some("3:45"));
        assert_eq!(page.shelves[1].items[0].detail(), "Neon Sage · 2026");
        let ArtistEntry::Artist { browse_id, .. } = &page.shelves[2].items[0] else {
            panic!("similar artist should remain browsable");
        };
        assert_eq!(browse_id, "UCsimilar");
    }

    #[test]
    fn omits_empty_artist_sections() {
        let page = artist_page(MusicArtistPage {
            name: "Empty Artist".to_owned(),
            videos: vec![MusicTrackItem {
                video_id: "video-id".to_owned(),
                title: "Only Video".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        });

        assert_eq!(page.shelves.len(), 1);
        assert_eq!(page.shelves[0].title, "Videos");
        assert_eq!(page.shelves[0].items[0].kind(), "Video");
    }

    #[test]
    fn maps_album_tracks_with_header_fallbacks() {
        let page = album_page(MusicAlbumView {
            browse_id: "MPREalbum".to_owned(),
            title: "After Dark".to_owned(),
            artist: Some("Neon Sage".to_owned()),
            year: Some("2026".to_owned()),
            description: Some("Debut album".to_owned()),
            tracks: vec![MusicTrackItem {
                video_id: "song-id".to_owned(),
                title: "Midnight".to_owned(),
                duration: Some("3:45".to_owned()),
                ..Default::default()
            }],
            ..Default::default()
        });

        assert_eq!(page.title, "After Dark");
        assert_eq!(page.artist, "Neon Sage");
        assert_eq!(page.year.as_deref(), Some("2026"));
        assert_eq!(page.tracks[0].artist, "Neon Sage");
        assert_eq!(page.tracks[0].album.as_deref(), Some("After Dark"));
    }

    #[test]
    fn turns_playable_listen_again_card_into_track() {
        let shelves = home_shelves(YTMusicHomeFeed {
            feed: MusicHomeFeed {
                shelves: vec![MusicShelf {
                    title: "Listen again".to_owned(),
                    playlists: vec![MusicPlaylistItem {
                        browse_id: "8i_VTKjtRkk".to_owned(),
                        title: "Wala Man Sa'yo Ang Lahat".to_owned(),
                        author: Some("Song • Myrus".to_owned()),
                        thumbnail: Some("https://example.com/art.jpg".to_owned()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
            play_targets: vec![HomePlayTarget {
                item_id: "8i_VTKjtRkk".to_owned(),
                title: "Wala Man Sa'yo Ang Lahat".to_owned(),
                video_id: Some("8i_VTKjtRkk".to_owned()),
                playlist_id: Some("RDAMVM8i_VTKjtRkk".to_owned()),
            }],
        });

        let entry = &shelves[0].items[0];
        assert_eq!(entry.kind(), "Song");
        assert_eq!(entry.detail(), "Myrus");
        assert_eq!(entry.playlist_id(), Some("RDAMVM8i_VTKjtRkk"));
        assert_eq!(
            entry.playback_track().map(|track| track.video_id),
            Some("8i_VTKjtRkk".to_owned())
        );
    }

    #[test]
    fn plays_next_upcoming_song_without_reordering_others() {
        let mut playback = PlaybackState {
            queue: vec![
                playback("played"),
                playback("current"),
                playback("third"),
                playback("fourth"),
            ],
            queue_index: Some(1),
            ..PlaybackState::default()
        };

        let moved = playback.play_next(3);

        assert_eq!(moved.map(|track| track.video_id), Some("fourth".to_owned()));
        assert_eq!(
            queue_ids(&playback),
            ["played", "current", "fourth", "third"]
        );
        assert_eq!(playback.queue_index, Some(1));
    }

    #[test]
    fn refuses_to_play_next_a_song_that_is_not_upcoming() {
        let mut playback = PlaybackState {
            queue: vec![playback("played"), playback("current"), playback("next")],
            queue_index: Some(1),
            ..PlaybackState::default()
        };

        assert_eq!(playback.play_next(0).map(|track| track.video_id), None);
        assert_eq!(playback.play_next(1).map(|track| track.video_id), None);
        assert_eq!(playback.play_next(2).map(|track| track.video_id), None);
        assert_eq!(queue_ids(&playback), ["played", "current", "next"]);
    }

    #[test]
    fn shifts_an_upcoming_song_within_the_upcoming_songs() {
        let mut playback = queue_at_current(1);

        assert_eq!(playback.shift_upcoming(3, QueueShift::Up), Some(2));
        assert_eq!(
            queue_ids(&playback),
            ["played", "current", "fourth", "third"]
        );

        assert_eq!(playback.shift_upcoming(2, QueueShift::Down), Some(3));
        assert_eq!(
            queue_ids(&playback),
            ["played", "current", "third", "fourth"]
        );
    }

    #[test]
    fn keeps_upcoming_shifts_inside_the_queue_bounds() {
        let mut playback = queue_at_current(1);

        assert_eq!(playback.shift_upcoming(2, QueueShift::Up), None);
        assert_eq!(playback.shift_upcoming(3, QueueShift::Down), None);
        assert_eq!(
            queue_ids(&playback),
            ["played", "current", "third", "fourth"]
        );
    }

    #[test]
    fn refuses_to_shift_a_song_the_listener_already_heard() {
        let mut playback = queue_at_current(1);

        assert_eq!(playback.shift_upcoming(0, QueueShift::Down), None);
        assert_eq!(playback.shift_upcoming(1, QueueShift::Down), None);
        assert_eq!(
            queue_ids(&playback),
            ["played", "current", "third", "fourth"]
        );
    }

    fn queue_at_current(index: usize) -> PlaybackState {
        PlaybackState {
            queue: vec![
                playback("played"),
                playback("current"),
                playback("third"),
                playback("fourth"),
            ],
            queue_index: Some(index),
            ..PlaybackState::default()
        }
    }

    #[test]
    fn puts_top_search_result_first_without_duplicates() {
        let results = YTMusicSearchResults {
            top_result: Some(MusicSearchTopResult {
                kind: "Song".to_owned(),
                title: "Ganda Mo".to_owned(),
                detail: "Cue C".to_owned(),
                video_id: Some("top-video".to_owned()),
                browse_id: None,
                art_url: Some("https://example.com/top.jpg".to_owned()),
            }),
            sections: MusicSearchResults {
                songs: vec![
                    MusicTrackItem {
                        video_id: "other-video".to_owned(),
                        title: "Other result".to_owned(),
                        ..Default::default()
                    },
                    MusicTrackItem {
                        video_id: "top-video".to_owned(),
                        title: "Ganda Mo".to_owned(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        };

        let items = search_items(results);

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Ganda Mo");
        assert_eq!(items[0].video_id.as_deref(), Some("top-video"));
        assert_eq!(items[1].title, "Other result");
    }

    fn queue_ids(playback: &PlaybackState) -> Vec<&str> {
        playback
            .queue
            .iter()
            .map(|track| track.video_id.as_str())
            .collect()
    }

    fn playback(video_id: &str) -> PlaybackTrack {
        PlaybackTrack {
            video_id: video_id.to_owned(),
            title: video_id.to_owned(),
            artist: "Artist".to_owned(),
            album: None,
            art_url: None,
            duration: None,
            views: None,
            likes: None,
        }
    }
}
