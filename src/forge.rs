use crate::{
    model::{Inline, Issue, Pull, RawInline, Reaction, ReplyRef, Review},
    tools,
};
use anyhow::{Context, Result, bail, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{cell::OnceCell, env, time::Duration};
use url::Url;

const MAX_SAFE: u64 = 9_007_199_254_740_991;

pub struct Forge {
    pub host: String,
    pub slug: String,
    pub pr: u64,
    api: Api,
}
struct Api {
    base: String,
    agent: ureq::Agent,
    token: OnceCell<String>,
    viewer: OnceCell<String>,
    page_size: OnceCell<u64>,
    host: String,
}
struct Response {
    data: Value,
    total: Option<String>,
}
impl Response {
    fn count(&self, path: &str) -> Result<u64> {
        self.total
            .as_deref()
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n <= MAX_SAFE)
            .with_context(|| format!("GET {path}: missing or invalid X-Total-Count"))
    }
}
enum Request<'a> {
    Get,
    Post(&'a Value),
    Delete(&'a Value),
}

#[derive(Debug)]
struct NotFound(String);
impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NotFound {}
fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Err(e) if e.is::<NotFound>() => Ok(None),
        other => other.map(Some),
    }
}
fn host(raw: &str) -> Result<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(tools::HOST.to_owned());
    }
    let url = if raw.contains("://") {
        Url::parse(raw)?
    } else {
        Url::parse(&format!("https://{raw}"))?
    };
    let name = url.host_str().context("Invalid Forgejo API host")?;
    Ok(url
        .port()
        .map_or_else(|| name.to_owned(), |port| format!("{name}:{port}")))
}
impl Api {
    fn new(host: String) -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            base: format!("https://{host}/api/v1/"),
            host,
            agent,
            token: OnceCell::new(),
            viewer: OnceCell::new(),
            page_size: OnceCell::new(),
        }
    }
    fn viewer(&self) -> Result<&str> {
        if let Some(viewer) = self.viewer.get() {
            return Ok(viewer);
        }
        let viewer = tools::viewer(&self.host)?;
        Ok(self.viewer.get_or_init(|| viewer))
    }
    fn token(&self) -> Result<&str> {
        if let Some(token) = self.token.get() {
            return Ok(token);
        }
        let token = tools::fgj(&["auth", "token", "--hostname", &self.host])?;
        ensure!(
            !token.trim().is_empty(),
            "Error: fgj auth token returned no token."
        );
        Ok(self.token.get_or_init(|| token.trim().to_owned()))
    }
    fn transmit(
        &self,
        request: ureq::http::Request<impl ureq::AsSendBody>,
        timeout: Duration,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        use ureq::RequestExt;
        Ok(request
            .with_agent(&self.agent)
            .configure()
            .timeout_global(Some(timeout))
            .build()
            .run()?)
    }

    fn send(
        &self,
        path: &str,
        mut method: &str,
        data: Option<&Value>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let mut url = Url::parse(&self.base)?.join(path)?;
        let mut authorize = true;
        let token = self.token()?;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut bytes = data.map(serde_json::to_vec).transpose()?;
        for _ in 0..=20 {
            let mut request = ureq::http::Request::builder()
                .method(method)
                .uri(url.as_str())
                .header("Accept", "application/json");
            if authorize {
                request = request.header("Authorization", format!("token {token}"));
            }
            let timeout = deadline
                .checked_duration_since(std::time::Instant::now())
                .context("no response within 15 seconds")?;
            let response = match &bytes {
                Some(payload) => self.transmit(
                    request
                        .header("Content-Type", "application/json")
                        .body(payload)?,
                    timeout,
                )?,
                None => self.transmit(request.body(())?, timeout)?,
            };
            let code = response.status().as_u16();
            let Some(location) = response
                .headers()
                .get("Location")
                .filter(|_| matches!(code, 301 | 302 | 303 | 307 | 308))
            else {
                return Ok(response);
            };
            let next = url.join(location.to_str()?)?;
            ensure!(
                next.username().is_empty() && next.password().is_none(),
                "Redirect URL includes credentials"
            );
            authorize &= url.origin() == next.origin();
            url = next;
            if code == 303 || (matches!(code, 301 | 302) && method == "POST") {
                method = "GET";
                bytes = None;
            }
        }
        bail!("too many redirects")
    }
    fn request(&self, path: &str, request: Request<'_>) -> Result<Response> {
        let (method, data) = match request {
            Request::Get => ("GET", None),
            Request::Post(body) => ("POST", Some(body)),
            Request::Delete(body) => ("DELETE", Some(body)),
        };
        let mut response = self
            .send(path, method, data)
            .with_context(|| format!("Forgejo {method} {path} failed"))?;
        let total = response
            .headers()
            .get("X-Total-Count")
            .and_then(|s| s.to_str().ok())
            .map(String::from);
        let status = response.status();
        let body = response
            .body_mut()
            .with_config()
            .limit(u64::MAX)
            .read_to_string()?;
        if !status.is_success() {
            let message = format!(
                "Forgejo {method} {path} failed ({}): {}",
                status.as_u16(),
                body.chars().take(500).collect::<String>()
            );
            if status.as_u16() == 404 {
                return Err(NotFound(message).into());
            }
            bail!(message);
        }
        let data = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&body)
                .with_context(|| format!("Forgejo {method} {path}: invalid JSON"))?
        };
        if method == "POST"
            && let Some(login) = data
                .get("user")
                .and_then(|user| user.get("login"))
                .and_then(Value::as_str)
        {
            let viewer = self.viewer()?;
            ensure!(
                login == viewer,
                "Error: Forgejo POST {path} landed as '{login}', but fgj auth user names '{viewer}'; make fgj store the token's own login before acting again"
            );
        }
        Ok(Response { data, total })
    }
    fn get(&self, path: &str) -> Result<Response> {
        self.request(path, Request::Get)
    }
    fn limit(&self) -> Result<u64> {
        if let Some(size) = self.page_size.get() {
            return Ok(*size);
        }
        let size = self
            .get("settings/api")?
            .data
            .get("max_response_items")
            .and_then(Value::as_u64)
            .filter(|n| (1..=MAX_SAFE).contains(n))
            .context("GET settings/api: invalid max_response_items")?;
        Ok(*self.page_size.get_or_init(|| size))
    }
    fn pages<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<(u64, Vec<T>)> {
        let limit = self.limit()?;
        let mut records = Vec::new();
        let mut count = 0;
        for page in 1..=1000 {
            let args = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(query.iter().copied())
                .append_pair("page", &page.to_string())
                .append_pair("limit", &limit.to_string())
                .finish();
            let response = self.get(&format!("{path}?{args}"))?;
            count = count.max(response.count(path)?);
            ensure!(
                response.data.is_array(),
                "Forgejo {path}: expected a JSON array"
            );
            records.extend(
                serde_json::from_value::<Vec<T>>(response.data)
                    .with_context(|| format!("GET {path}"))?,
            );
            if page >= count.div_ceil(limit) {
                return Ok((count, records));
            }
        }
        bail!("Forgejo {path}: pagination exceeded 1000 pages")
    }
}
fn select(pulls: &[Pull], branch: &str, slug: &str) -> Result<u64> {
    let mut matched = Vec::new();
    let mut own = Vec::new();
    for p in pulls {
        if let Some(Some(head)) = &p.head
            && head.r#ref == branch
            && p.state == "open"
        {
            matched.push(p.number);
            if let Some(Some(repo)) = &head.repo
                && repo.full_name.eq_ignore_ascii_case(slug)
            {
                own.push(p.number);
            }
        }
    }
    let candidates = if own.is_empty() { matched } else { own };
    match candidates.as_slice() {
        [n] => Ok(*n),
        [] => bail!(
            "Error: No open pull request has branch '{branch}' as its head in {slug}. Pass --pr <number> to select one."
        ),
        list => {
            let numbers = list
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "Error: {} open pull requests have branch '{branch}' as their head in {slug} ({numbers}). Pass --pr <number> to select one.",
                list.len()
            );
        }
    }
}
impl Forge {
    pub fn resolve(repo: Option<&str>, pr: Option<&str>) -> Result<Self> {
        ensure!(
            repo.is_none_or(tools::valid_slug),
            "--repo must be owner/repo"
        );
        let pr = pr
            .map(|s| tools::positive(s).context("--pr must be a positive safe integer"))
            .transpose()?;
        ensure!(
            repo.is_none() || pr.is_some(),
            "--repo requires --pr: a branch's pull request is looked up only in origin's repository"
        );
        let slug = match repo {
            Some(s) => s.to_owned(),
            None => tools::checkout()?,
        };
        let host = host(&env::var("PR_FEEDBACK_FORGEJO_API_HOST").unwrap_or_default())?;
        let api = Api::new(host.clone());
        let pr = match pr {
            Some(n) => n,
            None => {
                let branch = tools::branch()?;
                let (_, pulls) = api.pages::<Pull>(
                    &format!("repos/{slug}/pulls"),
                    &[("state", "open"), ("head", &branch)],
                )?;
                select(&pulls, &branch, &slug)?
            }
        };
        Ok(Self {
            api,
            slug,
            host,
            pr,
        })
    }
    pub fn viewer(&self) -> Result<&str> {
        self.api.viewer()
    }
    pub fn limit(&self) -> Result<u64> {
        self.api.limit()
    }
    fn pull_path(&self) -> String {
        format!("repos/{}/pulls/{}", self.slug, self.pr)
    }
    pub fn pull(&self) -> Result<Pull> {
        let pull: Pull = serde_json::from_value(self.api.get(&self.pull_path())?.data)?;
        ensure!(
            pull.number == self.pr,
            "Forgejo returned a different pull request"
        );
        Ok(pull)
    }
    pub fn reviews(&self) -> Result<(u64, Vec<Review>)> {
        let (count, mut reviews) = self
            .api
            .pages::<Review>(&format!("{}/reviews", self.pull_path()), &[])?;
        for review in &mut reviews {
            review.normalize();
        }
        Ok((count, reviews))
    }
    pub fn review(&self, id: u64) -> Result<Review> {
        let route = format!("{}/reviews/{id}", self.pull_path());
        let data = self.api.get(&route)?.data;
        ensure!(
            !data.is_null(),
            "Forgejo GET {route}: missing JSON response"
        );
        Ok(serde_json::from_value(data)?)
    }
    pub fn inline(&self, review: &Review, viewer: &str) -> Result<Vec<Inline>> {
        let id = review.id;
        let route = format!("{}/reviews/{id}/comments", self.pull_path());
        let data = self.api.get(&route)?.data;
        ensure!(
            data.is_null() || data.is_array(),
            "GET {route}: expected a JSON array"
        );
        let raw: Option<Vec<RawInline>> = serde_json::from_value(data)?;
        Ok(raw
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.normalize(review, viewer))
            .collect())
    }
    pub fn published(&self, reviews: &[Review]) -> Result<Vec<Inline>> {
        let mut all = Vec::new();
        for r in reviews.iter().filter(|r| !r.unpublished) {
            all.extend(self.inline(r, self.viewer()?)?);
        }
        Ok(all)
    }
    fn issues_path(&self) -> String {
        format!("repos/{}/issues/{}/comments", self.slug, self.pr)
    }
    pub fn issue(&self, id: u64) -> Result<Option<Issue>> {
        let Some(response) = optional(
            self.api
                .get(&format!("repos/{}/issues/comments/{id}", self.slug)),
        )?
        else {
            return Ok(None);
        };
        let comment: Option<Issue> = serde_json::from_value(response.data)?;
        Ok(comment.filter(|c| {
            c.id == id
                && [c.pull_request_url.as_ref(), c.issue_url.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|url| {
                        url.strip_suffix('/')
                            .unwrap_or(url)
                            .rsplit_once('/')
                            .and_then(|(_, n)| n.parse::<u64>().ok())
                            == Some(self.pr)
                    })
        }))
    }
    pub fn issues(&self) -> Result<Vec<Issue>> {
        let data = self.api.get(&self.issues_path())?.data;
        Ok(serde_json::from_value::<Option<Vec<Issue>>>(data)?.unwrap_or_default())
    }
    pub fn counted_issues(&self) -> Result<Vec<Issue>> {
        let route = self.issues_path();
        let response = self.api.get(&route)?;
        let count = response.count(&route)?;
        ensure!(
            response.data.is_null() || response.data.is_array(),
            "GET {route}: expected a JSON array"
        );
        let raw: Option<Vec<Issue>> = serde_json::from_value(response.data)?;
        let by_id: std::collections::BTreeMap<_, _> = raw
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.id, c))
            .collect();
        ensure!(
            by_id.len() as u64 == count,
            "GET {route}: {} distinct comment ids vs X-Total-Count {count} — completeness unproven",
            by_id.len()
        );
        Ok(by_id.into_values().collect())
    }
    fn reaction_path(&self, id: u64) -> String {
        format!("repos/{}/issues/comments/{id}/reactions", self.slug)
    }
    pub fn required_reactions(&self, id: u64) -> Result<Vec<Reaction>> {
        let path = self.reaction_path(id);
        let data = self.api.get(&path)?.data;
        ensure!(
            data.is_null() || data.is_array(),
            "GET {path}: expected a JSON array or null"
        );
        Ok(serde_json::from_value::<Option<Vec<Reaction>>>(data)?.unwrap_or_default())
    }
    pub fn reactions_or_empty_on_404(&self, id: u64) -> Result<Vec<Reaction>> {
        Ok(optional(self.required_reactions(id))?.unwrap_or_default())
    }
    pub fn react(&self, id: u64, content: &str, add: bool) -> Result<()> {
        let data = json!({"content":content});
        self.api.request(
            &self.reaction_path(id),
            if add {
                Request::Post(&data)
            } else {
                Request::Delete(&data)
            },
        )?;
        Ok(())
    }
    pub fn post_reply(&self, review: Option<u64>, body: Value) -> Result<ReplyRef> {
        let path = match review {
            Some(id) => format!("{}/reviews/{id}/comments", self.pull_path()),
            None => self.issues_path(),
        };
        let data = self.api.request(&path, Request::Post(&body))?.data;
        let Some(id) = data.get("id").and_then(Value::as_u64) else {
            bail!("Forgejo POST {path}: missing JSON reply response; the reply may already exist")
        };
        Ok(ReplyRef {
            id,
            url: data
                .get("html_url")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    }
}

#[cfg(test)]
pub fn fixture(server: &httpmock::MockServer) -> Forge {
    let host = "forge.test".to_owned();
    let mut api = Api::new(host.clone());
    api.base = server.url("/api/v1/");
    api.viewer.set("maintainer".into()).unwrap();
    api.token.set("fixture".into()).unwrap();
    Forge {
        api,
        host,
        slug: "owner/repo".into(),
        pr: 7,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod tests_actions;
