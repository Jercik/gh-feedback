mod client;
mod credentials;
mod disposition;
#[cfg(test)]
pub(crate) use disposition::reusable;
mod report;
#[cfg(test)]
mod tests;

use std::sync::LazyLock;

use anyhow::{Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::forge::Forge;
use crate::model::{Issue, PriorReply, ReplyRef};
use client::Service;

const ULID: &str = "[0-9A-HJKMNP-TV-Z]{26}";

#[cfg(test)]
pub const FINDING_BODY: &str = "<!-- review:claim:01M71ZA6QAKR3HA7G41W0553BP -->\nclaim `01M71ZA6QAKR3HA7G41W0553BP` of review `01M71ZA6QAKR3HA7G41W0553BN`";

pub fn is_actions(user_id: Option<i64>) -> bool {
    user_id == Some(-2)
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Finding {
    claim_id: String,
    review_id: String,
    inline_path: Option<String>,
}

impl Issue {
    pub fn service_finding(&self) -> Option<Finding> {
        parse_finding(self.user.id, &self.body)
    }
}

pub fn parse_inline_finding(user_id: Option<i64>, path: &str, body: &str) -> Option<Finding> {
    if path.is_empty() {
        return None;
    }
    let finding = parse_finding(user_id, body)?;
    Some(Finding {
        inline_path: Some(path.to_owned()),
        ..finding
    })
}

fn parse_finding(user_id: Option<i64>, body: &str) -> Option<Finding> {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^<!-- review:claim:({ULID}) -->\r?\n")).expect("valid marker pattern")
    });
    static IDENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^claim `({ULID})` of review `({ULID})`$"))
            .expect("valid identity pattern")
    });
    if !is_actions(user_id) {
        return None;
    }
    let (_, [marker]) = MARKER.captures(body)?.extract();
    let (_, [claim, review]) = body
        .split(['\r', '\n', '\u{2028}', '\u{2029}'])
        .find_map(|line| IDENTITY.captures(line))?
        .extract();
    (marker == claim).then(|| Finding {
        claim_id: claim.into(),
        review_id: review.into(),
        inline_path: None,
    })
}

pub fn review(forge: &Forge) -> Result<Value> {
    let issues = forge.issues()?;
    review_document(&forge.host, &forge.slug, forge.pr, &issues, |review_id| {
        Service::connect(&forge.host, &forge.slug)?.facts(review_id)
    })
}

fn review_document(
    host: &str,
    slug: &str,
    pr: u64,
    issues: &[Issue],
    facts: impl FnOnce(&str) -> Result<Value>,
) -> Result<Value> {
    let summary = report::summary(issues);
    let review = match summary.as_ref().and_then(|s| s.stamp.as_ref()) {
        Some(stamp) => facts(stamp.review_id)?,
        None => Value::Null,
    };
    Ok(json!({
        "schema": "pr-feedback.review",
        "version": 1,
        "host": host,
        "slug": slug,
        "pr": pr,
        "summary": summary,
        "review": review,
    }))
}

pub fn rationale(message: &str) -> Result<()> {
    ensure!(
        !message.is_empty() && message.encode_utf16().count() <= 16_384 && !message.contains('\0'),
        "Error: The message becomes the disposition rationale and must contain 1-16384 UTF-16 code units without NUL."
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dismissed,
    Reopened,
}

pub enum Receipt {
    Posted(ReplyRef),
    Recorded(ReplyRef),
    AlreadyRecorded,
}

impl Receipt {
    pub fn reply(&self) -> Option<&ReplyRef> {
        match self {
            Self::Posted(reply) | Self::Recorded(reply) => Some(reply),
            Self::AlreadyRecorded => None,
        }
    }

    pub fn failure(self, error: anyhow::Error) -> Failure {
        Failure {
            receipt: self,
            error,
        }
    }
}

pub struct Failure {
    pub receipt: Receipt,
    pub error: anyhow::Error,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Recovery {
    InspectClaim,
    RetryMayPost,
    ResumeRecorded,
}

impl Failure {
    pub fn recovery(&self) -> Recovery {
        if self.error.is::<disposition::Conflict>() {
            return Recovery::InspectClaim;
        }
        match self.receipt {
            Receipt::Posted(_) => Recovery::RetryMayPost,
            Receipt::Recorded(_) | Receipt::AlreadyRecorded => Recovery::ResumeRecorded,
        }
    }
}

pub enum Decision<'a> {
    Recorded(Receipt),
    Pending(Box<Pending<'a>>),
}

pub struct Pending<'a> {
    service: Service,
    finding: Finding,
    cutoff: Option<String>,
    kind: Kind,
    message: &'a str,
    pr: u64,
}

impl<'a> Decision<'a> {
    pub fn read(forge: &Forge, finding: Finding, kind: Kind, message: &'a str) -> Result<Self> {
        let service = Service::connect(&forge.host, &forge.slug)?;
        Self::check(service, forge.pr, finding, kind, message)
    }

    fn check(
        service: Service,
        pr: u64,
        finding: Finding,
        kind: Kind,
        message: &'a str,
    ) -> Result<Self> {
        let current = service.current(&finding)?;

        if current
            .as_ref()
            .is_some_and(|decision| decision.matches(kind, message))
        {
            return Ok(Self::Recorded(Receipt::AlreadyRecorded));
        }
        Ok(Self::Pending(Box::new(Pending {
            service,
            finding,
            cutoff: current.map(|d| d.created_at),
            kind,
            message,
            pr,
        })))
    }
}

impl Pending<'_> {
    pub fn reusable(&self, replies: Vec<PriorReply>) -> Option<ReplyRef> {
        disposition::reusable(replies, self.message, self.cutoff.as_deref())
    }

    pub fn record(self, reply: ReplyRef) -> Result<Receipt, Failure> {
        let Self {
            service,
            finding,
            kind,
            message,
            pr,
            ..
        } = self;
        let key = disposition::key(&service.host, &service.slug, pr, reply.id);
        let stored = match service.record(&finding.claim_id, &key, kind, message) {
            Ok(stored) => stored,
            Err(error) => return Err(Receipt::Posted(reply).failure(error)),
        };
        let recorded = Receipt::Recorded(reply);
        if let Err(error) = service.confirm(&stored, &finding) {
            return Err(recorded.failure(error));
        }
        Ok(recorded)
    }
}
