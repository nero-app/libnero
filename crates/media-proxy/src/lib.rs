mod error;
mod hls;
pub mod resources;
mod routes;
pub mod stats;
#[cfg(feature = "torrent")]
pub mod torrent;
pub mod utils;

use std::collections::HashMap;
use std::sync::Arc;

use axum::{Router, routing::get};
use bytes::Bytes;
use tokio::sync::RwLock;

#[cfg(feature = "torrent")]
use crate::torrent::Torrent;
use crate::{
    resources::{MediaReference, Resource},
    routes::handle_media_request,
};

pub type HttpRequest = http::Request<Option<Bytes>>;

#[cfg(feature = "torrent")]
pub struct TorrentConfig {
    pub torrent_backend: Arc<dyn torrent::TorrentBackend>,
    pub torrent_file_selector: Option<Arc<dyn torrent::TorrentFileSelector>>,
}

#[cfg(feature = "torrent")]
pub(crate) struct ActiveTorrent {
    pub(crate) torrent: Torrent,
    pub(crate) current_file: Option<String>,
}

pub(crate) struct ServerState {
    http_client: reqwest::Client,
    #[cfg(feature = "torrent")]
    torrent_backend: Arc<dyn torrent::TorrentBackend>,
    #[cfg(feature = "torrent")]
    torrent_file_selector: Option<Arc<dyn torrent::TorrentFileSelector>>,

    resources: RwLock<HashMap<String, Resource>>,
    hls: RwLock<hls::HlsRegistry>,
    stats: RwLock<stats::StatsRegistry>,

    #[cfg(feature = "torrent")]
    active_torrents: RwLock<HashMap<String, ActiveTorrent>>,
}

pub struct MediaProxy {
    state: Arc<ServerState>,
}

impl MediaProxy {
    #[cfg(not(feature = "torrent"))]
    pub fn new(http_client: reqwest::Client) -> Self {
        let state = ServerState {
            http_client,
            resources: RwLock::new(HashMap::new()),
            hls: RwLock::new(hls::HlsRegistry::default()),
            stats: RwLock::new(stats::StatsRegistry::default()),
        };

        Self {
            state: Arc::new(state),
        }
    }

    #[cfg(feature = "torrent")]
    pub fn new(http_client: reqwest::Client, config: TorrentConfig) -> Self {
        let state = ServerState {
            http_client,
            torrent_backend: config.torrent_backend,
            torrent_file_selector: config.torrent_file_selector,

            resources: RwLock::new(HashMap::new()),
            hls: RwLock::new(hls::HlsRegistry::default()),
            stats: RwLock::new(stats::StatsRegistry::default()),
            active_torrents: RwLock::new(HashMap::new()),
        };

        Self {
            state: Arc::new(state),
        }
    }

    #[tracing::instrument(level = "debug", skip_all, fields(resource_id))]
    pub async fn register(&self, id: impl Into<String>, resource: Resource) -> MediaReference {
        let id = id.into();
        tracing::Span::current().record("resource_id", &id);
        tracing::debug!(
            resource_type = match &resource {
                Resource::Http(_) => "http",
                #[cfg(feature = "torrent")]
                Resource::Torrent(_) => "torrent",
            },
            "registering media resource"
        );

        #[cfg(feature = "torrent")]
        {
            self.state.resources.write().await.remove(&id);
            self.release_torrent(&id).await;
        }

        self.state.hls.write().await.remove(&id);
        self.state.stats.write().await.remove(&id);
        self.state
            .resources
            .write()
            .await
            .insert(id.clone(), resource);

        MediaReference::new(id)
    }

    #[tracing::instrument(level = "debug", skip_all, fields(resource_id = id))]
    pub async fn unregister(&self, id: &str) -> Option<Resource> {
        let resource = self.state.resources.write().await.remove(id);
        self.state.hls.write().await.remove(id);
        self.state.stats.write().await.remove(id);

        #[cfg(feature = "torrent")]
        self.release_torrent(id).await;

        tracing::debug!(found = resource.is_some(), "media resource unregistered");
        resource
    }

    pub async fn stats(&self, id: &str) -> Option<stats::MediaStats> {
        #[cfg(feature = "torrent")]
        {
            let active = self
                .state
                .active_torrents
                .read()
                .await
                .get(id)
                .map(|entry| (entry.torrent.id.clone(), entry.current_file.clone()));

            if let Some((torrent_id, current_file)) = active {
                return match self.state.torrent_backend.stats(&torrent_id).await {
                    Ok(Some(mut stats)) => {
                        if stats.current_file.is_none() {
                            stats.current_file = current_file;
                        }
                        Some(stats::MediaStats::Torrent(stats))
                    }
                    Ok(None) => None,
                    Err(error) => {
                        tracing::debug!(%error, %torrent_id, "failed to read torrent stats");
                        None
                    }
                };
            }
        }

        let tracker = self.state.stats.read().await.get(id)?;
        let is_hls = self.state.hls.read().await.contains(id);
        if is_hls {
            Some(stats::MediaStats::Hls(tracker.hls_stats()))
        } else {
            Some(stats::MediaStats::Http(tracker.http_stats()))
        }
    }

    #[cfg(feature = "torrent")]
    #[tracing::instrument(level = "debug", skip(self))]
    async fn release_torrent(&self, resource_id: &str) {
        let active = self.state.active_torrents.write().await.remove(resource_id);

        if let Some(active) = active {
            let torrent = active.torrent;
            tracing::debug!(torrent_id = %torrent.id, "releasing torrent");
            match self.state.torrent_backend.cancel_torrent(&torrent.id).await {
                Ok(()) => tracing::debug!(torrent_id = %torrent.id, "torrent released"),
                Err(error) => {
                    tracing::warn!(%error, torrent_id = %torrent.id, "failed to release torrent")
                }
            }
        }
    }

    pub fn router(&self) -> Router {
        let base = Router::new()
            .route("/media/{resource_id}", get(handle_media_request))
            .route(
                "/media/{resource_id}/hls/playlist/{entry_id}",
                get(routes::handle_hls_playlist_request),
            )
            .route(
                "/media/{resource_id}/hls/segment/{entry_id}",
                get(routes::handle_hls_segment_request),
            );

        #[cfg(feature = "torrent")]
        let base = base.route(
            "/media/{resource_id}/stream/{file_index}",
            get(routes::handle_torrent_stream_request),
        );

        base.with_state(self.state.clone())
    }
}
