use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaStats {
    #[cfg(feature = "torrent")]
    Torrent(TorrentStats),
    Http(TransferStats),
    Hls(HlsStats),
}

#[cfg(feature = "torrent")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TorrentState {
    Initializing,
    Live,
    Paused,
    Error,
}

#[cfg(feature = "torrent")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentStats {
    pub state: TorrentState,
    pub download_bytes_per_sec: u64,
    pub upload_bytes_per_sec: u64,
    pub progress_bytes: u64,
    pub total_bytes: u64,
    pub uploaded_bytes: u64,
    pub finished: bool,
    pub peers_live: u32,
    pub peers_connecting: u32,
    pub peers_queued: u32,
    pub peers_dead: u32,
    pub peers_seen: u32,
    pub average_piece_download_ms: Option<u64>,
    pub time_remaining: Option<String>,
    pub current_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferStats {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HlsStats {
    pub downloaded_bytes: u64,
    pub segments_served: u64,
}

#[derive(Default)]
pub(crate) struct ResourceTracker {
    downloaded_bytes: AtomicU64,
    total_bytes: AtomicU64,
    has_total_bytes: AtomicU64,
    segments_served: AtomicU64,
}

impl ResourceTracker {
    pub(crate) fn record_bytes(&self, bytes: u64) {
        self.downloaded_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn set_total_bytes(&self, total: u64) {
        self.total_bytes.store(total, Ordering::Relaxed);
        self.has_total_bytes.store(1, Ordering::Relaxed);
    }

    pub(crate) fn record_segment(&self) {
        self.segments_served.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn http_stats(&self) -> TransferStats {
        let total_bytes = (self.has_total_bytes.load(Ordering::Relaxed) != 0)
            .then(|| self.total_bytes.load(Ordering::Relaxed));
        TransferStats {
            downloaded_bytes: self.downloaded_bytes.load(Ordering::Relaxed),
            total_bytes,
        }
    }

    pub(crate) fn hls_stats(&self) -> HlsStats {
        HlsStats {
            downloaded_bytes: self.downloaded_bytes.load(Ordering::Relaxed),
            segments_served: self.segments_served.load(Ordering::Relaxed),
        }
    }
}

#[derive(Default)]
pub(crate) struct StatsRegistry {
    trackers: HashMap<String, Arc<ResourceTracker>>,
}

impl StatsRegistry {
    pub(crate) fn get_or_create(&mut self, id: &str) -> Arc<ResourceTracker> {
        self.trackers
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    pub(crate) fn get(&self, id: &str) -> Option<Arc<ResourceTracker>> {
        self.trackers.get(id).cloned()
    }

    pub(crate) fn remove(&mut self, id: &str) {
        self.trackers.remove(id);
    }
}
