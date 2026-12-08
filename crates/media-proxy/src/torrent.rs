#[cfg(feature = "torrent-librqbit")]
pub mod librqbit;

use std::path::PathBuf;

use anyhow::Result;
use http::{Request, Response};

use crate::stats::TorrentStats;
use crate::HttpRequest;

#[derive(Clone, Debug)]
pub enum TorrentSource {
    Http(Box<HttpRequest>),
    MagnetUri(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DownloadMode {
    #[default]
    OnDemand,
    Eager,
}

#[derive(Clone, Debug)]
pub struct AddTorrentOptions {
    pub file_indices: Vec<usize>,
    pub download_mode: DownloadMode,
}

#[derive(Debug, Clone)]
pub struct Torrent {
    pub id: String,
    pub name: Option<String>,
    pub files: Vec<TorrentFile>,
}

#[derive(Debug, Clone)]
pub struct TorrentFile {
    pub index: usize,
    pub name: String,
    pub path: PathBuf,
}

#[async_trait::async_trait]
pub trait TorrentBackend: Send + Sync {
    async fn list_files(&self, source: &TorrentSource) -> Result<Vec<TorrentFile>>;

    async fn add_torrent(
        &self,
        source: TorrentSource,
        options: Option<AddTorrentOptions>,
    ) -> Result<Torrent>;

    async fn handle_stream_request(
        &self,
        torrent_id: &str,
        file_index: usize,
        request: Request<axum::body::Body>,
    ) -> Result<Response<axum::body::Body>>;

    async fn cancel_torrent(&self, torrent: &str) -> Result<()>;

    async fn stats(&self, _torrent_id: &str) -> Result<Option<TorrentStats>> {
        Ok(None)
    }
}

#[async_trait::async_trait]
pub trait TorrentFileSelector: Send + Sync {
    async fn select(&self, files: &[TorrentFile]) -> Result<Vec<usize>>;

    fn download_mode(&self) -> DownloadMode {
        DownloadMode::OnDemand
    }
}

pub(crate) fn is_torrent_response(url: &url::Url, headers: &http::HeaderMap) -> bool {
    if let Some(content_type) = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
    {
        let mime = content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if mime == "application/x-bittorrent" {
            return true;
        }
    }

    url.path()
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
}
