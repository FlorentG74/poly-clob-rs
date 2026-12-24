//! Shared scaffolding for L2-authenticated CLOB requests.
//!
//! Every authenticated CLOB call repeats the same shape: pick the HTTP client,
//! build L2 headers, send the request with the standard JSON content-type/accept
//! headers, and map transport errors. These helpers capture that scaffold so the
//! individual request builders only describe what varies (method, signed path,
//! URL, body).

use reqwest::header::*;

use crate::api::auth::build_l2_headers;
use crate::api::error::{HttpError, Result};
use crate::api::http_client::get_http_client;
use crate::api::response_handler::handle_api_response;
use crate::models::Account;
use crate::WebserviceRequest;

/// Longest one attempt at placing or cancelling an order may take.
const ORDER_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// HTTP verb for an authenticated CLOB request.
#[derive(Clone, Copy)]
pub enum Method {
    Get,
    Post,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Delete => "DELETE",
        }
    }
}

/// Append `signature_type` as a URL query parameter unless it is the `-1` sentinel.
pub fn append_signature_type(url: &mut String, signature_type: i32) {
    if signature_type != -1 {
        WebserviceRequest::add_param_to_url(url, "signature_type", &signature_type.to_string());
    }
}

/// Build L2 headers, send the request, and return the raw [`reqwest::Response`].
///
/// `sign_path` is the request path used for HMAC signing (may differ from the URL
/// path, e.g. when a resource id is part of the signed path). `salt` is the 5th
/// `build_l2_headers` argument (timestamp/salt); pass `""` when not required.
///
/// # Errors
///
/// If the L2 headers cannot be built, the request fails, or the API returns a
/// non-success status.
pub async fn send_authed(
    signer: &Account,
    method: Method,
    sign_path: &str,
    url: &str,
    body: &str,
    salt: &str,
) -> Result<reqwest::Response> {
    let client = get_http_client(Some(url));
    // Placing and cancelling hold up the trading loop, and both are safe to repeat.
    let timeout = match method {
        Method::Get => None,
        Method::Post | Method::Delete => Some(ORDER_REQUEST_TIMEOUT),
    };
    let l2_headers = build_l2_headers(signer, method.as_str(), sign_path, body, salt)?;

    let builder = match method {
        Method::Get => client.get(url),
        Method::Post => client.post(url).body(body.to_string()),
        Method::Delete => client.delete(url).body(body.to_string()),
    }
    .header(CONTENT_TYPE, "application/json")
    .header(ACCEPT, "application/json")
    .headers(l2_headers);

    let builder = match timeout {
        Some(t) => builder.timeout(t),
        None => builder,
    };
    let response = builder.send().await.map_err(|e| match timeout {
        Some(timeout) if e.is_timeout() && !e.is_connect() => HttpError::Timeout { url: url.to_string(), timeout },
        _ => HttpError::from_reqwest(e, url.to_string()),
    })?;

    Ok(response)
}

/// Like [`send_authed`], but returns the response body as text via
/// [`handle_api_response`]. Use for requests that don't need the raw response.
///
/// # Errors
///
/// If the L2 headers cannot be built, the request fails, or the API returns a
/// non-success status.
pub async fn send_authed_text(
    signer: &Account,
    method: Method,
    sign_path: &str,
    url: &str,
    body: &str,
    salt: &str,
) -> Result<String> {
    let response = send_authed(signer, method, sign_path, url, body, salt).await?;
    handle_api_response(response, url).await
}
