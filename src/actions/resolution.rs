use super::status;
use crate::{
    forge::Forge,
    model::{Inline, Kind, Status, User},
    tools,
};
use anyhow::{Result, bail};
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn resolver<'a>(all: &'a [Inline], target: &'a Inline) -> Option<&'a User> {
    let anchor = target
        .native_key()
        .and_then(|key| {
            all.iter()
                .filter(|c| c.native_key() == Some(key))
                .min_by_key(|c| c.order())
        })
        .unwrap_or(target);
    anchor.resolver.as_ref()
}

fn siblings<'a>(all: &'a [Inline], target: &Inline) -> Option<Vec<&'a Inline>> {
    if target.user.ignored() || target.kind == Kind::Reply {
        return None;
    }
    let (review, line, path) = target.native_key()?;
    let mut found = Vec::new();
    for other in all {
        if other.id == target.id
            || other.kind == Kind::Reply
            || other.user.ignored()
            || other.native_review.is_some_and(|id| id != review)
            || (!other.path.is_empty() && other.path != path)
            || other.native_line.is_some_and(|n| n != line)
        {
            continue;
        }
        other.native_key()?;
        found.push(other);
    }
    found.sort_by_key(|c| c.id);
    Some(found)
}
fn unsupported(message: &str) -> Option<String> {
    static OLD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:unknown flag:\s*--json$|accepts 1 arg\(s\), received 3$|(?:unknown command|unrecognized subcommand)\b)").unwrap()
    });
    static MISSING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:this forgejo instance has )?no conversation-?resolution api\b")
            .unwrap()
    });
    let mut reason = None;
    for line in message.lines() {
        let line = line.trim();
        let line = if line
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("error:"))
        {
            line[6..].trim_start()
        } else {
            line
        };
        if OLD.is_match(line) {
            return Some("installed fgj does not support conversation resolution; install the j4k build v0.5.0-j4k.4 or newer".into());
        }
        if MISSING.is_match(line) {
            reason = Some(line.to_owned());
        }
    }
    reason
}
pub(super) const PRESERVED: &str =
    "conversation resolution belongs to another user and was preserved";
const UNKNOWN: &str =
    "conversation resolution was not attempted because its native grouping could not be determined";
const DEFERRED: &str = "conversation resolution deferred until its other findings settle";
enum Plan {
    Keep,
    Skip(&'static str),
    Resolve,
    Unresolve,
}
fn plan(forge: &Forge, id: u64, outcome: Status) -> Result<Plan> {
    let (_, reviews) = forge.reviews(forge.limit()?)?;
    let all = forge.published(&reviews)?;
    let target = all.iter().find(|c| c.id == id);
    let owner = target.and_then(|c| resolver(&all, c));
    if !outcome.settled() {
        return Ok(match owner {
            None => Plan::Keep,
            Some(user) if user.login.as_deref() == Some(forge.viewer()?) => Plan::Unresolve,
            Some(_) => Plan::Skip(PRESERVED),
        });
    }
    if owner.is_some() {
        return Ok(Plan::Keep);
    }
    let Some(others) = target.and_then(|c| siblings(&all, c)) else {
        return Ok(Plan::Skip(UNKNOWN));
    };
    for c in others {
        if !status(forge, c.id, Some(c))?.current.settled() {
            return Ok(Plan::Skip(DEFERRED));
        }
    }
    Ok(Plan::Resolve)
}
pub(super) fn complete(forge: &Forge, id: u64, outcome: Status) -> Result<()> {
    let action = match plan(forge, id, outcome)? {
        Plan::Keep => return Ok(()),
        Plan::Skip(reason) => {
            if outcome == Status::InProgress {
                bail!("Reopen failed: {reason}");
            }
            eprintln!("Note: {reason}.");
            return Ok(());
        }
        Plan::Resolve => "resolve",
        Plan::Unresolve => "unresolve",
    };
    if let Err(e) = tools::fgj(&[
        "--hostname",
        &forge.host,
        "pr",
        "review",
        action,
        &forge.pr.to_string(),
        &id.to_string(),
        "-R",
        &forge.slug,
        "--json",
    ]) {
        let Some(reason) = unsupported(&e.to_string()) else {
            return Err(e);
        };
        if outcome == Status::InProgress {
            bail!("Reopen skipped: {reason}");
        }
        eprintln!("Note: conversation resolution skipped - {reason}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RawInline;
    use serde_json::{Value, json};
    fn comment(raw: Value) -> Inline {
        serde_json::from_value::<RawInline>(raw)
            .unwrap()
            .normalize(7, "viewer")
    }
    #[test]
    fn native_resolution_uses_the_earliest_dated_anchor_then_lowest_id() {
        let all = [
            comment(
                json!({"id":1,"path":"a","position":2,"pull_request_review_id":7,"created_at":"invalid"}),
            ),
            comment(
                json!({"id":2,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z"}),
            ),
            comment(
                json!({"id":4,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z"}),
            ),
            comment(
                json!({"id":3,"path":"a","position":0,"original_position":0,"extra_lines_count":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"maintainer"}}),
            ),
        ];
        assert_eq!(resolver(&all, &all[0]).unwrap().author(), "maintainer");
    }
    #[test]
    fn same_line_findings_defer_resolution_but_other_reviews_sides_and_replies_do_not() {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(
                json!({"id":2,"path":"a","position":18,"extra_lines_count":2,"pull_request_review_id":7}),
            ),
            comment(json!({"id":3,"path":"a","position":20,"pull_request_review_id":8})),
            comment(json!({"id":4,"path":"a","original_position":20,"pull_request_review_id":7})),
            comment(
                json!({"id":5,"path":"a","position":20,"pull_request_review_id":7,"user":{"login":"viewer"},"body":"<!-- gh-feedback:reply-to:1 -->"}),
            ),
            comment(
                json!({"id":6,"path":"a","position":20,"pull_request_review_id":7,"user":{"login":"vercel"}}),
            ),
            comment(json!({"id":7,"path":"other"})),
            comment(json!({"id":8,"pull_request_review_id":8})),
        ];
        let ids: Vec<_> = siblings(&all, &all[0])
            .unwrap()
            .iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, [2]);
        assert!(siblings(&all, &all[5]).is_none());
    }
    #[test]
    fn ambiguous_grouping_skips_instead_of_resolving() {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":2,"path":"a","position":20})),
            comment(json!({"id":3,"pull_request_review_id":7})),
        ];
        assert!(siblings(&all, &all[0]).is_none());
        assert!(siblings(&all, &all[1]).is_none());
        assert!(siblings(&all[2..], &all[0]).is_none());
    }
    #[test]
    fn unsupported_does_not_hide_operational_errors() {
        assert_eq!(unsupported("connection reset by peer"), None);
        assert_eq!(unsupported("not allowed to mark this conversation"), None);
        assert_eq!(
            unsupported("request failed after remote said unknown command"),
            None
        );
        assert_eq!(
            unsupported("Error: unknown flag: --json").unwrap(),
            "installed fgj does not support conversation resolution; install the j4k build v0.5.0-j4k.4 or newer"
        );
        assert_eq!(
            unsupported("unknown command \"resolve\"").unwrap(),
            "installed fgj does not support conversation resolution; install the j4k build v0.5.0-j4k.4 or newer"
        );
        assert_eq!(
            unsupported("accepts 1 arg(s), received 3").unwrap(),
            "installed fgj does not support conversation resolution; install the j4k build v0.5.0-j4k.4 or newer"
        );
        assert_eq!(unsupported("unrelated\nError: this Forgejo instance has no conversation-resolution API (server version 1)\nUsage: ...").unwrap(),"this Forgejo instance has no conversation-resolution API (server version 1)");
    }
}
