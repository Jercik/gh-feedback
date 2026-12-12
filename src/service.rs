mod client;
mod credentials;
mod disposition;
mod report;
#[cfg(test)]
mod tests;

use std::sync::LazyLock;

use anyhow::{Result, anyhow, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::actions::Item;
use crate::forge::Forge;
use client::Service;

const ULID: &str = "[0-9A-HJKMNP-TV-Z]{26}";

pub fn is_actions(user_id: Option<i64>) -> bool {
    user_id == Some(-2)
}

#[derive(Debug, PartialEq, Eq)]
pub struct Finding {
    claim_id: String,
    review_id: String,
    path: String,
}

pub fn parse_finding(user_id: Option<i64>, path: &str, body: &str) -> Option<Finding> {
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^<!-- review:claim:({ULID}) -->\r?\n")).unwrap());
    static IDENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^claim `({ULID})` of review `({ULID})`$")).unwrap());
    if !is_actions(user_id) || path.is_empty() {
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
        path: path.into(),
    })
}

pub fn review(forge: &Forge) -> Result<Value> {
    let issues = forge.issues()?;
    let summary = report::summary(&issues);
    let review = match summary.as_ref().and_then(|s| s.stamp.as_ref()) {
        Some(stamp) => Service::connect(&forge.host, &forge.slug)?.facts(stamp.review_id)?,
        None => Value::Null,
    };
    Ok(json!({
        "schema": "pr-feedback.review",
        "version": 1,
        "host": forge.host,
        "slug": forge.slug,
        "pr": forge.pr,
        "summary": summary,
        "review": review,
    }))
}

pub fn rationale(message: &str) -> Result<()> {
    ensure!(
        !message.is_empty() && message.encode_utf16().count() <= 16_384 && !message.contains('\0'),
        "Error: The message becomes the disposition rationale and must contain 1-16384 characters without NUL."
    );
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dismissed,
    Reopened,
}

impl Kind {
    pub fn actions(self) -> &'static str {
        match self {
            Self::Dismissed => {
                "reply + hooray, records the dismissal with the review service; resolves its inline conversation once every other item in it is settled"
            }
            Self::Reopened => {
                "reply, records the reopening with the review service, then eyes; reopens its conversation if you resolved it"
            }
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Dismissed => "dismiss",
            Self::Reopened => "reopen",
        }
    }

    fn outcome(self) -> &'static str {
        match self {
            Self::Dismissed => "dismissed",
            Self::Reopened => "reopened",
        }
    }
}

fn partial_failure(
    landed: &str,
    error: anyhow::Error,
    kind: Kind,
    id: u64,
    url: Option<&str>,
) -> anyhow::Error {
    let mut warning = format!("Warning: {landed}, but a later step failed: {error:#}");
    if !error.is::<disposition::Conflict>() {
        warning.push_str(&format!(
            "\nRerun '{} {id}' with the same message: it is safe and completes the missing steps.",
            kind.name()
        ));
    }
    if let Some(url) = url {
        warning.push_str(&format!("\nReply URL: {url}"));
    }
    anyhow!(warning)
}

pub fn dispose(
    forge: &Forge,
    item: &Item,
    finding: Finding,
    kind: Kind,
    message: &str,
    dry_run: bool,
    refusal: Option<String>,
) -> Result<()> {
    let service = Service::connect(&forge.host, &forge.slug)?;
    let current = service.current(&forge.host, &forge.slug, &finding)?;
    let recorded = current
        .as_ref()
        .is_some_and(|decision| decision.matches(kind, message));
    if !recorded && let Some(reason) = refusal {
        return Err(anyhow!(reason));
    }

    item.preview(kind.actions(), "reply", message);
    if dry_run {
        eprintln!("Dry run: no changes made.");
        return Ok(());
    }

    let reply = if recorded {
        None
    } else {
        let cutoff = current
            .as_ref()
            .map(|decision| decision.created_at.as_str());
        let reusable = disposition::reusable(item.own_replies(forge)?, message, cutoff);
        Some(if let Some(reply) = reusable {
            crate::verbose!("Reusing the earlier reply...");
            reply
        } else {
            crate::verbose!("Posting reply...");
            item.reply(forge, message)?
        })
    };
    let outcome = kind.outcome();
    let url = reply.as_ref().map(|reply| reply.url.as_str());
    let landed = if let Some(reply) = &reply {
        crate::verbose!("Recording {outcome} with the review service...");
        let key = disposition::key(&forge.host, &forge.slug, forge.pr, reply.id);
        let posted = format!("Reply posted ({})", reply.url);
        let stored = service
            .record(&finding.claim_id, &key, kind, message)
            .map_err(|error| partial_failure(&posted, error, kind, item.id, url))?;
        let recorded = format!("{posted} and {outcome} recorded with the review service");
        service
            .confirm(stored, &finding, kind, message)
            .map_err(|error| partial_failure(&recorded, error, kind, item.id, url))?;
        recorded
    } else {
        format!("The {outcome} disposition is already recorded with the review service")
    };
    crate::verbose!("Finishing the item...");
    item.finish(forge, kind)
        .map_err(|error| partial_failure(&landed, error, kind, item.id, url))?;
    crate::verbose!("{} {kind:?} #{}.", crate::success(), item.id);
    if let Some(url) = url {
        println!("{url}");
    }
    Ok(())
}
