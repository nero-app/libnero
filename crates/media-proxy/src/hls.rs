use std::collections::HashMap;

use http::HeaderMap;
use http::header::CONTENT_TYPE;
use m3u8_rs::Playlist;
use url::Url;

#[derive(Default)]
pub(crate) struct HlsRegistry {
    tables: HashMap<String, HlsTable>,
}

impl HlsRegistry {
    pub(crate) fn table_mut(&mut self, resource_id: &str) -> &mut HlsTable {
        self.tables.entry(resource_id.to_owned()).or_default()
    }

    pub(crate) fn get(&self, resource_id: &str, entry_id: u64) -> Option<&Url> {
        self.tables.get(resource_id)?.get(entry_id)
    }

    pub(crate) fn contains(&self, resource_id: &str) -> bool {
        self.tables.contains_key(resource_id)
    }

    pub(crate) fn remove(&mut self, resource_id: &str) {
        self.tables.remove(resource_id);
    }
}

#[derive(Default)]
pub(crate) struct HlsTable {
    next_id: u64,
    by_id: HashMap<u64, Url>,
    by_url: HashMap<Url, u64>,
}

impl HlsTable {
    pub(crate) fn insert(&mut self, url: Url) -> u64 {
        if let Some(&id) = self.by_url.get(&url) {
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.by_id.insert(id, url.clone());
        self.by_url.insert(url, id);
        id
    }

    pub(crate) fn get(&self, id: u64) -> Option<&Url> {
        self.by_id.get(&id)
    }
}

pub(crate) fn is_hls_response(url: &Url, headers: &HeaderMap) -> bool {
    if let Some(content_type) = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if matches!(
            mime.as_str(),
            "application/vnd.apple.mpegurl"
                | "application/x-mpegurl"
                | "audio/mpegurl"
                | "audio/x-mpegurl"
        ) {
            return true;
        }
    }

    url.path()
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("m3u8"))
}

pub(crate) fn rewrite_playlist(
    content: &str,
    base_url: &Url,
    resource_id: &str,
    table: &mut HlsTable,
) -> String {
    let Ok(mut playlist) = m3u8_rs::parse_playlist_res(content.as_bytes()) else {
        tracing::warn!("failed to parse HLS playlist; returning original content");
        return content.to_owned();
    };

    match &mut playlist {
        Playlist::MasterPlaylist(master) => {
            for variant in &mut master.variants {
                rewrite_uri(&mut variant.uri, base_url, resource_id, "playlist", table);
            }
            for alternative in &mut master.alternatives {
                if let Some(uri) = &mut alternative.uri {
                    rewrite_uri(uri, base_url, resource_id, "playlist", table);
                }
            }
            for key in &mut master.session_key {
                if let Some(uri) = &mut key.0.uri {
                    rewrite_uri(uri, base_url, resource_id, "segment", table);
                }
            }
        }
        Playlist::MediaPlaylist(media) => {
            for segment in &mut media.segments {
                rewrite_uri(&mut segment.uri, base_url, resource_id, "segment", table);
                if let Some(key) = &mut segment.key
                    && let Some(uri) = &mut key.uri
                {
                    rewrite_uri(uri, base_url, resource_id, "segment", table);
                }
                if let Some(map) = &mut segment.map {
                    rewrite_uri(&mut map.uri, base_url, resource_id, "segment", table);
                }
            }
        }
    }

    let mut out = Vec::with_capacity(content.len());
    if playlist.write_to(&mut out).is_ok()
        && let Ok(text) = String::from_utf8(out)
    {
        return text;
    }

    content.to_owned()
}

fn rewrite_uri(
    uri: &mut String,
    base_url: &Url,
    resource_id: &str,
    kind: &str,
    table: &mut HlsTable,
) {
    if let Ok(resolved) = base_url.join(uri.trim()) {
        let id = table.insert(resolved);
        *uri = format!("/media/{resource_id}/hls/{kind}/{id}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_master_playlist_with_variants_and_media_tracks() {
        let playlist = "\
#EXTM3U
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Japanese\",URI=\"audio/jp.m3u8\"
#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"English\",URI=\"subs/en.m3u8\"
#EXT-X-STREAM-INF:BANDWIDTH=2500000,AUDIO=\"aud\",SUBTITLES=\"subs\"
video/1080p.m3u8
";
        let base = Url::parse("https://cdn.example.com/anime/ep1/master.m3u8").unwrap();
        let mut table = HlsTable::default();

        let rewritten = rewrite_playlist(playlist, &base, "playback", &mut table);

        assert!(rewritten.contains("/media/playback/hls/playlist/0"));
        assert!(rewritten.contains("/media/playback/hls/playlist/1"));
        assert!(rewritten.contains("/media/playback/hls/playlist/2"));
        assert_eq!(
            table.get(0).unwrap().as_str(),
            "https://cdn.example.com/anime/ep1/video/1080p.m3u8"
        );
        assert_eq!(
            table.get(1).unwrap().as_str(),
            "https://cdn.example.com/anime/ep1/audio/jp.m3u8"
        );
        assert_eq!(
            table.get(2).unwrap().as_str(),
            "https://cdn.example.com/anime/ep1/subs/en.m3u8"
        );
    }

    #[test]
    fn rewrites_media_playlist_with_map_key_and_segments() {
        let playlist = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-KEY:METHOD=AES-128,URI=\"https://keys.example.com/key.bin\"
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:6.0,
seg0.m4s
#EXTINF:6.0,
seg1.m4s
";
        let base = Url::parse("https://cdn.example.com/anime/ep1/video/1080p.m3u8").unwrap();
        let mut table = HlsTable::default();

        let rewritten = rewrite_playlist(playlist, &base, "playback", &mut table);

        assert!(rewritten.contains("URI=\"/media/playback/hls/segment/1\""));
        assert!(rewritten.contains("URI=\"/media/playback/hls/segment/2\""));
        assert!(rewritten.contains("\n/media/playback/hls/segment/0\n"));
        assert!(rewritten.contains("\n/media/playback/hls/segment/3\n"));
        assert_eq!(
            table.get(0).unwrap().as_str(),
            "https://cdn.example.com/anime/ep1/video/seg0.m4s"
        );
        assert_eq!(
            table.get(1).unwrap().as_str(),
            "https://keys.example.com/key.bin"
        );
        assert_eq!(
            table.get(2).unwrap().as_str(),
            "https://cdn.example.com/anime/ep1/video/init.mp4"
        );
    }
}
