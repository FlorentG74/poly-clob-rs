use crate::api::error::Result;
use reqwest::Method;
use typed_builder::TypedBuilder;

use crate::api::http_client::get_http_client;
use super::{WebserviceRequest, GAMMA_API, GET_EVENTS, GET_EVENTS_KEYSET};
use crate::models::event::{KeysetEventsResponse, PolyResponseEvent};
use crate::models::market::Event;


impl WebserviceRequest {
    /// Build a request to fetch events by ID via the keyset endpoint.
    #[must_use]
    pub fn new_event_by_id_request(id: &str) -> Self {
        WebserviceRequest {
            api: GAMMA_API.to_string(),
            url: GET_EVENTS_KEYSET.to_string(),
            method: Method::GET,
            with_pagination: false,
            args: vec![("id".to_string(), id.to_string())],
            body: None,
        }
    }
}

/// Request builder for fetching a single event by slug.
///
/// The events endpoint returns complete market data including token IDs,
/// unlike the markets endpoint which may return incomplete data for recurring markets.
#[derive(TypedBuilder)]
pub struct EventBySlugRequest<'a> {
    #[builder(setter(into))]
    pub slug: &'a str,
}

impl<'a> EventBySlugRequest<'a> {
    ///
    /// # Errors
    ///
    /// If the request fails, the API returns a non-success status, or the body does not
    /// deserialize into the expected shape.
    pub async fn execute(&self) -> Result<PolyResponseEvent> {
        let client = get_http_client(Some(GAMMA_API));

        let web_service_request = WebserviceRequest {
            api: GAMMA_API.to_string(),
            url: GET_EVENTS_KEYSET.to_string(),
            method: Method::GET,
            with_pagination: false,
            args: vec![("slug".to_string(), self.slug.to_string())],
            body: None,
        };

        let callable_url = web_service_request.get_keyset_url(None);
        let page =
            WebserviceRequest::fetch_keyset::<KeysetEventsResponse>(client, &web_service_request, None)
                .await?;

        page.data.into_iter().next().ok_or_else(|| {
            crate::ApiError::NotFound {
                url: callable_url,
                resource: format!("event with slug: {}", self.slug),
            }
            .into()
        })
    }
}

// ============================================================================
// SeriesEventsRequest - fetch active events for a series ordered by endDate
// ============================================================================

/// Request builder for fetching the active events of a recurring series, ordered
/// by `end_date` ascending.
///
/// Unlike the `/series` endpoint (capped at the 20 most-recently *created* events),
/// this queries `GET /events` filtered by `series_slug` so it finds whichever
/// events are currently open regardless of when they were created.
/// The first result whose `end_date > now` is the currently-running event.
///
/// `closed=false` alone is not enough: the 5m series carry ~15 stale events that ended months
/// ago and were never flagged closed. Ordered by `end_date` ascending they occupy the head of
/// every page, so a small `limit` returns nothing but zombies and no current event. The
/// `end_date_min` floor drops them server-side while keeping a few minutes of slack, so the
/// event that just ended — closed but not yet resolved — is still returned.
///
/// How much slack depends on the series. For a rotating crypto series the nominal `end_date`
/// is the close, so minutes are enough. A daily series need not work that way: a daily
/// temperature ladder keeps trading long after its nominal `end_date` has gone by, and a
/// floor of minutes hides the day that is actually open. Such a caller sets
/// `recently_ended_slack` to cover the gap.
#[derive(TypedBuilder)]
pub struct SeriesEventsRequest<'a> {
    /// Series slug (e.g. `"btc-up-or-down-hourly"`)
    #[builder(setter(into))]
    pub series_slug: &'a str,
    /// Maximum number of events to return (default: 20).
    #[builder(default = 20)]
    pub limit: i32,
    /// How far back the `end_date_min` floor reaches (default: 10 minutes). Raise it for a
    /// series whose books stay open past the nominal `end_date`.
    #[builder(default = RECENTLY_ENDED_SLACK)]
    pub recently_ended_slack: chrono::TimeDelta,
}

/// Default floor: enough that an event which has ended but is not yet resolved stays in the
/// result, while long-dead never-closed events are filtered out.
pub const RECENTLY_ENDED_SLACK: chrono::TimeDelta = chrono::TimeDelta::minutes(10);

impl<'a> SeriesEventsRequest<'a> {
    /// Execute the request and return events ordered by end date ascending
    /// (as requested from the API; no client-side sort).
    ///
    /// The `order` field must be the API's camelCase name: gamma rejects the `snake_case`
    /// `end_date` with `422 "order fields are not valid"`.
    ///
    /// # Errors
    ///
    /// If the request fails, the API returns a non-success status, or the body does not
    /// deserialize into the expected shape.
    pub async fn execute(&self) -> Result<Vec<Event>> {
        let client = get_http_client(Some(GAMMA_API));

        let mut req = WebserviceRequest {
            api: GAMMA_API.to_string(),
            url: GET_EVENTS.to_string(),
            method: Method::GET,
            with_pagination: false,
            args: Vec::new(),
            body: None,
        };

        req.add_arg("series_slug".to_string(), self.series_slug.to_string());
        req.add_arg("order".to_string(), "endDate".to_string());
        req.add_arg("ascending".to_string(), "true".to_string());
        req.add_arg("closed".to_string(), "false".to_string());
        req.add_arg(
            "end_date_min".to_string(),
            (chrono::Utc::now() - self.recently_ended_slack)
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
        );
        req.add_arg("limit".to_string(), self.limit.to_string());

        WebserviceRequest::fetch_one::<Vec<Event>>(client, &req).await
    }
}


// ============================================================================
// EventsBySlugsRequest - batched by-slug fetch
// ============================================================================

/// Request builder for fetching many events by slug in one call.
///
/// `GET /events` accepts a repeated `slug` parameter, so a backfill over thousands of
/// windows costs one request per [`EventsBySlugsRequest::MAX_SLUGS_PER_CALL`] rather than
/// one per slug. Slugs gamma does not know are simply absent from the result.
///
/// Unlike [`SeriesEventsRequest`] this applies no `closed` or date filter — a backfill wants
/// whatever gamma still retains, resolved or not.
#[derive(TypedBuilder)]
pub struct EventsBySlugsRequest {
    pub slugs: Vec<String>,
}

impl EventsBySlugsRequest {
    /// Gamma's practical ceiling on repeated `slug` params before the query string is
    /// rejected; mirrors the chunk size `resolve_closed_markets_by_slug` uses on `/markets`.
    pub const MAX_SLUGS_PER_CALL: usize = 100;

    /// Fetch every requested event, chunking internally.
    ///
    /// # Errors
    ///
    /// If any chunk's request fails, the API returns a non-success status, or the body does
    /// not deserialize into the expected shape.
    pub async fn execute(&self) -> Result<Vec<PolyResponseEvent>> {
        let client = get_http_client(Some(GAMMA_API));
        let mut out = Vec::with_capacity(self.slugs.len());

        for chunk in self.slugs.chunks(Self::MAX_SLUGS_PER_CALL) {
            let mut req = WebserviceRequest {
                api: GAMMA_API.to_string(),
                url: GET_EVENTS.to_string(),
                method: Method::GET,
                with_pagination: false,
                args: Vec::new(),
                body: None,
            };
            for slug in chunk {
                req.add_arg("slug".to_string(), slug.clone());
            }
            req.add_arg("limit".to_string(), chunk.len().to_string());

            out.extend(
                WebserviceRequest::fetch_one::<Vec<PolyResponseEvent>>(client, &req).await?,
            );
        }
        Ok(out)
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use crate::models::{KeysetApiResponse, KeysetEventsResponse, KeysetMarketsResponse};

    // -------------------------------------------------------------------------
    // KeysetApiResponse deserialization tests
    // The empty-string invariant is enforced at parse time by deserialize_cursor,
    // so these tests drive through JSON rather than constructing structs directly.
    // -------------------------------------------------------------------------

    fn parse_markets(json: &str) -> KeysetMarketsResponse {
        serde_json::from_str(json).expect("invalid JSON")
    }

    fn parse_events(json: &str) -> KeysetEventsResponse {
        serde_json::from_str(json).expect("invalid JSON")
    }

    #[test]
    fn test_markets_cursor_present() {
        let resp = parse_markets(r#"{"markets":[],"next_cursor":"cursor_abc"}"#);
        assert_eq!(resp.next_cursor(), Some("cursor_abc"));
        assert_eq!(resp.next_cursor, Some("cursor_abc".to_string()));
    }

    #[test]
    fn test_markets_cursor_null() {
        let resp = parse_markets(r#"{"markets":[],"next_cursor":null}"#);
        assert_eq!(resp.next_cursor(), None);
        assert!(resp.next_cursor.is_none());
    }

    #[test]
    fn test_markets_cursor_empty_string_normalised_to_none() {
        let resp = parse_markets(r#"{"markets":[],"next_cursor":""}"#);
        assert_eq!(resp.next_cursor(), None);
        assert!(resp.next_cursor.is_none(), "empty string must be None after parse");
    }

    #[test]
    fn test_markets_cursor_absent_defaults_to_none() {
        let resp = parse_markets(r#"{"markets":[]}"#);
        assert!(resp.next_cursor.is_none());
    }

    #[test]
    fn test_events_cursor_present() {
        let resp = parse_events(r#"{"events":[],"next_cursor":"event_cursor"}"#);
        assert_eq!(resp.next_cursor(), Some("event_cursor"));
    }

    #[test]
    fn test_events_cursor_empty_string_normalised_to_none() {
        let resp = parse_events(r#"{"events":[],"next_cursor":""}"#);
        assert_eq!(resp.next_cursor(), None);
        assert!(resp.next_cursor.is_none(), "empty string must be None after parse");
    }

    #[test]
    fn test_events_cursor_absent_defaults_to_none() {
        let resp = parse_events(r#"{"events":[]}"#);
        assert!(resp.next_cursor.is_none());
    }

}

#[cfg(test)]
mod backfill_probe {
    use super::EventsBySlugsRequest;

    /// Live gamma probe — asserts the batched fetch deserializes `eventMetadata.priceToBeat`.
    #[test]
    fn fetches_price_to_beat_for_past_windows() {
        crate::test_runtime().block_on(async {
            crate::config::init_from_env();
            let now = chrono::Utc::now().timestamp();
            let slugs: Vec<String> = (2..6)
                .map(|i| format!("btc-updown-5m-{}", (now - i * 300) / 300 * 300))
                .collect();
            let events = EventsBySlugsRequest::builder()
                .slugs(slugs.clone())
                .build()
                .execute()
                .await
                .expect("gamma fetch failed");
            assert!(!events.is_empty(), "no events returned for {slugs:?}");
            let with_ptb = events
                .iter()
                .filter(|e| e.event_metadata.as_ref().and_then(|m| m.price_to_beat).is_some())
                .count();
            for e in &events {
                println!("{} -> {:?}", e.slug, e.event_metadata);
            }
            assert!(with_ptb > 0, "no event carried eventMetadata.priceToBeat");
        });
    }
}
