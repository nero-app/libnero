use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, State},
    response::Response,
};
use http::header::{CONTENT_TYPE, HOST};

#[cfg(feature = "torrent")]
use crate::torrent::TorrentSource;
use crate::{
    ServerState,
    error::Error,
    hls,
    resources::Resource,
    utils::{HopByHopHeadersExt, IntoReqwestRequest},
};

#[tracing::instrument(
    level = "debug", skip_all,
    fields(%resource_id, method = %incoming_request.method(), range = ?incoming_request.headers().get(http::header::RANGE)),
    err(level = "warn")
)]
pub(crate) async fn handle_media_request(
    State(state): State<Arc<ServerState>>,
    Path(resource_id): Path<String>,
    incoming_request: axum::extract::Request,
) -> Result<Response, Error> {
    tracing::debug!("serving media request");
    let resource = state
        .resources
        .read()
        .await
        .get(&resource_id)
        .cloned()
        .ok_or(Error::NotFound)?;

    let response = match resource {
        Resource::Http(stored_request) => {
            handle_http_request(state, resource_id, stored_request, incoming_request).await
        }
        #[cfg(feature = "torrent")]
        Resource::Torrent(source) => {
            super::torrent::handle_torrent_resource(state, resource_id, source).await
        }
    }?;
    tracing::debug!(status = response.status().as_u16(), "media response ready");
    Ok(response)
}

#[tracing::instrument(
    level = "debug", skip_all,
    fields(method = %stored_request.method(), host = stored_request.uri().host(), path = stored_request.uri().path())
)]
async fn handle_http_request(
    state: Arc<ServerState>,
    resource_id: String,
    mut stored_request: Box<crate::HttpRequest>,
    incoming_request: axum::extract::Request,
) -> Result<Response, Error> {
    #[cfg(feature = "torrent")]
    let original_request = stored_request.clone();

    for (name, value) in incoming_request.headers() {
        if name == HOST {
            continue;
        }
        stored_request
            .headers_mut()
            .insert(name.clone(), value.clone());
    }

    stored_request.headers_mut().remove_hop_by_hop_headers();

    tracing::debug!("sending HTTP request");
    let request = stored_request.into_reqwest_request(state.http_client.clone())?;
    let response = state.http_client.execute(request).await?;

    let status = response.status();
    tracing::debug!(
        status = status.as_u16(),
        content_type = ?response.headers().get(CONTENT_TYPE),
        "received HTTP response"
    );
    if status.is_client_error() || status.is_server_error() {
        tracing::warn!(
            status = status.as_u16(),
            "upstream returned an unsuccessful status"
        );
    }

    #[cfg(feature = "torrent")]
    if status.is_success()
        && crate::torrent::is_torrent_response(response.url(), response.headers())
    {
        tracing::debug!("detected torrent over HTTP; delegating to torrent handler");
        return super::torrent::handle_torrent_resource(
            state,
            resource_id,
            TorrentSource::Http(original_request),
        )
        .await;
    }

    if status.is_success() && hls::is_hls_response(response.url(), response.headers()) {
        let final_url = response.url().clone();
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
        return Ok(res);
    }

    let mut headers = response.headers().clone();
    headers.remove_hop_by_hop_headers();

    let tracker = state.stats.write().await.get_or_create(&resource_id);
    if let Some(len) = response.content_length() {
        tracker.set_total_bytes(len);
        tracker.record_bytes(len);
    }

    let mut response = Response::new(Body::from_stream(response.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = headers;

    Ok(response)
}
