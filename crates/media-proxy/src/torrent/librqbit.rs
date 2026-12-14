use std::collections::{HashMap, HashSet};
use std::{path::PathBuf, sync::Arc};

use anyhow::Result;
use http::{Request, Response};
use tokio::sync::Mutex;

use crate::torrent::{
    AddTorrentOptions, DownloadMode, Torrent, TorrentBackend, TorrentFile, TorrentSource,
};

pub struct RqbitTorrentBackend {
    api: librqbit::Api,
    client: reqwest::Client,
    on_demand_active: Mutex<HashMap<String, usize>>,
}

impl RqbitTorrentBackend {
    pub fn new(session: Arc<librqbit::Session>, client: reqwest::Client) -> Self {
        Self {
            api: librqbit::Api::new(session, None),
            client,
            on_demand_active: Mutex::new(HashMap::new()),
        }
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn resolve_torrent_source(
        &self,
        source: TorrentSource,
    ) -> Result<librqbit::AddTorrent<'static>> {
        match source {
            TorrentSource::Http(mut request) => {
                use crate::utils::{HopByHopHeadersExt, IntoReqwestRequest};

                request.headers_mut().remove_hop_by_hop_headers();
                let req = request.into_reqwest_request(self.client.clone())?;

                tracing::debug!(host = req.url().host_str(), "fetching torrent metadata");
                let response = self.client.execute(req).await?;
                tracing::debug!(
                    status = response.status().as_u16(),
                    "received torrent metadata response"
                );
                let bytes = response.bytes().await?;
                tracing::debug!(bytes = bytes.len(), "torrent metadata read");
                Ok(librqbit::AddTorrent::from_bytes(bytes.to_vec()))
            }
            TorrentSource::MagnetUri(uri) => {
                tracing::debug!("resolving magnet URI");
                Ok(librqbit::AddTorrent::from_url(uri))
            }
        }
    }
}

#[async_trait::async_trait]
impl TorrentBackend for RqbitTorrentBackend {
    #[tracing::instrument(level = "debug", skip_all, err(level = "debug"))]
    async fn list_files(&self, source: &TorrentSource) -> Result<Vec<TorrentFile>> {
        use librqbit::{AddTorrent, AddTorrentOptions};

        let uri = match source {
            TorrentSource::Http(request) => &request.uri().to_string(),
            TorrentSource::MagnetUri(uri) => uri,
        };

        let options = AddTorrentOptions {
            overwrite: true,
            list_only: true,
            ..Default::default()
        };
        tracing::debug!("listing torrent files");
        let response = self
            .api
            .api_add_torrent(AddTorrent::from_url(uri), Some(options))
            .await?;

        let files = response
            .details
            .files
            .ok_or(anyhow::anyhow!("Torrent has no files"))?
            .into_iter()
            .enumerate()
            .filter_map(|(index, f)| {
                let path = PathBuf::from(&f.name);
                let name = path.file_name()?.to_string_lossy().to_string();

                Some(TorrentFile { index, name, path })
            })
            .collect::<Vec<_>>();

        if files.is_empty() {
            anyhow::bail!("No valid files found in torrent")
        }

        tracing::debug!(count = files.len(), "torrent files listed");
        Ok(files)
    }

    #[tracing::instrument(level = "debug", skip(self, source), err(level = "debug"))]
    async fn add_torrent(
        &self,
        source: TorrentSource,
        options: Option<AddTorrentOptions>,
    ) -> Result<Torrent> {
        use librqbit::AddTorrentOptions;

        tracing::debug!("adding torrent to session");
        let add_torrent = self.resolve_torrent_source(source).await?;

        let (rqbit_options, selected_indices, on_demand_initial) = match options {
            Some(options) => {
                let on_demand = options.download_mode == DownloadMode::OnDemand
                    && options.file_indices.len() > 1;
                let initial_files = if on_demand {
                    vec![options.file_indices[0]]
                } else {
                    options.file_indices.clone()
                };
                let initial = on_demand.then_some(options.file_indices[0]);
                let selected: HashSet<usize> = options.file_indices.into_iter().collect();
                (
                    Some(AddTorrentOptions {
                        only_files: Some(initial_files),
                        overwrite: true,
                        ..Default::default()
                    }),
                    Some(selected),
                    initial,
                )
            }
            None => (None, None, None),
        };

        let added = self.api.api_add_torrent(add_torrent, rqbit_options).await?;

        let files = added
            .details
            .files
            .ok_or(anyhow::anyhow!("Torrent has no files"))?
            .into_iter()
            .enumerate()
            .filter(|(index, f)| {
                selected_indices
                    .as_ref()
                    .map_or(f.included, |selected| selected.contains(index))
            })
            .filter_map(|(index, f)| {
                let path = PathBuf::from(f.name);
                let name = path.file_name()?.to_string_lossy().to_string();

                Some(TorrentFile { index, name, path })
            })
            .collect::<Vec<_>>();

        if files.is_empty() {
            return Err(anyhow::anyhow!("No valid files were included in torrent"));
        }

        let id = added
            .id
            .ok_or(anyhow::anyhow!("Torrent ID not available"))?
            .to_string();

        if let Some(initial) = on_demand_initial {
            self.on_demand_active.lock().await.insert(id.clone(), initial);
        }

        let torrent = Torrent {
            id,
            name: added.details.name,
            files,
        };
        tracing::debug!(torrent_id = %torrent.id, files = torrent.files.len(), "torrent added to session");
        Ok(torrent)
    }

    #[tracing::instrument(level = "trace", skip(self, request))]
    async fn handle_stream_request(
        &self,
        torrent_id: &str,
        file_index: usize,
        request: Request<axum::body::Body>,
    ) -> Result<Response<axum::body::Body>> {
        use http::{HeaderMap, StatusCode};
        use librqbit::api::TorrentIdOrHash;
        use std::io::SeekFrom;
        use tokio::io::{AsyncReadExt, AsyncSeekExt};

        let headers = request.headers();

        let torrent_id_str = torrent_id;
        let torrent_id = TorrentIdOrHash::Id(torrent_id_str.parse()?);

        {
            let mut active = self.on_demand_active.lock().await;
            if let Some(current) = active.get_mut(torrent_id_str) {
                if *current != file_index {
                    tracing::debug!(
                        previous = *current,
                        next = file_index,
                        "switching on-demand torrent file"
                    );
                    self.api
                        .api_torrent_action_update_only_files(
                            torrent_id,
                            &HashSet::from([file_index]),
                        )
                        .await?;
                    *current = file_index;
                }
            }
        }

        let mut stream = self.api.api_stream(torrent_id, file_index).await?;

        let total_len = stream.len();
        tracing::trace!(total_len, "opened torrent file stream");
        let mut status = StatusCode::OK;
        let mut response_headers = HeaderMap::new();

        response_headers.insert(
            http::header::ACCEPT_RANGES,
            http::HeaderValue::from_static("bytes"),
        );

        let range = headers
            .get(http::header::RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes="))
            .and_then(|v| v.split_once('-'))
            .and_then(|(start, end)| {
                let start = start.parse::<u64>().ok()?;
                let end = end.parse::<u64>().ok().map(|v| v + 1);
                Some((start, end))
            });

        let reader: Box<dyn tokio::io::AsyncRead + Send + Unpin> = if let Some((start, end)) = range
        {
            status = StatusCode::PARTIAL_CONTENT;

            stream.seek(SeekFrom::Start(start)).await?;

            let end = end.unwrap_or(total_len);
            let len = end - start;
            tracing::trace!(start, end, bytes = len, "serving torrent byte range");

            response_headers.insert(
                http::header::CONTENT_RANGE,
                format!("bytes {}-{}/{}", start, end - 1, total_len)
                    .parse()
                    .unwrap(),
            );

            response_headers.insert(
                http::header::CONTENT_LENGTH,
                len.to_string().parse().unwrap(),
            );

            Box::new(stream.take(len))
        } else {
            tracing::trace!(bytes = total_len, "serving complete torrent file");
            response_headers.insert(
                http::header::CONTENT_LENGTH,
                total_len.to_string().parse().unwrap(),
            );

            Box::new(stream)
        };

        let body = axum::body::Body::from_stream(tokio_util::io::ReaderStream::with_capacity(
            reader,
            64 * 1024,
        ));

        let mut builder = Response::builder().status(status);

        for (key, value) in response_headers.iter() {
            builder = builder.header(key, value);
        }

        Ok(builder.body(body).unwrap())
    }

    #[tracing::instrument(level = "debug", skip_all, fields(torrent_id = torrent), err(level = "debug"))]
    async fn cancel_torrent(&self, torrent: &str) -> Result<()> {
        use librqbit::api::TorrentIdOrHash;

        let idx = TorrentIdOrHash::Id(torrent.parse()?);
        self.on_demand_active.lock().await.remove(torrent);
        tracing::debug!("removing torrent from session");
        self.api.api_torrent_action_delete(idx).await?;
        tracing::debug!("torrent removed from session");

        Ok(())
    }

    async fn stats(&self, torrent_id: &str) -> Result<Option<crate::stats::TorrentStats>> {
        use librqbit::api::TorrentIdOrHash;
        use librqbit::TorrentStatsState;

        let idx = TorrentIdOrHash::Id(torrent_id.parse()?);
        let stats = match self.api.api_stats_v1(idx) {
            Ok(stats) => stats,
            Err(_) => return Ok(None),
        };

        let state = match stats.state {
            TorrentStatsState::Initializing { .. } => crate::stats::TorrentState::Initializing,
            TorrentStatsState::Live => crate::stats::TorrentState::Live,
            TorrentStatsState::Paused => crate::stats::TorrentState::Paused,
            TorrentStatsState::Error => crate::stats::TorrentState::Error,
        };

        let (
            download_bytes_per_sec,
            upload_bytes_per_sec,
            peers_live,
            peers_connecting,
            peers_queued,
            peers_dead,
            peers_seen,
            average_piece_download_ms,
            time_remaining,
        ) = match stats.live {
            Some(live) => {
                let dl = (live.download_speed.mbps * 1_000_000.0 / 8.0).max(0.0) as u64;
                let ul = (live.upload_speed.mbps * 1_000_000.0 / 8.0).max(0.0) as u64;
                let peers = live.snapshot.peer_stats;
                let piece_ms = live
                    .average_piece_download_time
                    .map(|d| d.as_millis() as u64);
                let eta = live.time_remaining.map(|d| d.to_string());
                (
                    dl,
                    ul,
                    peers.live,
                    peers.connecting,
                    peers.queued,
                    peers.dead,
                    peers.seen,
                    piece_ms,
                    eta,
                )
            }
            None => (0, 0, 0, 0, 0, 0, 0, None, None),
        };

        Ok(Some(crate::stats::TorrentStats {
            state,
            download_bytes_per_sec,
            upload_bytes_per_sec,
            progress_bytes: stats.progress_bytes,
            total_bytes: stats.total_bytes,
            uploaded_bytes: stats.uploaded_bytes,
            finished: stats.finished,
            peers_live,
            peers_connecting,
            peers_queued,
            peers_dead,
            peers_seen,
            average_piece_download_ms,
            time_remaining,
            current_file: None,
        }))
    }
}
