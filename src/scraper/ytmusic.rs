use innertube_rs::{
    FormatFilter, FormatType, GetVideoInfoOptions, Innertube, MusicAlbumRef, MusicAlbumView,
    MusicArtistPage, MusicArtistRef, MusicHomeFeed, MusicPlaylistItem, MusicSearchResults,
    MusicTrackItem, NodeListExt, Parser, QualityPreference, SessionOptions, YTNode,
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

const MUSIC_ORIGIN: &str = "https://music.youtube.com";
const MUSIC_CLIENT_ID: &str = "67";
const MUSIC_CLIENT_VERSION_FALLBACK: &str = "1.20250219.01.00";

pub struct AudioStreamInfo {
    pub url: String,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub tracking: Option<WatchTracking>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WatchTracking {
    pub cpn: String,
    pub playback_url: Option<String>,
    pub watchtime_url: Option<String>,
    /// The "atr" ping real clients send a few seconds into a play. It is what
    /// separates a play that started from a play that actually happened.
    pub atr_url: Option<String>,
    /// How far into the track the response schedules the atr ping.
    pub atr_after_seconds: f64,
}

pub struct AccountIdentity {
    pub display_name: String,
    pub username: Option<String>,
}

pub struct MusicSearchTopResult {
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub video_id: Option<String>,
    pub browse_id: Option<String>,
    pub art_url: Option<String>,
}

pub struct YTMusicSearchResults {
    pub top_result: Option<MusicSearchTopResult>,
    pub sections: MusicSearchResults,
}

pub struct YTMusicHomeFeed {
    pub feed: MusicHomeFeed,
    pub play_targets: Vec<HomePlayTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomePlayTarget {
    pub item_id: String,
    pub title: String,
    pub video_id: Option<String>,
    pub playlist_id: Option<String>,
}

pub struct UpNextTrack {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration: Option<String>,
    pub art_url: Option<String>,
}

pub struct UpNextQueue {
    pub tracks: Vec<UpNextTrack>,
    pub current_index: usize,
}

pub struct PlaylistPlayback {
    pub title: String,
    pub tracks: Vec<UpNextTrack>,
}

struct PanelExtras {
    artist: Option<String>,
    album: Option<String>,
    art_url: Option<String>,
}

#[derive(Clone)]
pub struct YTMusic {
    yt: Innertube,
    playback: Innertube,
    music_client_version: String,
}

impl YTMusic {
    pub async fn new(cookie: Option<String>) -> innertube_rs::error::Result<Self> {
        let authenticated = cookie.is_some();
        let yt = Innertube::with_options(SessionOptions {
            cookie,
            ..Default::default()
        })
        .await?;
        let playback = if authenticated {
            Innertube {
                session: Arc::new(innertube_rs::Session::create(SessionOptions::default()).await?),
                player: yt.player.clone(),
            }
        } else {
            yt.clone()
        };
        let music_client_version = fetch_music_client_version(&yt.session.http_client)
            .await
            .unwrap_or_else(|_| MUSIC_CLIENT_VERSION_FALLBACK.to_owned());
        Ok(Self {
            yt,
            playback,
            music_client_version,
        })
    }

    pub async fn account_identity(&self) -> innertube_rs::error::Result<AccountIdentity> {
        let response = self
            .yt
            .session
            .post_innertube(
                "/account/accounts_list",
                json!({
                    "requestType": "ACCOUNTS_LIST_REQUEST_TYPE_CHANNEL_SWITCHER",
                    "callCircumstance": "SWITCHING_USERS_FULL"
                }),
            )
            .await?;
        let value: Value = response.json().await?;
        parse_account_identity(&value).ok_or_else(|| {
            innertube_rs::InnertubeError::Other(
                "YouTube did not accept the account cookie".to_owned(),
            )
        })
    }

    pub async fn get_home(&self) -> innertube_rs::error::Result<YTMusicHomeFeed> {
        let response = self
            .yt
            .session
            .post_innertube_client("YTMUSIC", "/browse", json!({ "browseId": "FEmusic_home" }))
            .await?;
        let raw: Value = response
            .json()
            .await
            .map_err(innertube_rs::InnertubeError::Network)?;
        parse_home_response(&raw)
    }

    pub async fn search(&self, query: &str) -> innertube_rs::error::Result<YTMusicSearchResults> {
        let response = self
            .yt
            .session
            .post_innertube_client("YTMUSIC", "/search", json!({ "query": query }))
            .await?;
        let raw: Value = response
            .json()
            .await
            .map_err(innertube_rs::InnertubeError::Network)?;
        let mut sections =
            innertube_rs::endpoints::music::parse_music_search_response(query, None, &raw)?;
        let mut playlists = parse_search_playlists(&raw);
        if playlists.is_empty() {
            let response = self
                .yt
                .session
                .post_innertube_client(
                    "YTMUSIC",
                    "/search",
                    json!({
                        "query": query,
                        "params": innertube_rs::MusicSearchFilter::Playlists.to_param_str(),
                    }),
                )
                .await?;
            let playlist_raw: Value = response
                .json()
                .await
                .map_err(innertube_rs::InnertubeError::Network)?;
            playlists = parse_search_playlists(&playlist_raw);
        }
        sections.songs.retain(|song| {
            !playlists
                .iter()
                .any(|playlist| playlist.title == song.title)
        });
        sections.playlists = playlists;
        Ok(YTMusicSearchResults {
            top_result: parse_search_top_result(&raw),
            sections,
        })
    }

    pub async fn get_artist(
        &self,
        browse_id: &str,
    ) -> innertube_rs::error::Result<MusicArtistPage> {
        let response = self
            .yt
            .session
            .post_innertube_client("YTMUSIC", "/browse", json!({ "browseId": browse_id }))
            .await?;
        let raw: Value = response.json().await?;
        let mut page =
            innertube_rs::endpoints::music::parse_music_artist_response(browse_id, &raw)?;
        supplement_artist_page(&raw, &mut page);
        Ok(page)
    }

    pub async fn get_album(&self, browse_id: &str) -> innertube_rs::error::Result<MusicAlbumView> {
        let response = self
            .yt
            .session
            .post_innertube_client("YTMUSIC", "/browse", json!({ "browseId": browse_id }))
            .await?;
        let raw: Value = response.json().await?;
        let mut page = innertube_rs::endpoints::music::parse_music_album_response(browse_id, &raw)?;
        supplement_album_page(&raw, &mut page);
        Ok(page)
    }

    pub async fn get_up_next(
        &self,
        video_id: &str,
        playlist_id: Option<&str>,
    ) -> innertube_rs::error::Result<UpNextQueue> {
        let response = self
            .yt
            .session
            .post_innertube_client("YTMUSIC", "/next", up_next_payload(video_id, playlist_id))
            .await?;
        let value: Value = response.json().await?;
        let panel_value = find_playlist_panel(&value).ok_or_else(|| {
            innertube_rs::InnertubeError::Other("Could not fetch Automix queue".to_owned())
        })?;
        let panel = innertube_rs::PlaylistPanelNode::from_value(panel_value).ok_or_else(|| {
            innertube_rs::InnertubeError::Other("Could not fetch Automix queue".to_owned())
        })?;
        let extras = parse_panel_extras(panel_value);
        Ok(up_next_queue(panel, video_id, extras))
    }

    pub async fn get_playlist(
        &self,
        playlist_id: &str,
    ) -> innertube_rs::error::Result<PlaylistPlayback> {
        let browse_id = if playlist_id.starts_with("VL") {
            playlist_id.to_owned()
        } else {
            format!("VL{playlist_id}")
        };
        let response = self
            .yt
            .session
            .post_innertube_client("YTMUSIC", "/browse", json!({ "browseId": browse_id }))
            .await?;
        let raw: Value = response.json().await?;
        let title = find_music_playlist_title(&raw).unwrap_or_else(|| "Playlist".to_owned());
        let (mut tracks, mut continuation) = parse_music_playlist_page(&raw);
        let mut seen_continuations = HashSet::new();
        while let Some(token) = continuation {
            if !seen_continuations.insert(token.clone()) {
                break;
            }
            let response = self
                .yt
                .session
                .post_innertube_client("YTMUSIC", "/browse", json!({ "continuation": token }))
                .await?;
            let raw: Value = response.json().await?;
            let (page_tracks, next) = parse_music_playlist_page(&raw);
            tracks.extend(page_tracks);
            continuation = next;
        }
        if tracks.is_empty() {
            return Err(innertube_rs::InnertubeError::Other(
                "Playlist has no playable tracks".to_owned(),
            ));
        }
        Ok(PlaylistPlayback { title, tracks })
    }

    pub async fn get_audio_url(&self, video_id: &str) -> innertube_rs::error::Result<String> {
        let info = self
            .playback
            .get_basic_info(
                video_id,
                Some(&GetVideoInfoOptions {
                    client: Some("VISIONOS".to_owned()),
                    ..Default::default()
                }),
            )
            .await?;
        info.get_stream_url(
            &FormatFilter {
                format_type: FormatType::AudioOnly,
                quality: QualityPreference::Highest,
                container: None,
            },
            &self.playback.player.decipherer,
        )
    }

    pub async fn get_audio_stream(
        &self,
        video_id: &str,
        sync_history: bool,
    ) -> innertube_rs::error::Result<AudioStreamInfo> {
        let stream_options = GetVideoInfoOptions {
            client: Some("VISIONOS".to_owned()),
            ..Default::default()
        };
        let info_request = self
            .playback
            .get_basic_info(video_id, Some(&stream_options));
        let tracking_request = async {
            if !sync_history {
                return None;
            }
            self.fetch_watch_tracking(video_id).await
        };
        let likes_request = self.get_like_count(video_id);
        let (info, tracking, likes) = tokio::join!(info_request, tracking_request, likes_request);
        let info = info?;
        let views = info
            .player_response
            .video_details
            .as_ref()
            .and_then(|details| details.view_count.as_deref())
            .and_then(parse_count);
        let url = info.get_stream_url(
            &FormatFilter {
                format_type: FormatType::AudioOnly,
                quality: QualityPreference::Highest,
                container: None,
            },
            &self.playback.player.decipherer,
        )?;
        Ok(AudioStreamInfo {
            url,
            views,
            likes: likes.unwrap_or_default(),
            tracking,
        })
    }

    /// Fetches the stats block a play needs, including the `atr` URL that the
    /// parsed player response does not expose.
    ///
    /// The request deliberately asks as `YTMUSIC`/WEB_REMIX with the current
    /// signature timestamp: without it Google answers `UNPLAYABLE` and omits
    /// `playbackTracking` entirely, which reads as a silent "history is off".
    async fn fetch_watch_tracking(&self, video_id: &str) -> Option<WatchTracking> {
        let signature_timestamp = self.yt.player.decipherer.signature_timestamp;
        let response = self
            .yt
            .session
            .post_innertube_client(
                "YTMUSIC",
                "/player",
                json!({
                    "videoId": video_id,
                    "contentCheckOk": true,
                    "racyCheckOk": true,
                    "playbackContext": {
                        "contentPlaybackContext": {
                            "html5Preference": "HTML5_PREF_WANTS",
                            "referer": format!("{MUSIC_ORIGIN}/watch?v={video_id}"),
                            "signatureTimestamp": signature_timestamp,
                        }
                    }
                }),
            )
            .await
            .ok()?;
        let value: Value = response.json().await.ok()?;
        let cpn = innertube_rs::utils::proto::generate_random_string(16);
        extract_tracking_json(&value, cpn)
    }

    pub async fn report_playback_start(
        &self,
        tracking: &WatchTracking,
    ) -> innertube_rs::error::Result<()> {
        let Some(url) = tracking.playback_url.as_deref() else {
            return Ok(());
        };
        self.ping_stats(url, &[("cpn", tracking.cpn.clone())])
            .await?;
        Ok(())
    }

    pub async fn report_watch_time(
        &self,
        tracking: &WatchTracking,
        position: f64,
        final_ping: bool,
    ) -> innertube_rs::error::Result<()> {
        let Some(url) = tracking.watchtime_url.as_deref() else {
            return Ok(());
        };
        self.ping_stats(url, &watch_time_params(&tracking.cpn, position, final_ping))
            .await?;
        Ok(())
    }

    /// The third ping of a real play: fired a few seconds in, it marks the
    /// playback as something that actually happened rather than merely started.
    pub async fn report_playback_atr(
        &self,
        tracking: &WatchTracking,
    ) -> innertube_rs::error::Result<()> {
        let Some(url) = tracking.atr_url.as_deref() else {
            return Ok(());
        };
        let url = build_atr_stats_url(url, &tracking.cpn)?;
        self.send_stats_ping(url).await?;
        Ok(())
    }

    /// Ping the YouTube Music videostats endpoint with account authentication.
    async fn ping_stats(
        &self,
        base_url: &str,
        params: &[(&str, String)],
    ) -> innertube_rs::error::Result<reqwest::Response> {
        let url = build_music_stats_url(base_url, &self.music_client_version, params)?;
        self.send_stats_ping(url).await
    }

    async fn send_stats_ping(&self, url: String) -> innertube_rs::error::Result<reqwest::Response> {
        let mut headers = self.yt.session.build_innertube_headers();
        self.yt
            .session
            .apply_auth_headers(&mut headers, false)
            .await?;
        let resp = self
            .yt
            .session
            .http_client
            .get(url)
            .headers(headers)
            .header("Origin", MUSIC_ORIGIN)
            .header("X-Origin", MUSIC_ORIGIN)
            .header("Referer", format!("{MUSIC_ORIGIN}/"))
            .header("X-Youtube-Client-Name", MUSIC_CLIENT_ID)
            .header("X-Youtube-Client-Version", &self.music_client_version)
            .send()
            .await
            .map_err(innertube_rs::InnertubeError::Network)?;
        Ok(resp)
    }

    async fn get_like_count(&self, video_id: &str) -> innertube_rs::error::Result<Option<u64>> {
        let response = self
            .yt
            .session
            .post_innertube("/next", json!({ "videoId": video_id }))
            .await?;
        let value: Value = response.json().await?;
        Ok(find_like_count(&value))
    }
}

/// innertube-rs 0.9 expects artist shelf titles under a nested header, while
/// the live WEB_REMIX response puts `Top songs` directly on
/// `musicShelfRenderer.title`. Preserve its header/card parsing and fill the
/// sections that would otherwise appear empty.
fn supplement_artist_page(raw: &Value, page: &mut MusicArtistPage) {
    let Some(sections) = raw
        .pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents")
        .and_then(Value::as_array)
    else {
        return;
    };
    for section in sections {
        let shelf = section
            .get("musicShelfRenderer")
            .or_else(|| section.get("musicCarouselShelfRenderer"))
            .unwrap_or(section);
        let title = artist_shelf_title(shelf).unwrap_or_default();
        if (title.eq_ignore_ascii_case("Songs") || title.eq_ignore_ascii_case("Top songs"))
            && page.top_songs.is_empty()
        {
            page.top_songs = parse_artist_tracks(shelf);
        } else if title.eq_ignore_ascii_case("Videos") && page.videos.is_empty() {
            page.videos = parse_artist_tracks(shelf);
        } else if title.eq_ignore_ascii_case("Featured on") && page.featured_on.is_empty() {
            page.featured_on = parse_artist_playlists(shelf);
        }
    }
}

/// Current album responses place their header inside the primary column rather
/// than at the root path consumed by innertube-rs 0.9.
fn supplement_album_page(raw: &Value, page: &mut MusicAlbumView) {
    let header = raw
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer")
        .or_else(|| {
            raw.pointer("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/musicResponsiveHeaderRenderer")
        });
    if let Some(header) = header {
        if page.title.is_empty() {
            page.title = header
                .pointer("/title/runs/0/text")
                .and_then(Value::as_str)
                .unwrap_or("Untitled Album")
                .to_owned();
        }
        if page.artist.is_none() {
            page.artist = header
                .pointer("/straplineTextOne/runs/0/text")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
        if page.year.is_none() {
            page.year = header
                .pointer("/subtitle/runs")
                .and_then(Value::as_array)
                .and_then(|runs| {
                    runs.iter()
                        .filter_map(|run| run.get("text").and_then(Value::as_str))
                        .find(|text| text.len() == 4 && text.chars().all(|c| c.is_ascii_digit()))
                })
                .map(ToOwned::to_owned);
        }
        if page.description.is_none() {
            page.description = header
                .pointer("/description/musicDescriptionShelfRenderer/description")
                .and_then(text_value);
        }
        if page.thumbnail.is_none() {
            page.thumbnail = header
                .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                .and_then(Value::as_array)
                .and_then(|thumbnails| {
                    thumbnails
                        .iter()
                        .max_by_key(|thumbnail| thumbnail["width"].as_u64().unwrap_or_default())
                })
                .and_then(|thumbnail| thumbnail.get("url"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
    }
    if let Some(shelf) = raw.pointer(
        "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0/musicShelfRenderer",
    ) {
        let tracks = parse_artist_tracks(shelf);
        if !tracks.is_empty() {
            page.tracks = tracks;
        }
    }
}

fn artist_shelf_title(shelf: &Value) -> Option<&str> {
    shelf
        .pointer("/title/runs/0/text")
        .or_else(|| shelf.pointer("/header/musicShelfHeaderRenderer/title/runs/0/text"))
        .or_else(|| {
            shelf.pointer("/header/musicCarouselShelfBasicHeaderRenderer/title/runs/0/text")
        })
        .and_then(Value::as_str)
}

fn parse_artist_tracks(shelf: &Value) -> Vec<MusicTrackItem> {
    Parser::parse_tree(shelf)
        .find_music_items()
        .into_iter()
        .filter_map(|item| {
            let video_id = item.id.clone().filter(|id| !id.is_empty())?;
            Some(MusicTrackItem {
                video_id,
                title: item.title.clone(),
                artists: item
                    .artists
                    .iter()
                    .map(|artist| MusicArtistRef {
                        name: artist.name.clone(),
                        browse_id: artist.id.clone(),
                    })
                    .collect(),
                album: item.album.clone().map(|title| MusicAlbumRef {
                    title,
                    browse_id: item.album_id.clone(),
                }),
                duration: item.duration.clone(),
                duration_ms: item.duration_ms,
                thumbnail: item.thumbnails.best_url().map(ToOwned::to_owned),
                is_explicit: item.is_explicit,
            })
        })
        .collect()
}

fn parse_artist_playlists(shelf: &Value) -> Vec<MusicPlaylistItem> {
    Parser::parse_tree(shelf)
        .iter()
        .filter_map(|node| {
            let YTNode::MusicCard(card) = node else {
                return None;
            };
            Some(MusicPlaylistItem {
                browse_id: card.id.clone()?,
                title: card.title.clone(),
                author: card.subtitle.clone(),
                track_count: None,
                thumbnail: card.thumbnails.best_url().map(ToOwned::to_owned),
            })
        })
        .collect()
}

fn parse_music_playlist_page(raw: &Value) -> (Vec<UpNextTrack>, Option<String>) {
    let shelf = find_music_playlist_shelf(raw).unwrap_or(raw);
    let parsed = Parser::parse_tree(shelf);
    let tracks = parsed
        .find_music_items()
        .into_iter()
        .filter_map(|item| {
            let video_id = item.id.clone().filter(|id| !id.is_empty())?;
            let artist = item
                .artists
                .iter()
                .map(|artist| artist.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Some(UpNextTrack {
                video_id,
                title: item.title.clone(),
                artist: if artist.is_empty() {
                    "Unknown artist".to_owned()
                } else {
                    artist
                },
                album: item.album.clone(),
                duration: item.duration.clone(),
                art_url: item.thumbnails.best_url().map(ToOwned::to_owned),
            })
        })
        .collect();
    (
        tracks,
        parsed
            .find_continuation_token()
            .or_else(|| find_continuation_token(shelf)),
    )
}

fn find_continuation_token(value: &Value) -> Option<String> {
    match value {
        Value::Object(object) => object
            .get("nextContinuationData")
            .and_then(|data| data.get("continuation"))
            .or_else(|| {
                object
                    .get("continuationCommand")
                    .and_then(|command| command.get("token"))
            })
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| object.values().find_map(find_continuation_token)),
        Value::Array(values) => values.iter().find_map(find_continuation_token),
        _ => None,
    }
}

fn find_music_playlist_shelf(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(object) => object
            .get("musicPlaylistShelfRenderer")
            .or_else(|| object.get("musicPlaylistShelfContinuation"))
            .or_else(|| object.values().find_map(find_music_playlist_shelf)),
        Value::Array(values) => values.iter().find_map(find_music_playlist_shelf),
        _ => None,
    }
}

fn find_music_playlist_title(value: &Value) -> Option<String> {
    match value {
        Value::Object(object) => {
            for key in ["musicDetailHeaderRenderer", "musicResponsiveHeaderRenderer"] {
                if let Some(header) = object.get(key)
                    && let Some(title) = header.get("title").and_then(text_value)
                {
                    return Some(title);
                }
            }
            object.values().find_map(find_music_playlist_title)
        }
        Value::Array(values) => values.iter().find_map(find_music_playlist_title),
        _ => None,
    }
}

fn up_next_payload(video_id: &str, playlist_id: Option<&str>) -> Value {
    json!({
        "videoId": video_id,
        "playlistId": playlist_id
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("RDAMVM{video_id}")),
        "enablePersistentPlaylistPanel": true,
        "isAudioOnly": true,
        "tunerSettingValue": "AUTOMIX_SETTING_NORMAL",
    })
}

fn parse_home_response(raw: &Value) -> innertube_rs::error::Result<YTMusicHomeFeed> {
    let feed = innertube_rs::endpoints::music::parse_music_home_response(raw)?;
    let mut play_targets = Vec::new();
    collect_home_play_targets(raw, &mut play_targets);
    Ok(YTMusicHomeFeed { feed, play_targets })
}

fn collect_home_play_targets(value: &Value, targets: &mut Vec<HomePlayTarget>) {
    match value {
        Value::Object(object) => {
            if let Some(renderer) = object.get("musicTwoRowItemRenderer")
                && let Some(target) = parse_home_play_target(renderer)
            {
                targets.push(target);
            }
            for child in object.values() {
                collect_home_play_targets(child, targets);
            }
        }
        Value::Array(values) => {
            for child in values {
                collect_home_play_targets(child, targets);
            }
        }
        _ => {}
    }
}

fn parse_home_play_target(renderer: &Value) -> Option<HomePlayTarget> {
    let navigation = renderer.get("navigationEndpoint")?;
    let item_id = navigation
        .pointer("/browseEndpoint/browseId")
        .or_else(|| navigation.pointer("/watchEndpoint/videoId"))
        .or_else(|| navigation.pointer("/watchPlaylistEndpoint/playlistId"))
        .and_then(Value::as_str)?;
    let play_navigation = renderer
        .pointer(
            "/overlay/musicItemThumbnailOverlayRenderer/content/musicPlayButtonRenderer/playNavigationEndpoint",
        )
        .unwrap_or(navigation);
    let watch_endpoint = play_navigation
        .get("watchEndpoint")
        .or_else(|| play_navigation.pointer("/commandExecutorCommand/commands/0/watchEndpoint"))?;
    let video_id = watch_endpoint
        .get("videoId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let playlist_id = watch_endpoint
        .get("playlistId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    if video_id.is_none() && playlist_id.is_none() {
        return None;
    }
    let title = renderer
        .pointer("/title/runs/0/text")
        .or_else(|| renderer.pointer("/title/simpleText"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Some(HomePlayTarget {
        item_id: item_id.to_owned(),
        title,
        video_id,
        playlist_id,
    })
}

async fn fetch_music_client_version(
    client: &reqwest::Client,
) -> innertube_rs::error::Result<String> {
    let response = client
        .get(format!("{MUSIC_ORIGIN}/sw.js_data"))
        .send()
        .await
        .map_err(innertube_rs::InnertubeError::Network)?;
    if !response.status().is_success() {
        return Err(innertube_rs::InnertubeError::Api {
            status: response.status().to_string(),
            message: "Failed to retrieve YouTube Music client version".to_owned(),
        });
    }
    let body = response
        .text()
        .await
        .map_err(innertube_rs::InnertubeError::Network)?;
    parse_music_client_version(&body).ok_or_else(|| {
        innertube_rs::InnertubeError::Other(
            "YouTube Music service worker data has no client version".to_owned(),
        )
    })
}

fn parse_music_client_version(data: &str) -> Option<String> {
    data.as_bytes().windows(16).find_map(|candidate| {
        let valid = candidate[0] == b'1'
            && candidate[1] == b'.'
            && candidate[10] == b'.'
            && candidate[13] == b'.'
            && candidate
                .iter()
                .enumerate()
                .all(|(index, byte)| matches!(index, 1 | 10 | 13) || byte.is_ascii_digit());
        valid.then(|| String::from_utf8_lossy(candidate).into_owned())
    })
}

fn build_music_stats_url(
    base_url: &str,
    client_version: &str,
    params: &[(&str, String)],
) -> innertube_rs::error::Result<String> {
    let music_url = if let Some(rest) = base_url.strip_prefix("https://s.youtube.com/") {
        format!("https://music.youtube.com/{rest}")
    } else if base_url.starts_with("https://music.youtube.com/") {
        base_url.to_owned()
    } else {
        return Err(innertube_rs::InnertubeError::Format(
            "Invalid YouTube Music stats host".to_owned(),
        ));
    };
    let Some((base, query)) = music_url.split_once('?') else {
        return Err(innertube_rs::InnertubeError::Format(
            "Invalid stats URL: missing query string".to_owned(),
        ));
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in query.split('&') {
        let Some((key, value)) = part.split_once('=') else {
            pairs.push((part.to_owned(), String::new()));
            continue;
        };
        pairs.push((key.to_owned(), value.to_owned()));
    }
    set_query_param(&mut pairs, "ver", "2".to_owned());
    set_query_param(&mut pairs, "c", "web_remix".to_owned());
    set_query_param(&mut pairs, "cbrver", client_version.to_owned());
    set_query_param(&mut pairs, "cver", client_version.to_owned());
    for (key, value) in params {
        set_query_param(&mut pairs, key, value.clone());
    }
    let query = pairs
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    Ok(format!("{base}?{query}"))
}

/// `atrUrl` already carries the real client's parameters and host. Unlike the
/// playback and watchtime endpoints, it is sent as-is with only the play's
/// nonce added.
fn build_atr_stats_url(base_url: &str, cpn: &str) -> innertube_rs::error::Result<String> {
    if !base_url.starts_with("https://s.youtube.com/")
        && !base_url.starts_with("https://music.youtube.com/")
    {
        return Err(innertube_rs::InnertubeError::Format(
            "Invalid YouTube Music atr stats host".to_owned(),
        ));
    }
    let separator = if base_url.contains('?') { '&' } else { '?' };
    Ok(format!("{base_url}{separator}cpn={cpn}"))
}

fn set_query_param(pairs: &mut Vec<(String, String)>, name: &str, value: String) {
    for (k, v) in &mut *pairs {
        if *k == name {
            *k = name.to_owned();
            *v = value;
            return;
        }
    }
    pairs.push((name.to_owned(), value));
}

/// The watchtime ping's parameters.
///
/// `st`/`et` bound the watched *segment*, not the playhead. Sending
/// `st == et == position` describes a zero-length segment, so YouTube records
/// the play as nothing watched: the live "now playing" entry moves on, but no
/// history row is committed. A real client reports `[0, position]`, keeps `cmt`
/// as the playhead, and closes the play with `final=1`.
fn watch_time_params(cpn: &str, position: f64, final_ping: bool) -> Vec<(&'static str, String)> {
    let position = position.max(0.0);
    let watched_to = format!("{position:.3}");
    let mut params = vec![
        ("cpn", cpn.to_owned()),
        ("st", "0".to_owned()),
        ("et", watched_to.clone()),
        ("cmt", watched_to),
        (
            "state",
            if final_ping { "paused" } else { "playing" }.to_owned(),
        ),
    ];
    if final_ping {
        params.push(("final", "1".to_owned()));
    }
    params
}

/// Reads the `playbackTracking` block out of a raw `/player` response.
///
/// The raw response is used instead of the parsed `VideoInfo` because the
/// parsed tracking type omits `atrUrl`, and without the atr ping YouTube treats
/// a play as "started" rather than "watched".
fn extract_tracking_json(value: &Value, cpn: String) -> Option<WatchTracking> {
    let tracking = value.get("playbackTracking")?;
    let base_url = |key: &str| {
        tracking
            .get(key)
            .and_then(|entry| entry.get("baseUrl"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    };
    // A play with no playback URL cannot register at all, so treat it as no
    // tracking rather than handing the caller a half-usable block.
    let playback_url = base_url("videostatsPlaybackUrl")?;
    Some(WatchTracking {
        cpn,
        playback_url: Some(playback_url),
        watchtime_url: base_url("videostatsWatchtimeUrl"),
        atr_url: base_url("atrUrl"),
        atr_after_seconds: tracking
            .get("atrUrl")
            .and_then(|entry| entry.get("elapsedMediaTimeSeconds"))
            .and_then(Value::as_f64)
            .unwrap_or(5.0),
    })
}

fn up_next_queue(
    panel: innertube_rs::PlaylistPanelNode,
    current_video_id: &str,
    extras: Vec<PanelExtras>,
) -> UpNextQueue {
    let current_index = panel
        .items
        .iter()
        .position(|item| item.selected)
        .or_else(|| {
            panel
                .items
                .iter()
                .position(|item| item.id == current_video_id)
        })
        .unwrap_or_default();
    let tracks = panel
        .items
        .into_iter()
        .zip(extras)
        .map(|(item, extra)| UpNextTrack {
            video_id: item.id,
            title: item.title,
            artist: extra.artist.unwrap_or(item.author.unwrap_or_default()),
            album: extra.album,
            duration: item.duration,
            art_url: extra.art_url,
        })
        .collect();
    UpNextQueue {
        tracks,
        current_index,
    }
}

fn parse_panel_extras(panel: &Value) -> Vec<PanelExtras> {
    let Some(contents) = panel.get("contents").and_then(Value::as_array) else {
        return Vec::new();
    };
    contents
        .iter()
        .map(|item| {
            let renderer = item.get("playlistPanelVideoRenderer");
            let artist = renderer
                .and_then(|renderer| renderer.pointer("/longBylineText/runs/0/text"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let album = renderer
                .and_then(|renderer| renderer.pointer("/longBylineText/runs"))
                .and_then(Value::as_array)
                .and_then(|runs| {
                    runs.iter().find(|run| {
                        run.pointer(
                            "/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType",
                        )
                        .and_then(Value::as_str)
                        == Some("MUSIC_PAGE_TYPE_ALBUM")
                    })
                })
                .and_then(|run| run.get("text"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let art_url = renderer
                .and_then(|renderer| {
                    renderer
                        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
                        .or_else(|| {
                            renderer.pointer("/thumbnailRenderer/musicThumbnailRenderer/thumbnail/thumbnails")
                        })
                        .or_else(|| renderer.get("thumbnail").and_then(|t| t.get("thumbnails")))
                })
                .and_then(Value::as_array)
                .and_then(|list| {
                    list.iter()
                        .max_by_key(|thumbnail| thumbnail["width"].as_u64().unwrap_or(0))
                })
                .and_then(|thumbnail| thumbnail["url"].as_str())
                .map(str::to_owned);
            PanelExtras {
                artist,
                album,
                art_url,
            }
        })
        .collect()
}

fn find_playlist_panel(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(object) => object
            .get("playlistPanelRenderer")
            .or_else(|| object.values().find_map(find_playlist_panel)),
        Value::Array(values) => values.iter().find_map(find_playlist_panel),
        _ => None,
    }
}

fn parse_search_top_result(value: &Value) -> Option<MusicSearchTopResult> {
    let card = find_music_card(value)?;
    let title = card.get("title").and_then(text_value)?;
    let subtitle_runs = card.pointer("/subtitle/runs").and_then(Value::as_array);
    let kind = subtitle_runs
        .and_then(|runs| runs.first())
        .and_then(|run| run.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("Top result")
        .to_owned();
    let artists = subtitle_runs
        .into_iter()
        .flatten()
        .filter(|run| {
            run.pointer(
                "/navigationEndpoint/browseEndpoint/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType",
            )
            .and_then(Value::as_str)
                == Some("MUSIC_PAGE_TYPE_ARTIST")
        })
        .filter_map(|run| run.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(", ");
    let detail = if artists.is_empty() {
        subtitle_runs
            .into_iter()
            .flatten()
            .filter_map(|run| run.get("text").and_then(Value::as_str))
            .filter(|text| {
                *text != kind
                    && !text.contains('•')
                    && !text
                        .split(':')
                        .all(|part| part.chars().all(|character| character.is_ascii_digit()))
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        artists
    };
    let video_id = card
        .pointer("/onTap/watchEndpoint/videoId")
        .or_else(|| card.pointer("/buttons/0/buttonRenderer/command/watchEndpoint/videoId"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let browse_id = card
        .pointer("/onTap/browseEndpoint/browseId")
        .or_else(|| card.pointer("/buttons/0/buttonRenderer/command/browseEndpoint/browseId"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let art_url = card
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbnails| {
            thumbnails
                .iter()
                .max_by_key(|thumbnail| thumbnail["width"].as_u64().unwrap_or_default())
        })
        .and_then(|thumbnail| thumbnail.get("url"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(MusicSearchTopResult {
        kind,
        title,
        detail,
        video_id,
        browse_id,
        art_url,
    })
}

fn find_music_card(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(object) => object
            .get("musicCardShelfRenderer")
            .or_else(|| object.values().find_map(find_music_card)),
        Value::Array(values) => values.iter().find_map(find_music_card),
        _ => None,
    }
}

fn parse_search_playlists(value: &Value) -> Vec<innertube_rs::MusicPlaylistItem> {
    let mut playlists = Vec::new();
    collect_search_playlists(value, &mut playlists);
    playlists
}

fn collect_search_playlists(value: &Value, playlists: &mut Vec<innertube_rs::MusicPlaylistItem>) {
    match value {
        Value::Object(object) => {
            if let Some(renderer) = object.get("musicResponsiveListItemRenderer")
                && let Some(playlist) = parse_search_playlist(renderer)
                && !playlists
                    .iter()
                    .any(|existing| existing.browse_id == playlist.browse_id)
            {
                playlists.push(playlist);
            }
            for child in object.values() {
                collect_search_playlists(child, playlists);
            }
        }
        Value::Array(values) => {
            for child in values {
                collect_search_playlists(child, playlists);
            }
        }
        _ => {}
    }
}

fn parse_search_playlist(renderer: &Value) -> Option<innertube_rs::MusicPlaylistItem> {
    let title_run =
        renderer.pointer("/flexColumns/0/musicResponsiveListItemFlexColumnRenderer/text/runs/0")?;
    let browse = renderer
        .pointer("/navigationEndpoint/browseEndpoint")
        .or_else(|| title_run.pointer("/navigationEndpoint/browseEndpoint"))?;
    let page_type = browse
        .pointer("/browseEndpointContextSupportedConfigs/browseEndpointContextMusicConfig/pageType")
        .and_then(Value::as_str);
    if page_type != Some("MUSIC_PAGE_TYPE_PLAYLIST") {
        return None;
    }
    let browse_id = browse.get("browseId").and_then(Value::as_str)?.to_owned();
    let title = title_run.get("text").and_then(Value::as_str)?.to_owned();
    let detail = renderer
        .pointer("/flexColumns/1/musicResponsiveListItemFlexColumnRenderer/text")
        .and_then(text_value);
    let author = detail.as_deref().and_then(|detail| {
        detail
            .split('•')
            .map(str::trim)
            .find(|part| !part.is_empty() && *part != "Playlist" && !part.contains("songs"))
            .map(ToOwned::to_owned)
    });
    let thumbnail = renderer
        .pointer("/thumbnail/musicThumbnailRenderer/thumbnail/thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbnails| {
            thumbnails
                .iter()
                .max_by_key(|thumbnail| thumbnail["width"].as_u64().unwrap_or_default())
        })
        .and_then(|thumbnail| thumbnail.get("url"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Some(innertube_rs::MusicPlaylistItem {
        browse_id,
        title,
        author,
        track_count: None,
        thumbnail,
    })
}

fn parse_account_identity(value: &Value) -> Option<AccountIdentity> {
    let account = find_account_item(value, true).or_else(|| find_account_item(value, false))?;
    let display_name = account.get("accountName").and_then(text_value)?;
    let username = account.get("channelHandle").and_then(text_value);
    Some(AccountIdentity {
        display_name,
        username,
    })
}

fn find_account_item(
    value: &Value,
    selected_only: bool,
) -> Option<&serde_json::Map<String, Value>> {
    match value {
        Value::Object(object) => {
            if let Some(account) = object.get("accountItemRenderer").and_then(Value::as_object)
                && (!selected_only
                    || account.get("isSelected").and_then(Value::as_bool) == Some(true))
            {
                return Some(account);
            }
            object
                .values()
                .find_map(|value| find_account_item(value, selected_only))
        }
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_account_item(value, selected_only)),
        _ => None,
    }
}

fn text_value(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(ToOwned::to_owned)
        .or_else(|| {
            value
                .get("simpleText")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            value
                .get("runs")
                .and_then(Value::as_array)
                .map(|runs| {
                    runs.iter()
                        .filter_map(|run| run.get("text").and_then(Value::as_str))
                        .collect::<String>()
                })
                .filter(|text| !text.is_empty())
        })
        .filter(|text| !text.trim().is_empty())
}

fn find_like_count(value: &Value) -> Option<u64> {
    match value {
        Value::Object(object) => {
            if object.get("accessibilityId").and_then(Value::as_str) == Some("id.video.like.button")
                && let Some(count) = object
                    .get("accessibilityText")
                    .and_then(Value::as_str)
                    .and_then(parse_count)
            {
                return Some(count);
            }
            object.values().find_map(find_like_count)
        }
        Value::Array(values) => values.iter().find_map(find_like_count),
        _ => None,
    }
}

fn parse_count(value: &str) -> Option<u64> {
    let digits = value
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supplements_directly_titled_artist_song_shelf() {
        let response = json!({
            "contents": {
                "singleColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicShelfRenderer": {
                                            "title": { "runs": [{ "text": "Top songs" }] },
                                            "contents": [{
                                                "musicResponsiveListItemRenderer": {
                                                    "playlistItemData": { "videoId": "song-id" },
                                                    "flexColumns": [
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": { "runs": [{ "text": "Midnight" }] }
                                                            }
                                                        },
                                                        {
                                                            "musicResponsiveListItemFlexColumnRenderer": {
                                                                "text": {
                                                                    "runs": [
                                                                        {
                                                                            "text": "Neon Sage",
                                                                            "navigationEndpoint": {
                                                                                "browseEndpoint": { "browseId": "UCartist" }
                                                                            }
                                                                        },
                                                                        { "text": " • " },
                                                                        { "text": "3:45" }
                                                                    ]
                                                                }
                                                            }
                                                        }
                                                    ]
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let mut page = MusicArtistPage::default();

        supplement_artist_page(&response, &mut page);

        assert_eq!(page.top_songs.len(), 1);
        assert_eq!(page.top_songs[0].video_id, "song-id");
        assert_eq!(page.top_songs[0].title, "Midnight");
        assert_eq!(page.top_songs[0].artists[0].name, "Neon Sage");
        assert_eq!(page.top_songs[0].duration.as_deref(), Some("3:45"));
    }

    #[test]
    fn supplements_nested_album_header() {
        let response = json!({
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicResponsiveHeaderRenderer": {
                                            "title": { "runs": [{ "text": "After Dark" }] },
                                            "straplineTextOne": {
                                                "runs": [{ "text": "Neon Sage" }]
                                            },
                                            "subtitle": {
                                                "runs": [
                                                    { "text": "Album" },
                                                    { "text": " • " },
                                                    { "text": "2026" }
                                                ]
                                            },
                                            "description": {
                                                "musicDescriptionShelfRenderer": {
                                                    "description": {
                                                        "runs": [{ "text": "Debut album" }]
                                                    }
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });
        let mut page = MusicAlbumView::default();

        supplement_album_page(&response, &mut page);

        assert_eq!(page.title, "After Dark");
        assert_eq!(page.artist.as_deref(), Some("Neon Sage"));
        assert_eq!(page.year.as_deref(), Some("2026"));
        assert_eq!(page.description.as_deref(), Some("Debut album"));
    }

    #[test]
    fn preserves_playable_playlist_order() {
        let response = json!({
            "musicPlaylistShelfRenderer": {
                "contents": [
                    music_playlist_item(Some("first")),
                    music_playlist_item(None),
                    music_playlist_item(Some("last"))
                ],
                "continuations": [{
                    "nextContinuationData": { "continuation": "next-page" }
                }]
            }
        });
        let (tracks, continuation) = parse_music_playlist_page(&response);

        assert_eq!(
            tracks
                .iter()
                .map(|track| track.video_id.as_str())
                .collect::<Vec<_>>(),
            ["first", "last"]
        );
        assert_eq!(continuation.as_deref(), Some("next-page"));
    }

    fn music_playlist_item(video_id: Option<&str>) -> Value {
        json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": { "videoId": video_id },
                "flexColumns": [
                    {
                        "musicResponsiveListItemFlexColumnRenderer": {
                            "text": { "runs": [{ "text": video_id.unwrap_or("Unavailable") }] }
                        }
                    },
                    {
                        "musicResponsiveListItemFlexColumnRenderer": {
                            "text": { "runs": [{
                                "text": "Artist",
                                "navigationEndpoint": { "browseEndpoint": { "browseId": "UCartist" } }
                            }] }
                        }
                    }
                ]
            }
        })
    }

    #[test]
    fn extracts_playlist_browse_id_instead_of_seed_video_id() {
        let response = json!({
            "musicResponsiveListItemRenderer": {
                "playlistItemData": { "videoId": "seed-video" },
                "navigationEndpoint": {
                    "browseEndpoint": {
                        "browseId": "VLPLfocus",
                        "browseEndpointContextSupportedConfigs": {
                            "browseEndpointContextMusicConfig": {
                                "pageType": "MUSIC_PAGE_TYPE_PLAYLIST"
                            }
                        }
                    }
                },
                "flexColumns": [
                    {
                        "musicResponsiveListItemFlexColumnRenderer": {
                            "text": { "runs": [{
                                "text": "Focus Mix"
                            }] }
                        }
                    },
                    {
                        "musicResponsiveListItemFlexColumnRenderer": {
                            "text": { "runs": [{ "text": "Playlist • YouTube Music • 50 songs" }] }
                        }
                    }
                ]
            }
        });

        let playlists = parse_search_playlists(&response);

        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].browse_id, "VLPLfocus");
        assert_eq!(playlists[0].title, "Focus Mix");
    }

    #[test]
    fn extracts_play_target_from_home_card() {
        let response = json!({
            "contents": {
                "singleColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "sectionListRenderer": {
                                    "contents": [{
                                        "musicCarouselShelfRenderer": {
                                            "header": {
                                                "musicCarouselShelfBasicHeaderRenderer": {
                                                    "title": { "runs": [{ "text": "Listen again" }] }
                                                }
                                            },
                                            "contents": [{
                                                "musicTwoRowItemRenderer": {
                                                    "title": { "runs": [{ "text": "Wala Man Sa'yo Ang Lahat" }] },
                                                    "subtitle": { "runs": [
                                                        { "text": "Song" },
                                                        { "text": " • " },
                                                        { "text": "Myrus" }
                                                    ] },
                                                    "navigationEndpoint": {
                                                        "watchEndpoint": {
                                                            "videoId": "8i_VTKjtRkk",
                                                            "playlistId": "RDAMVM8i_VTKjtRkk"
                                                        }
                                                    },
                                                    "thumbnailRenderer": {
                                                        "musicThumbnailRenderer": {
                                                            "thumbnail": {
                                                                "thumbnails": [{ "url": "https://example.com/art.jpg" }]
                                                            }
                                                        }
                                                    },
                                                    "overlay": {
                                                        "musicItemThumbnailOverlayRenderer": {
                                                            "content": {
                                                                "musicPlayButtonRenderer": {
                                                                    "playNavigationEndpoint": {
                                                                        "watchEndpoint": {
                                                                            "videoId": "8i_VTKjtRkk",
                                                                            "playlistId": "RDAMVM8i_VTKjtRkk"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }]
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let feed = parse_home_response(&response).expect("home response should parse");
        let target = feed
            .play_targets
            .first()
            .expect("Listen Again card should be playable");

        assert_eq!(target.video_id.as_deref(), Some("8i_VTKjtRkk"));
        assert_eq!(target.playlist_id.as_deref(), Some("RDAMVM8i_VTKjtRkk"));
    }

    #[test]
    fn uses_home_cards_playlist_context_for_up_next() {
        let payload = up_next_payload("8i_VTKjtRkk", Some("RDAMVM8i_VTKjtRkk"));

        assert_eq!(payload["videoId"], "8i_VTKjtRkk");
        assert_eq!(payload["playlistId"], "RDAMVM8i_VTKjtRkk");
    }

    #[test]
    fn extracts_like_count_from_accessibility_text() {
        let response = json!({
            "buttonViewModel": {
                "accessibilityId": "id.video.like.button",
                "accessibilityText": "like this video along with 150,881 other people"
            }
        });

        assert_eq!(find_like_count(&response), Some(150_881));
    }

    #[test]
    fn extracts_selected_account_name_and_handle() {
        let response = json!({
            "contents": [
                {
                    "accountItemRenderer": {
                        "accountName": { "simpleText": "Other Account" },
                        "channelHandle": { "simpleText": "@other" },
                        "isSelected": false
                    }
                },
                {
                    "accountItemRenderer": {
                        "accountName": { "runs": [{ "text": "Display Name" }] },
                        "channelHandle": { "runs": [{ "text": "@username" }] },
                        "isSelected": true
                    }
                }
            ]
        });

        let identity = parse_account_identity(&response).expect("selected account should parse");
        assert_eq!(identity.display_name, "Display Name");
        assert_eq!(identity.username.as_deref(), Some("@username"));
    }

    #[test]
    fn accepts_account_without_handle() {
        let response = json!({
            "accountItemRenderer": {
                "accountName": { "simpleText": "Display Name" },
                "isSelected": true
            }
        });

        let identity = parse_account_identity(&response).expect("account should parse");
        assert_eq!(identity.display_name, "Display Name");
        assert_eq!(identity.username, None);
    }

    #[test]
    fn maps_automix_queue_and_selected_track() {
        let panel = innertube_rs::PlaylistPanelNode {
            title: "Up next".to_owned(),
            playlist_id: Some("RDAMVM".to_owned()),
            num_videos_text: Some("2 songs".to_owned()),
            items: vec![
                innertube_rs::PlaylistPanelVideoNode {
                    id: "first".to_owned(),
                    title: "First".to_owned(),
                    author: Some("Artist One".to_owned()),
                    duration: Some("3:10".to_owned()),
                    selected: false,
                },
                innertube_rs::PlaylistPanelVideoNode {
                    id: "current".to_owned(),
                    title: "Current".to_owned(),
                    author: Some("Artist Two".to_owned()),
                    duration: Some("4:20".to_owned()),
                    selected: true,
                },
            ],
        };

        let extras = vec![
            PanelExtras {
                artist: Some("Artist One".to_owned()),
                album: Some("Album One".to_owned()),
                art_url: Some("https://example.com/one.jpg".to_owned()),
            },
            PanelExtras {
                artist: Some("Artist Two".to_owned()),
                album: None,
                art_url: None,
            },
        ];

        let queue = up_next_queue(panel, "current", extras);
        assert_eq!(queue.current_index, 1);
        assert_eq!(queue.tracks.len(), 2);
        assert_eq!(queue.tracks[1].title, "Current");
        assert_eq!(queue.tracks[1].duration.as_deref(), Some("4:20"));
        assert_eq!(queue.tracks[0].artist, "Artist One");
        assert_eq!(queue.tracks[0].album.as_deref(), Some("Album One"));
        assert_eq!(
            queue.tracks[0].art_url.as_deref(),
            Some("https://example.com/one.jpg")
        );
    }

    #[test]
    fn builds_music_stats_url_with_live_client_identity() {
        let base = "https://s.youtube.com/api/stats/watchtime?cl=982807685&docid=dQw4w9WgXcQ&vm=signed&el=shorts";
        let url = build_music_stats_url(
            base,
            "1.20260915.14.00",
            &[
                ("cpn", "cpn-1234".to_owned()),
                ("vm", "replaced".to_owned()),
            ],
        )
        .expect("stats URL should be valid");

        assert!(url.starts_with("https://music.youtube.com/api/stats/watchtime?"));
        assert!(
            url.contains("&docid=dQw4w9WgXcQ"),
            "signed base params must survive"
        );
        assert!(
            url.contains("&vm=replaced"),
            "existing param should be overwritten in place"
        );
        assert!(
            url.contains("&el=shorts"),
            "base params should be preserved"
        );
        assert!(url.contains("&ver=2"), "ver should be added");
        assert!(url.contains("&c=web_remix"), "Music client should be set");
        assert!(
            url.contains("&cbrver=1.20260915.14.00"),
            "browser version should use the live Music version"
        );
        assert!(
            url.contains("&cver=1.20260915.14.00"),
            "client version should use the live Music version"
        );
        assert!(url.contains("&cpn=cpn-1234"), "cpn should be added");
        assert_eq!(
            url.chars().filter(|c| *c == '?').count(),
            1,
            "exactly one query separator"
        );
    }

    #[test]
    fn extracts_music_client_version_from_service_worker_data() {
        let data = r#")]}'\n[[[\"foo\",\"1.20260915.14.00\",\"bar\"]]]"#;

        assert_eq!(
            parse_music_client_version(data).as_deref(),
            Some("1.20260915.14.00")
        );
        assert_eq!(parse_music_client_version("no version here"), None);
    }

    #[test]
    fn extracts_playable_top_result_from_music_card() {
        let response = json!({
            "contents": {
                "musicCardShelfRenderer": {
                    "thumbnail": {
                        "musicThumbnailRenderer": {
                            "thumbnail": {
                                "thumbnails": [
                                    { "url": "https://example.com/small.jpg" },
                                    { "url": "https://example.com/large.jpg" }
                                ]
                            }
                        }
                    },
                    "title": { "runs": [{ "text": "Ganda Mo" }] },
                    "subtitle": {
                        "runs": [
                            { "text": "Song" },
                            { "text": " • " },
                            {
                                "text": "Cue C",
                                "navigationEndpoint": {
                                    "browseEndpoint": {
                                        "browseId": "UCartist",
                                        "browseEndpointContextSupportedConfigs": {
                                            "browseEndpointContextMusicConfig": {
                                                "pageType": "MUSIC_PAGE_TYPE_ARTIST"
                                            }
                                        }
                                    }
                                }
                            },
                            { "text": " • " },
                            { "text": "4:46" }
                        ]
                    },
                    "onTap": { "watchEndpoint": { "videoId": "0RloTSfzlyo" } }
                }
            }
        });

        let top = parse_search_top_result(&response).expect("top result should parse");

        assert_eq!(top.kind, "Song");
        assert_eq!(top.title, "Ganda Mo");
        assert_eq!(top.detail, "Cue C");
        assert_eq!(top.video_id.as_deref(), Some("0RloTSfzlyo"));
        assert_eq!(
            top.art_url.as_deref(),
            Some("https://example.com/large.jpg")
        );
    }

    #[test]
    fn extracts_watch_tracking_from_raw_player_response() {
        let value = json!({
            "playbackTracking": {
                "videostatsPlaybackUrl": {
                    "baseUrl": "https://s.youtube.com/api/stats/playback?key=abc"
                },
                "videostatsWatchtimeUrl": {
                    "baseUrl": "https://s.youtube.com/api/stats/watchtime?key=abc"
                },
                "atrUrl": {
                    "baseUrl": "https://s.youtube.com/api/stats/atr?key=abc",
                    "elapsedMediaTimeSeconds": 7
                }
            }
        });

        let tracking = extract_tracking_json(&value, "cpn-1234".to_owned())
            .expect("tracking should be parsed");
        assert_eq!(tracking.cpn, "cpn-1234");
        assert_eq!(
            tracking.playback_url.as_deref(),
            Some("https://s.youtube.com/api/stats/playback?key=abc")
        );
        assert_eq!(
            tracking.watchtime_url.as_deref(),
            Some("https://s.youtube.com/api/stats/watchtime?key=abc")
        );
        assert_eq!(
            tracking.atr_url.as_deref(),
            Some("https://s.youtube.com/api/stats/atr?key=abc")
        );
        assert_eq!(tracking.atr_after_seconds, 7.0);
    }

    #[test]
    fn defaults_atr_delay_when_the_response_omits_it() {
        let value = json!({
            "playbackTracking": {
                "videostatsPlaybackUrl": {
                    "baseUrl": "https://s.youtube.com/api/stats/playback?key=abc"
                }
            }
        });

        let tracking = extract_tracking_json(&value, "cpn-1234".to_owned())
            .expect("tracking should be parsed");
        assert_eq!(tracking.atr_after_seconds, 5.0);
        assert_eq!(tracking.atr_url, None);
        assert_eq!(tracking.watchtime_url, None);
    }

    #[test]
    fn watchtime_reports_the_whole_watched_segment() {
        let params = watch_time_params("cpn-1234", 42.5, false);
        let param = |name: &str| {
            params
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_str())
        };

        assert_eq!(param("cpn"), Some("cpn-1234"));
        assert_eq!(param("st"), Some("0"), "segment must start at zero");
        assert_eq!(param("et"), Some("42.500"), "segment must end at playhead");
        assert_eq!(param("cmt"), Some("42.500"), "playhead must be reported");
        assert_eq!(param("state"), Some("playing"));
        assert_eq!(param("final"), None);
    }

    #[test]
    fn final_watchtime_closes_the_play() {
        let params = watch_time_params("cpn-1234", 180.0, true);
        let param = |name: &str| {
            params
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_str())
        };

        assert_eq!(param("state"), Some("paused"));
        assert_eq!(param("final"), Some("1"));
        assert_eq!(param("et"), Some("180.000"));
    }

    #[test]
    fn watchtime_clamps_negative_positions_to_zero() {
        let params = watch_time_params("cpn-1234", -3.0, false);
        let param = |name: &str| {
            params
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.as_str())
        };

        assert_eq!(param("st"), Some("0"));
        assert_eq!(param("et"), Some("0.000"));
        assert_eq!(param("cmt"), Some("0.000"));
    }

    #[test]
    fn atr_preserves_its_host_and_existing_parameters() {
        let url = build_atr_stats_url(
            "https://s.youtube.com/api/stats/atr?ver=2&c=WEB_REMIX",
            "cpn-1234",
        )
        .expect("atr URL should be valid");

        assert_eq!(
            url,
            "https://s.youtube.com/api/stats/atr?ver=2&c=WEB_REMIX&cpn=cpn-1234"
        );
    }

    #[test]
    fn returns_none_when_player_response_lacks_tracking() {
        let value = json!({
            "playabilityStatus": { "status": "UNPLAYABLE", "reason": "Video unavailable" }
        });

        assert_eq!(extract_tracking_json(&value, "cpn-1234".to_owned()), None);
    }

    #[test]
    fn extracts_square_art_and_album_from_panel_item() {
        let panel = json!({
            "contents": [
                {
                    "playlistPanelVideoRenderer": {
                        "videoId": "abc",
                        "longBylineText": {
                            "runs": [
                                { "text": "Neon Sage" },
                                { "text": " • " },
                                {
                                    "text": "Dyosa",
                                    "navigationEndpoint": {
                                        "browseEndpoint": {
                                            "browseId": "MPREb_aUeEJBruyDC",
                                            "browseEndpointContextSupportedConfigs": {
                                                "browseEndpointContextMusicConfig": {
                                                    "pageType": "MUSIC_PAGE_TYPE_ALBUM"
                                                }
                                            }
                                        }
                                    }
                                },
                                { "text": " • " },
                                { "text": "2024" }
                            ]
                        },
                        "thumbnail": {
                            "musicThumbnailRenderer": {
                                "thumbnail": {
                                    "thumbnails": [
                                        { "url": "https://example.com/small.jpg", "width": 120, "height": 120 },
                                        { "url": "https://example.com/large.jpg", "width": 544, "height": 544 }
                                    ]
                                }
                            }
                        }
                    }
                }
            ]
        });

        let extras = parse_panel_extras(&panel);
        assert_eq!(extras.len(), 1);
        assert_eq!(extras[0].artist.as_deref(), Some("Neon Sage"));
        assert_eq!(extras[0].album.as_deref(), Some("Dyosa"));
        assert_eq!(
            extras[0].art_url.as_deref(),
            Some("https://example.com/large.jpg")
        );
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn loads_search_playlist_and_final_track_automix() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let results = client
            .search("lofi hip hop playlist")
            .await
            .expect("playlist search should load");
        let playlist = results
            .sections
            .playlists
            .first()
            .expect("search should return a playlist");
        let playback = client
            .get_playlist(&playlist.browse_id)
            .await
            .expect("playlist should load");
        let final_track = playback.tracks.last().expect("playlist should have tracks");
        let automix = client
            .get_up_next(&final_track.video_id, None)
            .await
            .expect("final track Automix should load");

        assert!(!playback.tracks[0].video_id.is_empty());
        assert_eq!(
            automix.tracks[automix.current_index].video_id,
            final_track.video_id
        );
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn preserves_play_targets_from_personalized_home() {
        let credentials = crate::config::Credentials::load()
            .expect("credentials should load")
            .expect("saved credentials are required");
        let client = YTMusic::new(Some(credentials.cookie().to_owned()))
            .await
            .expect("authenticated client should initialize");
        let feed = client.get_home().await.expect("home feed should load");
        let target = feed
            .play_targets
            .iter()
            .find(|target| target.title == "Wala Man Sa'yo Ang Lahat")
            .expect("Listen Again card should retain its play endpoint");

        assert_eq!(target.video_id.as_deref(), Some("8i_VTKjtRkk"));
        assert_eq!(target.playlist_id.as_deref(), Some("RDAMVM8i_VTKjtRkk"));

        let queue = client
            .get_up_next(
                target.video_id.as_deref().expect("card should have a seed"),
                target.playlist_id.as_deref(),
            )
            .await
            .expect("card queue should load");
        assert_eq!(queue.tracks[queue.current_index].video_id, "8i_VTKjtRkk");
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn loads_automix_without_authentication() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let queue = client
            .get_up_next("dQw4w9WgXcQ", None)
            .await
            .expect("anonymous Automix should load");

        assert!(queue.tracks.len() > 1);
        assert_eq!(queue.tracks[queue.current_index].video_id, "dQw4w9WgXcQ");
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn includes_main_music_search_result() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let results = client.search("ganda mo").await.expect("search should load");
        let top = results.top_result.expect("main result should parse");

        assert_eq!(top.title, "Ganda Mo");
        assert_eq!(top.video_id.as_deref(), Some("0RloTSfzlyo"));
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn extracts_square_art_and_album_from_live_automix() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let queue = client
            .get_up_next("LG5E5zeeWng", None)
            .await
            .expect("anonymous Automix should load");

        let current = &queue.tracks[queue.current_index];
        assert_eq!(current.video_id, "LG5E5zeeWng");
        assert_eq!(current.artist, "Neon Sage");
        assert_eq!(current.album.as_deref(), Some("Dyosa"));
        let art_url = current
            .art_url
            .as_deref()
            .expect("music art should be present");
        assert!(
            art_url.contains("yt3.googleusercontent.com"),
            "expected square yt3 art, got {art_url}"
        );
        assert!(
            art_url.contains("=w"),
            "expected sized square art, got {art_url}"
        );
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn extracts_album_after_artist_navigation_run() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let queue = client
            .get_up_next("dHdMAdh4Xgc", None)
            .await
            .expect("anonymous Automix should load");

        let current = &queue.tracks[queue.current_index];
        assert_eq!(current.video_id, "dHdMAdh4Xgc");
        assert_eq!(current.artist, "Clean Bandit");
        assert_eq!(current.album.as_deref(), Some("New Eyes"));
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn loads_artist_page_from_search_result() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let results = client
            .search("Clean Bandit")
            .await
            .expect("artist search should load");
        let browse_id = results
            .top_result
            .filter(|result| result.kind == "Artist")
            .and_then(|result| result.browse_id)
            .or_else(|| {
                results
                    .sections
                    .artists
                    .into_iter()
                    .find(|artist| artist.name == "Clean Bandit")
                    .map(|artist| artist.browse_id)
            })
            .expect("search should return the artist");
        let page = client
            .get_artist(&browse_id)
            .await
            .expect("artist page should load");

        assert_eq!(page.name, "Clean Bandit");
        assert!(!page.top_songs.is_empty());
    }

    #[tokio::test]
    #[ignore = "live YouTube Music compatibility probe"]
    async fn loads_album_page_with_playable_tracks() {
        let client = YTMusic::new(None)
            .await
            .expect("anonymous client should initialize");
        let page = client
            .get_album("MPREb_RTEWzwCLDcY")
            .await
            .expect("album page should load");

        assert_eq!(page.title, "New Eyes");
        assert_eq!(page.artist.as_deref(), Some("Clean Bandit"));
        assert!(!page.tracks.is_empty());
        assert!(page.tracks.iter().all(|track| !track.video_id.is_empty()));
    }
}
