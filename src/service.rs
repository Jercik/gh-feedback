mod client;
mod credentials;
mod disposition;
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
pub(crate) use client::Service;
#[cfg(test)]
pub(crate) use tests::recorded;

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

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "claim {} in review {}", self.claim_id, self.review_id)
    }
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

pub(crate) struct DisplayDispositionId<'a>(pub &'a str);

impl std::fmt::Display for DisplayDispositionId<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

pub struct Receipt {
    id: String,
    reply: Option<ReplyRef>,
}

impl Receipt {
    pub fn existing(id: String) -> Self {
        Self { id, reply: None }
    }

    pub fn written(id: String, reply: ReplyRef) -> Self {
        Self {
            id,
            reply: Some(reply),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn reply(&self) -> Option<&ReplyRef> {
        self.reply.as_ref()
    }
}

pub enum Failure {
    UnverifiedWrite {
        reply: ReplyRef,
        error: anyhow::Error,
    },
    Recorded {
        receipt: Receipt,
        error: anyhow::Error,
    },
}

pub enum Decision<'a> {
    Recorded(Receipt),
    Pending(Box<Pending<'a>>),
}

pub struct Pending<'a> {
    service: Service,
    finding: &'a Finding,
    current: Option<disposition::Current>,
    kind: Kind,
    message: &'a str,
    pr: u64,
}

impl<'a> Decision<'a> {
    pub fn current_decision(&self) -> String {
        match self {
            Self::Recorded(receipt) => format!(
                "Current disposition {} matches the requested action and message.",
                DisplayDispositionId(receipt.id())
            ),
            Self::Pending(pending) => match &pending.current {
                Some(other) => format!(
                    "Current disposition {} differs in action or message.",
                    DisplayDispositionId(&other.id)
                ),
                None => "No current disposition.".into(),
            },
        }
    }

    pub(crate) fn check(
        service: Service,
        pr: u64,
        finding: &'a Finding,
        kind: Kind,
        message: &'a str,
    ) -> Result<Self> {
        let current = service.current(finding)?;

        if let Some(decision) = &current
            && decision.action.matches(kind, message)
        {
            return Ok(Self::Recorded(Receipt::existing(decision.id.clone())));
        }
        Ok(Self::Pending(Box::new(Pending {
            service,
            finding,
            current,
            kind,
            message,
            pr,
        })))
    }
}

impl Pending<'_> {
    pub fn reusable(&self, replies: Vec<PriorReply>) -> Option<ReplyRef> {
        disposition::reusable(
            replies,
            self.message,
            self.current.as_ref().map(|d| d.created_at.as_str()),
        )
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
        let key = disposition::key(&service.host, &service.slug, pr, reply.id());
        let id = match service.record(&finding.claim_id, &key, kind, message) {
            Ok(id) => id,
            Err(error) => return Err(Failure::UnverifiedWrite { reply, error }),
        };
        let receipt = Receipt::written(id, reply);
        if let Err(error) = service.confirm(receipt.id(), finding) {
            return Err(Failure::Recorded { receipt, error });
        }
        Ok(receipt)
    }
}
