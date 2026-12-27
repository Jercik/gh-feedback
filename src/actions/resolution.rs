use crate::{
    forge::Forge,
    model::{Inline, Kind, Status, User, ViewerState},
    tools, write_diagnostic,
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
    if target.kind == Kind::Reply {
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
    const ERROR_PREFIX: &str = "error:";
    static OLD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)^(?:unknown flag:\s*--json|accepts 1 arg\(s\), received 3|(?:unknown command|unrecognized subcommand) "(?:un)?resolve"(?: for "fgj pr review")?)$"#).expect("valid old client pattern")
    });
    static MISSING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:this forgejo instance has )?no conversation-?resolution api\b")
            .expect("valid missing API pattern")
    });
    let mut reason = None;
    for (index, line) in message.lines().enumerate() {
        let line = line.trim();
        let line = line
            .split_at_checked(ERROR_PREFIX.len())
            .filter(|(prefix, _)| prefix.eq_ignore_ascii_case(ERROR_PREFIX))
            .map_or(line, |(_, rest)| rest.trim_start());
        if index == 0 && OLD.is_match(line) {
            return Some(format!(
                "installed fgj does not support conversation resolution; install the j4k build {} or newer",
                tools::FGJ_MINIMUM
            ));
        }
        if MISSING.is_match(line) {
            reason = Some(line.to_owned());
        }
    }
    reason
}
pub(super) const PRESERVED: &str =
    "conversation resolution belongs to another user and was preserved";

enum SkipReason {
    Preserved,
    UnknownGrouping,
    IgnoredAuthor,
    UnsettledSiblings,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Preserved => f.write_str(PRESERVED),
            Self::UnknownGrouping => f.write_str("conversation resolution was not attempted because its native grouping could not be determined"),
            Self::IgnoredAuthor => write!(f, "acting on a finding from {} does not resolve its conversation", User::IGNORED_LOGIN),
            Self::UnsettledSiblings => f.write_str("conversation resolution deferred until its other findings settle"),
        }
    }
}

fn sibling_requirements() -> String {
    let ignored = User::IGNORED_LOGIN;
    let statuses = Status::SETTLED.map(Status::as_str).join(", ");
    format!(
        "the target is not from {ignored} and your status on every other non-{ignored} finding in that conversation is one of: {statuses}"
    )
}

pub(super) fn preview() -> String {
    format!(
        "tries to resolve the inline conversation only if it is open, the CLI can determine which findings belong to it, {}. Check stderr for skipped resolution",
        sibling_requirements()
    )
}

pub(super) fn recovery(outcome: Status) -> String {
    if outcome.settled() {
        format!(
            "Resolve the inline conversation only if it is open, you can tell from Forgejo which findings belong to it, {}.",
            sibling_requirements()
        )
    } else {
        "Reopen the inline conversation only if you are still the resolver.".into()
    }
}

enum Plan {
    Keep,
    Skip(SkipReason),
    Resolve,
    Unresolve,
}
fn plan(forge: &Forge, id: u64, outcome: Status) -> Result<Plan> {
    let (_, reviews) = forge.reviews()?;
    let all = forge.published(&reviews, forge.viewer()?)?;
    let target = all.iter().find(|c| c.id == id);
    let Some(target) = target else {
        if outcome.settled() {
            return Ok(Plan::Skip(SkipReason::UnknownGrouping));
        }
        let reason = format!("could not find inline comment #{id} while checking its resolution");
        if outcome == Status::InProgress {
            bail!("Reopen failed: {reason}");
        }
        bail!(reason);
    };
    if !outcome.settled() {
        return Ok(match resolver(&all, target) {
            None => Plan::Keep,
            Some(user) if user.login.as_deref() == Some(forge.viewer()?) => Plan::Unresolve,
            Some(_) => Plan::Skip(SkipReason::Preserved),
        });
    }
    settlement_plan(&all, target, |sibling| {
        Ok(ViewerState::for_viewer(
            forge.reactions_or_empty_on_404(sibling.id)?,
            forge.viewer()?,
            sibling.service_finding.is_some(),
        )
        .status)
    })
}

fn settlement_plan(
    all: &[Inline],
    target: &Inline,
    status: impl Fn(&Inline) -> Result<Status>,
) -> Result<Plan> {
    if resolver(all, target).is_some() {
        return Ok(Plan::Keep);
    }
    if target.user.ignored() {
        return Ok(Plan::Skip(SkipReason::IgnoredAuthor));
    }
    let Some(others) = siblings(all, target) else {
        return Ok(Plan::Skip(SkipReason::UnknownGrouping));
    };
    for sibling in others {
        if !status(sibling)?.settled() {
            return Ok(Plan::Skip(SkipReason::UnsettledSiblings));
        }
    }
    Ok(Plan::Resolve)
}
pub(super) fn complete(forge: &Forge, id: u64, outcome: Status) -> Result<()> {
    let skipped = match apply(forge, id, outcome)? {
        None => return Ok(()),
        Some(reason) => reason,
    };
    if outcome == Status::InProgress {
        match skipped {
            Skipped::Policy(reason) => bail!("Reopen failed: {reason}"),
            Skipped::Unsupported(reason) => bail!("Reopen skipped: {reason}"),
        }
    }
    match skipped {
        Skipped::Policy(reason) => write_diagnostic(format_args!("Note: {reason}.")),
        Skipped::Unsupported(reason) => {
            write_diagnostic(format_args!(
                "Note: conversation resolution skipped - {reason}"
            ));
        }
    }
    Ok(())
}

enum Skipped {
    Policy(SkipReason),
    Unsupported(String),
}

pub(super) fn snapshot(slug: &str, pr: u64) -> String {
    format!("pr-feedback snapshot --repo {slug} --pr {pr}")
}

fn ack_recovery(id: u64, slug: &str, pr: u64) -> String {
    format!(
        "Warning: Forgejo may already have resolved the conversation for #{id}. Run '{}'. Before retrying ack, check the resolver and your reactions in a stable snapshot (exit 0).",
        snapshot(slug, pr)
    )
}

fn apply(forge: &Forge, id: u64, outcome: Status) -> Result<Option<Skipped>> {
    let action = match plan(forge, id, outcome)? {
        Plan::Keep => return Ok(None),
        Plan::Skip(reason) => return Ok(Some(Skipped::Policy(reason))),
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
        let Some(reason) = e
            .downcast_ref::<tools::CommandFailure>()
            .and_then(|failure| unsupported(&failure.diagnostic))
        else {
            if outcome == Status::Acknowledged {
                return Err(e.context(ack_recovery(id, &forge.slug, forge.pr)));
            }
            return Err(e);
        };
        return Ok(Some(Skipped::Unsupported(reason)));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RawInline;
    use serde_json::{Value, json};
    #[test]
    fn ambiguous_ack_points_to_the_affected_pull_request() {
        let warning = ack_recovery(401, "owner/repo", 7);
        assert!(warning.contains("#401"));
        assert!(warning.contains("'pr-feedback snapshot --repo owner/repo --pr 7'"));
    }

    fn comment(raw: Value) -> Inline {
        serde_json::from_value::<RawInline>(raw).unwrap().normalize(
            &crate::model::Review {
                id: 7,
                ..Default::default()
            },
            "viewer",
        )
    }
    #[test]
    fn native_resolution_uses_the_earliest_dated_anchor_then_lowest_id() {
        let all = [
            comment(
                json!({"id":1,"path":"a","position":2,"pull_request_review_id":7,"created_at":"invalid"}),
            ),
            comment(
                json!({"id":4,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"first"}}),
            ),
            comment(
                json!({"id":3,"path":"a","position":0,"original_position":0,"extra_lines_count":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"maintainer"}}),
            ),
            comment(
                json!({"id":5,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"last-tied"}}),
            ),
            comment(
                json!({"id":2,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z","resolver":{"login":"later"}}),
            ),
        ];
        assert_eq!(resolver(&all, &all[0]).unwrap().author(), "maintainer");
    }
    #[test]
    fn siblings_exclude_other_reviews_sides_replies_and_ignored_authors() {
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
    }
    #[test]
    fn resolution_depends_on_non_ignored_siblings_in_the_same_conversation() -> Result<()> {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":2,"path":"a","position":20,"pull_request_review_id":7})),
            comment(
                json!({"id":3,"path":"a","position":20,"pull_request_review_id":7,"user":{"login":"vercel"}}),
            ),
            comment(json!({"id":4,"path":"b","pull_request_review_id":7})),
        ];
        let status = |sibling: &Inline| match sibling.id {
            1 => Ok(Status::Pending),
            2 => Ok(Status::Agreed),
            id => panic!("unexpected status request for #{id}"),
        };
        assert!(matches!(
            settlement_plan(&all, &all[1], status)?,
            Plan::Skip(SkipReason::UnsettledSiblings)
        ));
        assert!(matches!(
            settlement_plan(&all, &all[0], status)?,
            Plan::Resolve
        ));
        let Plan::Skip(reason @ SkipReason::IgnoredAuthor) =
            settlement_plan(&all, &all[2], status)?
        else {
            panic!("an ignored author cannot trigger resolution")
        };
        assert_eq!(
            reason.to_string(),
            "acting on a finding from vercel does not resolve its conversation"
        );
        assert!(matches!(
            settlement_plan(&all, &all[3], status)?,
            Plan::Skip(SkipReason::UnknownGrouping)
        ));
        Ok(())
    }

    #[test]
    fn siblings_are_unknown_when_grouping_is_ambiguous() {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":2,"path":"a","position":20})),
            comment(json!({"id":3,"pull_request_review_id":7})),
        ];
        assert!(siblings(&all[..2], &all[0]).is_none());
        assert!(siblings(&all, &all[1]).is_none());
        assert!(siblings(&all[2..], &all[0]).is_none());
    }
    #[test]
    fn unsupported_does_not_hide_operational_errors() {
        assert_eq!(unsupported("connection reset by peer"), None);
        assert_eq!(unsupported("unknown command \"login\""), None);
        assert_eq!(
            unsupported("request failed\nunknown command \"resolve\""),
            None
        );
        assert!(
            unsupported("Error: unknown command \"unresolve\" for \"fgj pr review\"\nUsage: ...")
                .is_some()
        );
        assert_eq!(unsupported("not allowed to mark this conversation"), None);
        assert_eq!(
            unsupported("request failed after remote said unknown command \"resolve\""),
            None
        );
        assert_eq!(
            unsupported("request failed after remote said no conversation-resolution API"),
            None
        );
        assert_eq!(
            unsupported("Error: unknown flag: --json").unwrap(),
            "installed fgj does not support conversation resolution; install the j4k build v0.6.1-j4k.4 or newer"
        );
        assert_eq!(
            unsupported("unknown command \"resolve\"").unwrap(),
            "installed fgj does not support conversation resolution; install the j4k build v0.6.1-j4k.4 or newer"
        );
        assert_eq!(
            unsupported("accepts 1 arg(s), received 3").unwrap(),
            "installed fgj does not support conversation resolution; install the j4k build v0.6.1-j4k.4 or newer"
        );
        assert_eq!(unsupported("unrelated\nError: this Forgejo instance has no conversation-resolution API (server version 1)\nUsage: ...").unwrap(),"this Forgejo instance has no conversation-resolution API (server version 1)");
    }
}
