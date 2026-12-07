use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, State},
    response::Response,
};
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HOST};

use crate::{ServerState, error::Error, hls, resources::Resource, utils::HopByHopHeadersExt};

#[tracing::instrument(
    level = "debug", skip_all,
    fields(%resource_id, entry_id),
    err(level = "warn")
)]
pub(crate) async fn handle_hls_playlist_request(
    State(state): State<Arc<ServerState>>,
    Path((resource_id, entry_id)): Path<(String, u64)>,
    incoming_request: axum::extract::Request,
) -> Result<Response, Error> {
    let response = execute_hls_subrequest(&state, &resource_id, entry_id, incoming_request).await?;
    let status = response.status();
    let final_url = response.url().clone();

    if !status.is_success() {
        let mut headers = response.headers().clone();
        headers.remove_hop_by_hop_headers();
        let mut res = Response::new(Body::from_stream(response.bytes_stream()));
        *res.status_mut() = status;
        *res.headers_mut() = headers;
        return Ok(res);
    }

    let body = response.text().await?;
    let rewritten = {
        let mut hls_reg = state.hls.write().await;
        let table = hls_reg.table_mut(&resource_id);
        hls::rewrite_playlist(&body, &final_url, &resource_id, table)
    };

    let mut res = Response::new(Body::from(rewritten));
    *res.status_mut() = status;
    res.headers_mut().insert(
        CONTENT_TYPE,
        http::HeaderValue::from_static("application/vnd.apple.mpegurl"),
    );
    Ok(res)
}

#[tracing::instrument(
    level = "debug", skip_all,
    fields(%resource_id, entry_id, range = ?incoming_request.headers().get(http::header::RANGE)),
    err(level = "warn")
)]
pub(crate) async fn handle_hls_segment_request(
    State(state): State<Arc<ServerState>>,
    Path((resource_id, entry_id)): Path<(String, u64)>,
    incoming_request: axum::extract::Request,
) -> Result<Response, Error> {
    let response = execute_hls_subrequest(&state, &resource_id, entry_id, incoming_request).await?;
    let status = response.status();
    let mut headers = response.headers().clone();
    headers.remove_hop_by_hop_headers();

    let tracker = state.stats.write().await.get_or_create(&resource_id);
    tracker.record_segment();
    if let Some(len) = response.content_length() {
        tracker.record_bytes(len);
    }

    let mut res = Response::new(Body::from_stream(response.bytes_stream()));
    *res.status_mut() = status;
    *res.headers_mut() = headers;
    Ok(res)
}

async fn execute_hls_subrequest(
    state: &Arc<ServerState>,
    resource_id: &str,
    entry_id: u64,
    incoming_request: axum::extract::Request,
) -> Result<reqwest::Response, Error> {
    let url = state
        .hls
        .read()
        .await
        .get(resource_id, entry_id)
        .cloned()
        .ok_or(Error::NotFound)?;

    let resource = state
        .resources
        .read()
        .await
        .get(resource_id)
        .cloned()
        .ok_or(Error::NotFound)?;

    #[allow(clippy::infallible_destructuring_match)]
    let stored_request = match resource {
        Resource::Http(request) => request,
        #[cfg(feature = "torrent")]
        Resource::Torrent(_) => return Err(Error::NotFound),
    };

    let mut headers = stored_request.headers().clone();
    for (name, value) in incoming_request.headers() {
        if name == HOST || name == CONTENT_LENGTH {
            continue;
        }
        headers.insert(name.clone(), value.clone());
    }
    headers.remove_hop_by_hop_headers();

    let request = state.http_client.get(url).headers(headers).build()?;
    let response = state.http_client.execute(request).await?;
    Ok(response)
}
