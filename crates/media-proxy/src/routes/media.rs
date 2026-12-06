use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, State},
    response::Response,
};
#[cfg(feature = "torrent")]
use http::header::CONTENT_TYPE;
use http::header::HOST;

#[cfg(feature = "torrent")]
use crate::torrent::TorrentSource;
use crate::{
    ServerState,
    error::Error,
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
            handle_http_request(
                state,
                #[cfg(feature = "torrent")]
                resource_id,
                stored_request,
                incoming_request,
            )
            .await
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
    #[cfg(feature = "torrent")] resource_id: String,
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
        content_type = ?response.headers().get(http::header::CONTENT_TYPE),
        "received HTTP response"
    );
    if status.is_client_error() || status.is_server_error() {
        tracing::warn!(
            status = status.as_u16(),
            "upstream returned an unsuccessful status"
        );
    }

    #[cfg(feature = "torrent")]
    if status.is_success() && is_torrent_response(response.url(), response.headers()) {
        tracing::debug!("detected torrent over HTTP; delegating to torrent handler");
        return super::torrent::handle_torrent_resource(
            state,
            resource_id,
            TorrentSource::Http(original_request),
        )
        .await;
    }

    let mut headers = response.headers().clone();
    headers.remove_hop_by_hop_headers();

    let mut response = Response::new(Body::from_stream(response.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = headers;

    Ok(response)
}

#[cfg(feature = "torrent")]
fn is_torrent_response(url: &url::Url, headers: &http::HeaderMap) -> bool {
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
        if mime == "application/x-bittorrent" {
            return true;
        }
    }

    url.path()
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("torrent"))
}
