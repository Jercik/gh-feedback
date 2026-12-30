mod receipt_authors;
use crate::{
    model::{
        ActionId, ConfirmedResolver, Inline, Issue, MAX_SAFE, Pull, Reaction, ReplyRef, Review,
        User, VerifiedAnchor, ViewerState, object_record,
    },
    strict_json, tools,
};
use anyhow::{Context, Result, bail, ensure};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{cell::OnceCell, time::Duration};
use url::Url;

#[derive(Debug)]
pub enum UpdateError {
    Unchanged(anyhow::Error),
    AccountMismatch(anyhow::Error),
    Failed(anyhow::Error),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AccountMismatch(error) | Self::Unchanged(error) | Self::Failed(error) => {
                std::fmt::Display::fmt(error, f)
            }
        }
    }
}

impl From<anyhow::Error> for UpdateError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}
impl UpdateError {
    pub fn after_write(self) -> Self {
        match self {
            Self::Unchanged(error) => Self::Failed(error),
            Self::AccountMismatch(_) | Self::Failed(_) => self,
        }
    }

    pub fn map_report(self, map: impl FnOnce(anyhow::Error) -> anyhow::Error) -> Self {
        match self {
            Self::Unchanged(error) => Self::Unchanged(map(error)),
            Self::AccountMismatch(error) => Self::AccountMismatch(map(error)),
            Self::Failed(error) => Self::Failed(map(error)),
        }
    }

    pub fn with_failure_guidance(self, guidance: impl FnOnce() -> String) -> Self {
        match self {
            Self::Failed(_) => {
                self.map_report(|error| anyhow::anyhow!("{error:#}\n{}", guidance()))
            }
            Self::Unchanged(_) | Self::AccountMismatch(_) => self,
        }
    }

    pub fn into_report(self) -> anyhow::Error {
        match self {
            Self::AccountMismatch(error) | Self::Unchanged(error) | Self::Failed(error) => error,
        }
    }
}

enum Evidence {
    NotSent,
    Unconfirmed,
    Response(ureq::http::StatusCode),
}

struct SendFailure {
    evidence: Evidence,
    error: anyhow::Error,
}

impl SendFailure {
    fn not_sent(error: anyhow::Error) -> Self {
        Self {
            evidence: Evidence::NotSent,
            error,
        }
    }
}

fn before_transmission(error: &ureq::Error) -> bool {
    use ureq::{Error, Timeout};
    match error {
        Error::Http(_)
        | Error::BadUri(_)
        | Error::HostNotFound
        | Error::ConnectionFailed
        | Error::Timeout(Timeout::Connect | Timeout::Resolve) => true,
        Error::Io(error) => matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::NetworkUnreachable
                | std::io::ErrorKind::HostUnreachable
        ),
        _ => false,
    }
}

fn distinct_records_sorted_by_id<T: PartialEq>(
    records: Vec<T>,
    kind: &str,
    id: impl Fn(&T) -> u64,
) -> Result<Vec<T>> {
    let mut by_id = std::collections::BTreeMap::new();
    for record in records {
        let key = id(&record);
        if let Some(previous) = by_id.get(&key) {
            ensure!(
                previous == &record,
                "Forgejo returned conflicting copies of {kind} #{key}. Check the PR for conflicting records."
            );
        } else {
            by_id.insert(key, record);
        }
    }
    Ok(by_id.into_values().collect())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Anchor {
    review: u64,
    comment: ActionId,
}

impl Anchor {
    #[cfg(test)]
    pub(crate) fn fixture(review: u64, id: u64) -> Self {
        Self {
            review,
            comment: ActionId::new(id).unwrap(),
        }
    }
}

impl TryFrom<VerifiedAnchor<'_>> for Anchor {
    type Error = anyhow::Error;
    fn try_from(anchor: VerifiedAnchor<'_>) -> Result<Self> {
        let first = anchor.comment();
        let id = first.id;
        let comment = ActionId::new(id).ok_or_else(|| {
            anyhow::anyhow!(
                "Invalid conversation anchor #{id} ({})",
                ActionId::expected()
            )
        })?;
        Ok(Self {
            review: first.pull_request_review_id,
            comment,
        })
    }
}

#[derive(Clone, Copy)]
pub enum Resolution {
    Resolve,
    Reopen,
}

object_record! {
    "a comment object";
    struct Receipt {
        #[serde(rename = "user")]
        _user: Option<User>,
        id: u64,
        pull_request_review_id: u64,
        resolver: ConfirmedResolver,
    }
}

impl Resolution {
    fn verify(&self, anchor: Anchor, bytes: &[u8]) -> Result<()> {
        let data = strict_json::read(bytes)?;
        let receipt: Receipt = serde_json::from_value(data)?;
        ensure!(
            receipt.id == anchor.comment.get() && receipt.pull_request_review_id == anchor.review,
            "Forgejo did not confirm the requested anchor"
        );
        let confirmed = match (self, receipt.resolver) {
            (Self::Resolve, ConfirmedResolver::Resolved(user)) => user.identifiable(),
            (Self::Reopen, ConfirmedResolver::Open) => true,
            (Self::Resolve, ConfirmedResolver::Open)
            | (Self::Reopen, ConfirmedResolver::Resolved(_)) => false,
        };
        ensure!(
            confirmed,
            "Forgejo did not confirm the requested resolver state"
        );
        Ok(())
    }
}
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
    route: String,
    data: Value,
    total: Option<String>,
}
impl Response {
    fn listing<T: DeserializeOwned>(self) -> Result<Vec<T>> {
        self.listing_with(serde_json::from_value)
    }

    fn listing_with<T, E: std::fmt::Display>(
        self,
        decode: impl Fn(Value) -> Result<T, E>,
    ) -> Result<Vec<T>> {
        let route = &self.route;
        match self.data {
            Value::Null => Ok(Vec::new()),
            Value::Array(items) => decode_records(items, route, decode),
            _ => bail!("GET {route}: expected a JSON array or null"),
        }
    }

    fn page<T: DeserializeOwned>(self) -> Result<Vec<T>> {
        let Value::Array(items) = self.data else {
            bail!("Forgejo {}: expected a JSON array", self.path())
        };
        decode_records(items, &self.route, serde_json::from_value)
    }

    fn path(&self) -> &str {
        self.route
            .split_once('?')
            .map_or(self.route.as_str(), |(path, _)| path)
    }

    fn count(&self) -> Result<u64> {
        let path = self.path();
        self.total
            .as_deref()
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n <= MAX_SAFE)
            .with_context(|| format!("GET {path}: missing or invalid X-Total-Count"))
    }
}
#[derive(Clone, Copy)]
enum Request<'a> {
    Get,
    Post { body: &'a Value, viewer: &'a str },
    Delete { body: &'a Value, viewer: &'a str },
    Resolution { anchor: Anchor, change: Resolution },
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
impl Request<'_> {
    fn method(&self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post { .. }
            | Self::Resolution {
                change: Resolution::Resolve,
                ..
            } => "POST",
            Self::Delete { .. }
            | Self::Resolution {
                change: Resolution::Reopen,
                ..
            } => "DELETE",
        }
    }
    fn unchanged(self, status: ureq::http::StatusCode) -> bool {
        use ureq::http::StatusCode;
        match self {
            Self::Resolution { .. } => matches!(
                status,
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::LOCKED
            ),
            Self::Get | Self::Post { .. } | Self::Delete { .. } => status.is_client_error(),
        }
    }

    fn wrong_author<'a>(
        &'a self,
        evidence: AuthorEvidence<'a>,
    ) -> Option<(std::borrow::Cow<'a, str>, &'a str)> {
        let (Self::Post { viewer, .. } | Self::Delete { viewer, .. }) = self else {
            return None;
        };
        let login = match evidence {
            AuthorEvidence::Parsed(value) => {
                let login = value.pointer("/user/login")?.as_str()?;
                (login != *viewer).then_some(std::borrow::Cow::Borrowed(login))?
            }
            AuthorEvidence::Unconfirmed(body) => {
                let login = receipt_authors::unconfirmed_authors(body)
                    .into_iter()
                    .find(|author| author.as_str() != *viewer)?;
                std::borrow::Cow::Owned(login)
            }
        };
        Some((login, viewer))
    }
}

#[derive(Clone, Copy)]
enum AuthorEvidence<'a> {
    Parsed(&'a Value),
    Unconfirmed(&'a [u8]),
}

enum Confirmation {
    Rejected(ureq::http::StatusCode),
    Unconfirmed(String),
    Confirmed,
}

#[derive(Clone, Copy)]
enum Target<'a> {
    Original,
    Redirect(Request<'a>),
}

#[derive(Clone, Copy)]
struct Attempt<'a> {
    original: Request<'a>,
    path: &'a str,
    target: Target<'a>,
}

struct Hop<'a> {
    attempt: Attempt<'a>,
    url: Url,
    same_origin: bool,
}

impl<'a> Hop<'a> {
    fn receive(
        &self,
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<Step<'a>, UpdateError> {
        let attempt = self.attempt;
        if let Request::Resolution { anchor, change } = attempt.original {
            return self.resolution(response, anchor, change);
        }
        let redirect = self.redirected(&response);
        let status = response.status();
        let method = attempt.current().method();
        let target = attempt.label();
        let failed = |error| attempt.request_error(Evidence::Response(status), error);
        let mut body = Vec::new();
        if !matches!(attempt.original, Request::Get) || matches!(redirect, Ok(None)) {
            use std::io::Read;
            let mut reader = response.body_mut().as_reader();
            if let Err(error) = reader.read_to_end(&mut body) {
                attempt.inspect_author(status, AuthorEvidence::Unconfirmed(&body))?;
                return Err(failed(anyhow::Error::from(error).context(format!(
                    "Forgejo {method} {target} ({}): could not read response body",
                    status.as_u16()
                ))));
            }
        }
        let parsed = strict_json::read(if body.is_empty() { b"null" } else { &body });
        attempt.inspect_author(
            status,
            match &parsed {
                Ok(value) => AuthorEvidence::Parsed(value),
                Err(_) => AuthorEvidence::Unconfirmed(&body),
            },
        )?;
        if !status.is_success() {
            if let Some(next) = redirect
                .with_context(|| {
                    format!("Forgejo {method} {target} returned an unusable redirect Location")
                })
                .map_err(|error| attempt.request_error(Evidence::Unconfirmed, error))?
            {
                return Ok(Step::Follow(next));
            }
            return Err(failed(
                attempt.rejection(status, &String::from_utf8_lossy(&body)),
            ));
        }
        let data = parsed
            .with_context(|| format!("Forgejo {method} {target}: invalid JSON"))
            .map_err(failed)?;
        if let Some(message) = attempt.incomplete(status) {
            return Err(attempt.request_error(Evidence::Unconfirmed, anyhow::anyhow!(message)));
        }
        if status == ureq::http::StatusCode::NO_CONTENT {
            return Ok(Step::Complete(None));
        }
        if body.is_empty() && matches!(attempt.original, Request::Get) {
            return Err(failed(anyhow::anyhow!(
                "Forgejo GET {target}: empty response instead of JSON"
            )));
        }
        let total = response
            .headers()
            .get("X-Total-Count")
            .and_then(|s| s.to_str().ok())
            .map(String::from);
        Ok(Step::Complete(Some(Response {
            data,
            total,
            route: attempt.path.to_owned(),
        })))
    }

    fn resolution(
        &self,
        mut response: ureq::http::Response<ureq::Body>,
        anchor: Anchor,
        change: Resolution,
    ) -> Result<Step<'a>, UpdateError> {
        use std::io::Read;
        let status = response.status();
        let attempt = self.attempt;
        let failed = |error| attempt.request_error(Evidence::Response(status), error);
        let target = attempt.label();
        if status == ureq::http::StatusCode::OK {
            let bytes = response
                .body_mut()
                .read_to_vec()
                .with_context(|| format!("Cannot read response for {target}"))
                .map_err(failed)?;
            change
                .verify(anchor, &bytes)
                .with_context(|| format!("Invalid resolution receipt for {target}"))
                .map_err(failed)?;
            return Ok(Step::Complete(None));
        }
        let mut body = Vec::new();
        response
            .body_mut()
            .as_reader()
            .take(2000)
            .read_to_end(&mut body)
            .with_context(|| {
                format!(
                    "Forgejo {} {target} ({}): could not read response body",
                    attempt.original.method(),
                    status.as_u16()
                )
            })
            .map_err(failed)?;
        Err(failed(
            attempt.rejection(status, &String::from_utf8_lossy(&body)),
        ))
    }
    fn redirected(&self, response: &ureq::http::Response<ureq::Body>) -> Result<Option<Self>> {
        let from = &self.url;
        let current = match (response.status().as_u16(), self.attempt.current()) {
            (303, _) | (301 | 302, Request::Post { .. }) => Request::Get,
            (301 | 302 | 307 | 308, request) => request,
            _ => return Ok(None),
        };
        let Some(location) = response.headers().get("Location") else {
            return Ok(None);
        };
        let to = from.join(location.to_str()?)?;
        let same_origin = self.same_origin && from.origin() == to.origin();
        ensure!(
            to.username().is_empty() && to.password().is_none(),
            "Redirect URL includes credentials"
        );
        ensure!(
            matches!(self.attempt.original, Request::Get) || same_origin,
            "A write cannot follow a redirect to another origin"
        );
        ensure!(
            matches!(current, Request::Get)
                || (from.query() == to.query()
                    && to.path().strip_suffix('/') == Some(from.path())
                    && !from.path().ends_with('/')),
            "A write cannot be replayed on a different resource or repeated at the same URL"
        );
        Ok(Some(Self {
            attempt: Attempt {
                target: Target::Redirect(current),
                ..self.attempt
            },
            url: to,
            same_origin,
        }))
    }
}

enum Step<'a> {
    Follow(Hop<'a>),
    Complete(Option<Response>),
}

impl<'a> Attempt<'a> {
    fn current(&self) -> Request<'a> {
        match self.target {
            Target::Original => self.original,
            Target::Redirect(current) => current,
        }
    }

    fn label(&self) -> &'a str {
        match self.target {
            Target::Original => self.path,
            Target::Redirect(_) => "redirect target",
        }
    }

    fn is_followup_read(&self) -> bool {
        matches!(self.target, Target::Redirect(Request::Get))
            && !matches!(self.original, Request::Get)
    }

    fn request_error(&self, evidence: Evidence, error: anyhow::Error) -> UpdateError {
        let error = match self.target {
            Target::Original => error,
            Target::Redirect(_) => error.context(format!(
                "Following the redirect from {} {}",
                self.original.method(),
                self.path
            )),
        };
        let uncertain = self.is_followup_read()
            || match evidence {
                Evidence::NotSent => false,
                Evidence::Response(status) => !self.original.unchanged(status),
                Evidence::Unconfirmed => true,
            };
        if !uncertain {
            return UpdateError::Unchanged(error);
        }
        let advice = match self.original {
            Request::Post { .. } => {
                "Check the item before retrying: the POST may already have landed."
            }
            Request::Delete { .. } => "Check the resulting reactions before retrying.",
            Request::Get | Request::Resolution { .. } => return UpdateError::Failed(error),
        };
        UpdateError::Failed(anyhow::anyhow!(
            "{}. {advice}",
            format!("{error:#}").trim_end_matches('.')
        ))
    }

    fn rejection(&self, status: ureq::http::StatusCode, body: &str) -> anyhow::Error {
        let mut message = match self.original {
            Request::Resolution { .. } => format!(
                "Forgejo did not confirm the conversation update for {} ({})",
                self.path,
                status.as_u16()
            ),
            Request::Get | Request::Post { .. } | Request::Delete { .. } => format!(
                "Forgejo {} {} failed ({})",
                self.current().method(),
                self.label(),
                status.as_u16()
            ),
        };
        if matches!(self.target, Target::Original) && !body.is_empty() {
            message.push_str(": ");
            message.extend(body.chars().take(500));
        }
        if status.as_u16() == 404 {
            NotFound(message).into()
        } else {
            anyhow::anyhow!(message)
        }
    }

    fn incomplete(&self, status: ureq::http::StatusCode) -> Option<String> {
        let method = self.original.method();
        if self.is_followup_read() {
            Some(format!("A redirected GET cannot confirm the {method}."))
        } else if matches!(
            status,
            ureq::http::StatusCode::ACCEPTED | ureq::http::StatusCode::PARTIAL_CONTENT
        ) {
            Some(format!(
                "Forgejo {method} {} returned {status} without confirming completion.",
                self.path
            ))
        } else {
            None
        }
    }

    fn inspect_author(
        &self,
        status: ureq::http::StatusCode,
        evidence: AuthorEvidence<'_>,
    ) -> Result<(), UpdateError> {
        let Some((login, viewer)) = self.original.wrong_author(evidence) else {
            return Ok(());
        };
        let confirmation = if !status.is_success() {
            Confirmation::Rejected(status)
        } else if matches!(evidence, AuthorEvidence::Unconfirmed(_)) {
            Confirmation::Unconfirmed(format!(
                "Forgejo {} {} returned an invalid receipt.",
                self.original.method(),
                self.path
            ))
        } else {
            self.incomplete(status)
                .map_or(Confirmation::Confirmed, Confirmation::Unconfirmed)
        };
        Err(self.account_mismatch(
            confirmation,
            &login,
            viewer,
            match evidence {
                AuthorEvidence::Unconfirmed(_) => None,
                AuthorEvidence::Parsed(value) => value.get("id").and_then(Value::as_u64),
            },
        ))
    }

    fn account_mismatch(
        &self,
        confirmation: Confirmation,
        login: &str,
        viewer: &str,
        id: Option<u64>,
    ) -> UpdateError {
        let path = self.path;
        let (observation, evidence) = match confirmation {
            Confirmation::Rejected(status) => (
                format!(
                    "Forgejo {} {} returned {status} naming '{login}'",
                    self.current().method(),
                    self.label()
                ),
                Some(Evidence::Response(status)),
            ),
            Confirmation::Unconfirmed(message) => (
                format!("{message} It names '{login}'"),
                Some(Evidence::Unconfirmed),
            ),
            Confirmation::Confirmed if matches!(self.original, Request::Delete { .. }) => {
                (format!("Forgejo DELETE {path} names '{login}'"), None)
            }
            Confirmation::Confirmed => {
                let suffix = id.map_or_else(String::new, |id| format!(" (ID {id})"));
                (
                    format!("Error: Forgejo POST {path} landed as '{login}'{suffix}"),
                    None,
                )
            }
        };
        let advice = match self.original {
            Request::Post { .. } if evidence.is_none() => "Do not repeat the POST. ",
            Request::Delete { .. } => "Inspect the resulting reactions. ",
            _ => "",
        };
        let error = anyhow::anyhow!(
            "{observation}, but fgj auth user names '{viewer}'. {advice}Before acting again, compare the token account with the login stored by fgj. Correct the login only if they differ."
        );
        UpdateError::AccountMismatch(match evidence {
            Some(evidence) => self.request_error(evidence, error).into_report(),
            None => error,
        })
    }
}

impl Api {
    fn new(host: String) -> Self {
        let agent = ureq::Agent::config_builder()
            .proxy(None)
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
    ) -> Result<ureq::http::Response<ureq::Body>, SendFailure> {
        use ureq::RequestExt;
        request
            .with_agent(&self.agent)
            .configure()
            .timeout_global(Some(timeout))
            .build()
            .run()
            .map_err(|error| SendFailure {
                evidence: if before_transmission(&error) {
                    Evidence::NotSent
                } else {
                    Evidence::Unconfirmed
                },
                error: error.into(),
            })
    }

    fn send(
        &self,
        hop: &Hop<'_>,
        token: &str,
        deadline: std::time::Instant,
    ) -> Result<ureq::http::Response<ureq::Body>, SendFailure> {
        let exchange = hop.attempt.current();
        let mut request = ureq::http::Request::builder()
            .method(exchange.method())
            .uri(hop.url.as_str())
            .header("Accept", "application/json");
        if hop.same_origin {
            request = request.header("Authorization", format!("token {token}"));
        }
        let timeout = deadline
            .checked_duration_since(std::time::Instant::now())
            .context("Request deadline expired before sending this request.")
            .map_err(SendFailure::not_sent)?;
        match exchange {
            Request::Post { body: payload, .. } | Request::Delete { body: payload, .. } => self
                .transmit(
                    request
                        .header("Content-Type", "application/json")
                        .body(
                            serde_json::to_vec(payload)
                                .context("Cannot encode JSON")
                                .map_err(SendFailure::not_sent)?,
                        )
                        .context("Cannot prepare the write")
                        .map_err(SendFailure::not_sent)?,
                    timeout,
                ),
            Request::Get | Request::Resolution { .. } => self.transmit(
                request
                    .body(())
                    .context("Cannot prepare the request")
                    .map_err(SendFailure::not_sent)?,
                timeout,
            ),
        }
    }
    fn request(&self, path: &str, request: Request<'_>) -> Result<Option<Response>, UpdateError> {
        let original = request.method();
        let initial = || format!("Forgejo {original} {path} failed");
        let mut hop = Hop {
            attempt: Attempt {
                original: request,
                path,
                target: Target::Original,
            },
            url: Url::parse(&self.base)
                .and_then(|base| base.join(path))
                .with_context(initial)
                .map_err(UpdateError::Unchanged)?,
            same_origin: true,
        };
        let token = self
            .token()
            .with_context(initial)
            .map_err(UpdateError::Unchanged)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut count = 0;
        loop {
            let attempt = hop.attempt;
            let response = self.send(&hop, token, deadline).map_err(|send| {
                attempt.request_error(
                    send.evidence,
                    send.error.context(match attempt.current() {
                        Request::Resolution { .. } => {
                            format!("Forgejo resolution request failed for {path}")
                        }
                        Request::Get | Request::Post { .. } | Request::Delete { .. } => format!(
                            "Forgejo {} {} failed",
                            attempt.current().method(),
                            attempt.label()
                        ),
                    }),
                )
            })?;
            match hop.receive(response)? {
                Step::Complete(response) => return Ok(response),
                Step::Follow(_) if count == 20 => {
                    return Err(attempt.request_error(
                        Evidence::Unconfirmed,
                        anyhow::anyhow!(
                            "Forgejo {} {}: too many redirects",
                            attempt.current().method(),
                            attempt.label()
                        ),
                    ));
                }
                Step::Follow(next) => hop = next,
            }
            count += 1;
        }
    }
    fn post_as_viewer(&self, path: &str, body: &Value) -> Result<Value, UpdateError> {
        let operation = Request::Post {
            body,
            viewer: self.viewer().map_err(UpdateError::Unchanged)?,
        };
        Ok(self
            .request(path, operation)?
            .map_or(Value::Null, |response| response.data))
    }
    fn delete_as_viewer(&self, path: &str, body: &Value) -> Result<(), UpdateError> {
        let operation = Request::Delete {
            body,
            viewer: self.viewer().map_err(UpdateError::Unchanged)?,
        };
        self.request(path, operation)?;
        Ok(())
    }
    fn read(&self, path: &str) -> Result<Option<Response>> {
        self.request(path, Request::Get)
            .map_err(UpdateError::into_report)
    }

    fn get(&self, path: &str) -> Result<Response> {
        self.read(path)?
            .with_context(|| format!("Forgejo GET {path}: expected JSON, received 204 No Content"))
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
            let route = format!("{path}?{args}");
            let response = self.get(&route)?;
            count = count.max(response.count()?);
            records.extend(response.page::<T>()?);
            if page >= count.div_ceil(limit) {
                return Ok((count, records));
            }
        }
        bail!("Forgejo {path}: pagination exceeded 1000 pages")
    }
}
fn record<T: DeserializeOwned>(data: Value, route: &str) -> Result<T> {
    serde_json::from_value(data).map_err(|error| anyhow::anyhow!("GET {route}: {error}"))
}
fn decode_records<T, E: std::fmt::Display>(
    items: Vec<Value>,
    route: &str,
    decode: impl Fn(Value) -> Result<T, E>,
) -> Result<Vec<T>> {
    items
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            decode(item)
                .map_err(|error| anyhow::anyhow!("GET {route}, record {}: {error:#}", index + 1))
        })
        .collect()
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
        let host = host(&tools::setting("PR_FEEDBACK_FORGEJO_API_HOST")?.unwrap_or_default())?;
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
    fn review_comments_path(&self, review: u64) -> String {
        format!("{}/reviews/{review}/comments", self.pull_path())
    }
    pub fn update_resolution(&self, anchor: Anchor, change: Resolution) -> Result<(), UpdateError> {
        let path = format!(
            "{}/{}/resolution",
            self.review_comments_path(anchor.review),
            anchor.comment.get()
        );
        self.api
            .request(&path, Request::Resolution { anchor, change })
            .map(drop)
    }
    pub fn pull(&self) -> Result<Pull> {
        let route = self.pull_path();
        let pull: Pull = record(self.api.get(&route)?.data, &route)?;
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
        Ok((
            count,
            distinct_records_sorted_by_id(reviews, "review", |r| r.id)?,
        ))
    }
    pub fn review(&self, id: u64) -> Result<Review> {
        let route = format!("{}/reviews/{id}", self.pull_path());
        let data = self.api.get(&route)?.data;
        ensure!(
            !data.is_null(),
            "Forgejo GET {route}: missing JSON response"
        );
        record(data, &route)
    }
    pub fn published_actions_review(&self, id: u64) -> Result<Review> {
        let review = self.review(id)?;
        ensure!(
            review.id == id && review.is_published_actions_review(),
            "Error: Could not confirm review #{id} as a published Actions review."
        );
        Ok(review)
    }
    pub fn inline<'a>(
        &self,
        reviews: impl Iterator<Item = &'a Review>,
        viewer: &str,
    ) -> Result<Vec<Inline>> {
        let mut comments = Vec::new();
        for review in reviews {
            comments.extend(
                self.api
                    .get(&self.review_comments_path(review.id))?
                    .listing_with(|item| Inline::in_review(item, review, viewer))?,
            );
        }
        distinct_records_sorted_by_id(comments, "inline comment", |c| c.id)
    }
    pub fn published(&self, reviews: &[Review], viewer: &str) -> Result<Vec<Inline>> {
        self.inline(reviews.iter().filter(|r| !r.unpublished), viewer)
    }
    fn issues_path(&self) -> String {
        format!("repos/{}/issues/{}/comments", self.slug, self.pr)
    }
    pub fn issue(&self, id: u64) -> Result<Option<Issue>> {
        let route = format!("repos/{}/issues/comments/{id}", self.slug);
        let Some(response) = optional(self.api.read(&route))?.flatten() else {
            return Ok(None);
        };
        let comment: Option<Issue> = record(response.data, &route)?;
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
        let route = self.issues_path();
        let response = self.api.get(&route)?;
        let count = response.count()?;
        let raw = response.listing::<Issue>()?;
        let comments = distinct_records_sorted_by_id(raw, "PR comment", |c| c.id)?;
        ensure!(
            comments.len() as u64 == count,
            "GET {route}: cannot verify the full PR comment list. Received {} distinct comment IDs, but X-Total-Count was {count}.",
            comments.len()
        );
        Ok(comments)
    }
    fn reaction_path(&self, id: u64) -> String {
        format!("repos/{}/issues/comments/{id}/reactions", self.slug)
    }
    pub fn action_state(
        &self,
        id: u64,
        finding: Option<&crate::service::Finding>,
    ) -> Result<ViewerState> {
        self.viewer_state(id, finding, None)
    }

    pub fn viewer_state(
        &self,
        id: u64,
        finding: Option<&crate::service::Finding>,
        requested: Option<&str>,
    ) -> Result<ViewerState> {
        let reactions = self.required_reactions(id)?;
        let viewer = match requested {
            Some(viewer) => viewer,
            None => self.viewer()?,
        };
        Ok(ViewerState::for_viewer(
            reactions,
            viewer,
            finding.is_some(),
        ))
    }

    fn required_reactions(&self, id: u64) -> Result<Vec<Reaction>> {
        self.api.get(&self.reaction_path(id))?.listing()
    }
    pub fn reactions_or_empty_on_404(&self, id: u64) -> Result<Vec<Reaction>> {
        Ok(optional(self.required_reactions(id))?.unwrap_or_default())
    }
    pub fn add_reaction(&self, id: u64, content: &str) -> Result<(), UpdateError> {
        self.api
            .post_as_viewer(&self.reaction_path(id), &json!({"content": content}))?;
        Ok(())
    }
    pub fn remove_reaction(&self, id: u64, content: &str) -> Result<(), UpdateError> {
        self.api
            .delete_as_viewer(&self.reaction_path(id), &json!({"content": content}))
    }
    pub fn post_reply(&self, review: Option<u64>, body: Value) -> Result<ReplyRef> {
        let path = match review {
            Some(id) => self.review_comments_path(id),
            None => self.issues_path(),
        };
        let data = self
            .api
            .post_as_viewer(&path, &body)
            .map_err(UpdateError::into_report)?;
        let url = data.get("html_url").and_then(Value::as_str);
        ReplyRef::new(
            data.get("id").and_then(Value::as_u64),
            url.map(str::to_owned),
        )
        .map_err(|error| {
            anyhow::anyhow!("Forgejo POST {path}: {error}; the reply may already exist")
        })
    }
}

#[cfg(test)]
pub fn fixture(server: &httpmock::MockServer) -> Forge {
    fixture_at(server.url("/api/v1/"))
}

#[cfg(test)]
pub(crate) fn fixture_at(base: String) -> Forge {
    let host = "forge.test".to_owned();
    let mut api = Api::new(host.clone());
    api.base = base;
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
