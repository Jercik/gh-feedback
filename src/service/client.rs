use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use ureq::Agent;
use ureq::http::Request;
use url::form_urlencoded;

pub(super) struct Service {
    pub(super) host: String,
    pub(super) slug: String,
    agent: Agent,
    origin: String,
    token: String,
}

pub(super) enum RequestData<'a> {
    Get(&'a [(&'a str, &'a str)]),
    Post(&'a Value),
}

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    #[serde(deserialize_with = "Option::deserialize")]
    next_after: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Anchor {
    pub path: Option<String>,
}

impl Service {
    pub(super) fn new(host: &str, slug: &str, origin: String, token: String) -> Self {
        let agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            host: host.into(),
            slug: slug.into(),
            agent,
            origin,
            token,
        }
    }

    pub(super) fn request<T: DeserializeOwned>(
        &self,
        route: &str,
        data: RequestData<'_>,
    ) -> Result<T> {
        let mut url = format!("{}{route}", self.origin);
        let method = match data {
            RequestData::Get(query) => {
                if !query.is_empty() {
                    url.push('?');
                    url.push_str(
                        &form_urlencoded::Serializer::new(String::new())
                            .extend_pairs(query)
                            .finish(),
                    );
                }
                "GET"
            }
            RequestData::Post(_) => "POST",
        };
        let request = Request::builder()
            .method(method)
            .uri(url)
            .header("Accept", "application/json")
            .header("Authorization", format!("Bearer {}", self.token));
        let response = match data {
            RequestData::Get(_) => self.agent.run(request.body(())?),
            RequestData::Post(body) => self.agent.run(
                request
                    .header("Content-Type", "application/json")
                    .body(serde_json::to_vec(body)?)?,
            ),
        }
        .map_err(|error| {
            let reason = match error {
                ureq::Error::Timeout(_) => "no response within 20 seconds".into(),
                _ => error.to_string(),
            };
            anyhow!(
                "Review service {method} {route} at {} failed: {reason}",
                self.origin
            )
        })?;
        let status = response.status();
        ensure!(
            status.is_success(),
            "Review service {method} {route} failed ({})",
            status.as_u16()
        );
        let body = std::io::BufReader::new(response.into_body().into_reader());
        serde_json::from_reader(body).map_err(|err| {
            if err.is_io() {
                return anyhow!(
                    "Review service {method} {route} at {} failed: {err}",
                    self.origin
                );
            }
            anyhow!(
                "Review service {method} {route}: invalid JSON response at line {}, column {}",
                err.line(),
                err.column()
            )
        })
    }

    pub(super) fn claim_pages<T: DeserializeOwned>(
        &self,
        review_id: &str,
        destination: Option<&str>,
    ) -> impl Iterator<Item = Result<Vec<T>>> {
        let route = format!("/v1/reviews/{review_id}/claims");
        let mut seen = HashSet::new();
        let mut next = Some(None::<String>);
        std::iter::from_fn(move || {
            let after = next.take()?;
            let mut query = Vec::new();
            if let Some(destination) = destination {
                query.push(("destination", destination));
            }
            query.push(("limit", "500"));
            if let Some(cursor) = &after {
                if !seen.insert(cursor.clone()) {
                    return Some(Err(anyhow!(
                        "Review service claims cursor repeated for review {review_id}"
                    )));
                }
                query.push(("after", cursor));
            }
            let page = self.request::<Page<T>>(&route, RequestData::Get(&query));
            Some(page.map(|page| {
                next = page.next_after.map(Some);
                page.items
            }))
        })
    }
}
