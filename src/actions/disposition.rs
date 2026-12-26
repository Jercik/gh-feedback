use super::{Finish, Item, dismissed, refusal, reply_reference, report_reply};
use crate::{
    forge::Forge,
    model::Status,
    service::{Decision, Failure, Finding, Kind, Receipt},
};
use anyhow::{Context, Result, anyhow, bail};

pub(super) struct Plan {
    pub(super) name: &'static str,
    purpose: &'static str,
    noun: &'static str,
    outcome: &'static str,
    finish: Finish,
    missing_finding: fn(u64) -> String,
    check: fn(u64, Status) -> Result<Access>,
}

enum Access {
    NewOrRecorded,
    RecordedOnly(fn(u64) -> String),
}

fn restore_dismissal(id: u64) -> String {
    format!(
        "If the dismissal reaction failed, check {}. Retry 'dismiss' only if the check succeeds, the disposition ID from the original warning is still current and the action and message match. Otherwise, review the finding again.",
        plan(Kind::Dismissed).verification_command(id)
    )
}

fn not_dismissed(id: u64) -> String {
    format!(
        "Error: Your status on item #{id} is not dismissed. To work on it without a pending dismissal, use 'start {id}' on the same PR. {}",
        restore_dismissal(id)
    )
}

pub(super) fn plan(kind: Kind) -> Plan {
    match kind {
        Kind::Dismissed => Plan {
            name: "dismiss",
            purpose: "Reject a review-service finding until it is reopened",
            noun: "dismissal",
            outcome: "dismissed",
            finish: Finish::Settle(Status::Dismissed),
            missing_finding: |id| {
                format!("Error: #{id} is not a review-service finding; use 'disagree'.")
            },
            check: |id, status| match status {
                Status::Dismissed => Ok(Access::RecordedOnly(dismissed)),
                s if s.done() => bail!(refusal(id, s)),
                _ => Ok(Access::NewOrRecorded),
            },
        },
        Kind::Reopened => Plan {
            name: "reopen",
            purpose: "Reconsider a dismissed review-service finding",
            noun: "reopening",
            outcome: "reopened",
            finish: Finish::Start,
            missing_finding: |id| {
                format!(
                    "Error: #{id} is not a review-service finding. Use 'start {id}' to work on the item."
                )
            },
            check: |id, status| match status {
                Status::Dismissed => Ok(Access::NewOrRecorded),
                s if s.done() => bail!("{} {}", refusal(id, s), restore_dismissal(id)),
                _ => Ok(Access::RecordedOnly(not_dismissed)),
            },
        },
    }
}

pub fn help(kind: Kind) -> String {
    let plan = plan(kind);
    format!("{} ({})", plan.purpose, plan.preview())
}

impl Plan {
    fn remaining(&self) -> String {
        match self.finish {
            Finish::Start => self.finish.preview(),
            Finish::Settle(_) => format!("add {}", self.finish.preview()),
        }
    }

    fn preview(&self) -> String {
        format!(
            "post or reuse a reply, record and confirm the {} with the review service, then {}",
            self.noun,
            self.remaining()
        )
    }

    fn verification_command(&self, id: u64) -> String {
        format!(
            "'{} {id} --dry-run --verbose' with the original message and any original --repo and --pr options",
            self.name
        )
    }

    fn warning(&self, id: u64, finding: &Finding, failure: Failure) -> anyhow::Error {
        let outcome = self.outcome;
        let (landed, error, instruction, reply) = match failure {
            Failure::UnverifiedWrite { reply, error } => (
                "The reply exists".into(),
                error,
                "The write is unverified. Do not retry automatically: you could post another reply or override a newer decision.".to_owned(),
                Some(reply),
            ),
            Failure::Recorded { receipt, error } => {
                let instruction = format!("Resume only if the check succeeds, the current disposition ID is {:?} and the action and message match.", receipt.id());
                let (landed, reply) = match receipt {
                    Receipt::Written { reply, .. } => (
                        format!("The reply exists and the review service recorded the {outcome} disposition"),
                        Some(reply),
                    ),
                    Receipt::Existing { .. } => (
                        format!("The {outcome} disposition was already recorded with the review service"),
                        None,
                    ),
                };
                (landed, error, instruction, reply)
            }
        };
        let mut warning = format!(
            "Warning: {landed}, but a later step failed: {error:#}\nCheck {finding} using {}. {instruction}",
            self.verification_command(id)
        );
        if let Some(reply) = reply {
            warning.push_str(&format!("\n{}", reply_reference(&reply)));
        }
        anyhow!(warning)
    }
}

pub(super) fn dispose(
    forge: &Forge,
    item: &Item,
    kind: Kind,
    message: &str,
    dry_run: bool,
) -> Result<()> {
    let id = item.id;
    let plan = plan(kind);
    let finding = item
        .confirmed_service_finding(forge)?
        .with_context(|| (plan.missing_finding)(id))?;
    let transition = item.transition(forge)?;
    let access = (plan.check)(id, transition.status())?;

    let decision = Decision::read(forge, &finding, kind, message)?;
    crate::verbose!("{}", decision.current_decision());
    match &decision {
        Decision::Recorded(_) => {
            item.found();
            crate::verbose!(
                "Recorded with the review service. Remaining actions: {}",
                plan.remaining()
            );
        }
        Decision::Pending(_) => {
            if let Access::RecordedOnly(reason) = access {
                bail!(reason(id));
            }
            item.preview(&plan.preview(), "reply", message);
        }
    }
    if dry_run {
        return Ok(());
    }

    let receipt = match decision {
        Decision::Recorded(receipt) => receipt,
        Decision::Pending(pending) => {
            let reply = if let Some(reply) = pending.reusable(item.own_replies(forge)?) {
                crate::verbose!("Reusing the earlier reply...");
                reply
            } else {
                crate::verbose!("Posting reply...");
                item.reply(forge, message)?
            };
            crate::verbose!("Recording {} with the review service...", plan.outcome);
            pending
                .record(reply)
                .map_err(|failure| plan.warning(id, &finding, failure))?
        }
    };
    crate::verbose!("Finishing the item...");
    if let Err(error) = plan.finish.apply(&transition) {
        return Err(plan.warning(id, &finding, Failure::Recorded { receipt, error }));
    }
    crate::verbose!("{} {kind:?} #{}.", crate::success(), item.id);
    if let Receipt::Written { reply, .. } = &receipt {
        report_reply(reply);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReplyRef;
    use crate::service::{FINDING_BODY, parse_inline_finding};

    fn finding() -> Finding {
        parse_inline_finding(Some(-2), "src/a.rs", FINDING_BODY).unwrap()
    }

    #[test]
    fn pending_reopen_explains_how_to_finish_a_partial_dismissal() -> Result<()> {
        let Access::RecordedOnly(reason) = (plan(Kind::Reopened).check)(301, Status::Pending)?
        else {
            panic!("a new reopening requires a dismissal");
        };
        assert_eq!(
            reason(301),
            "Error: Your status on item #301 is not dismissed. To work on it without a pending dismissal, use 'start 301' on the same PR. If the dismissal reaction failed, check 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options. Retry 'dismiss' only if the check succeeds, the disposition ID from the original warning is still current and the action and message match. Otherwise, review the finding again."
        );
        Ok(())
    }

    #[test]
    fn reopening_after_acknowledgment_requires_start_before_restoring_a_dismissal() {
        let error = (plan(Kind::Reopened).check)(301, Status::Acknowledged)
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "Error: Item #301 is already \"acknowledged\". 'start' can reopen a conversation you resolved. To clear your final status, use 'start 301' on the same PR first. If the dismissal reaction failed, check 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options. Retry 'dismiss' only if the check succeeds, the disposition ID from the original warning is still current and the action and message match. Otherwise, review the finding again."
        );
    }

    #[test]
    fn finishing_an_existing_decision_needs_no_reply_url() {
        let warning = plan(Kind::Reopened)
            .warning(
                301,
                &finding(),
                Failure::Recorded {
                    receipt: Receipt::Existing { id: "D1".into() },
                    error: anyhow!("timeout"),
                },
            )
            .to_string();
        assert!(
            warning.contains("reopened disposition was already recorded"),
            "{warning}"
        );
        assert!(!warning.contains("reply"), "{warning}");
    }

    #[test]
    fn a_failed_write_after_a_reply_reports_the_url_and_warns_against_repeating_it() {
        let warning = plan(Kind::Reopened)
            .warning(
                301,
                &finding(),
                Failure::UnverifiedWrite {
                    reply: ReplyRef {
                        id: 501,
                        url: Some("https://forge.test/#501".into()),
                    },
                    error: anyhow!("write failed"),
                },
            )
            .to_string();
        assert!(
            warning.starts_with("Warning: The reply exists, but a later step failed: write failed"),
            "{warning}"
        );
        assert!(
            warning.contains(
                "Check claim 01M71ZA6QAKR3HA7G41W0553BP in review 01M71ZA6QAKR3HA7G41W0553BN"
            ),
            "{warning}"
        );
        assert!(warning.contains("Do not retry automatically"), "{warning}");
        assert!(
            warning.ends_with("Reply URL: https://forge.test/#501"),
            "{warning}"
        );
    }

    #[test]
    fn confirmation_failure_reports_the_recorded_decision_and_existing_reply_id() {
        let warning = plan(Kind::Dismissed)
            .warning(
                301,
                &finding(),
                Failure::Recorded {
                    receipt: Receipt::Written {
                        id: "D1".into(),
                        reply: ReplyRef { id: 501, url: None },
                    },
                    error: anyhow!("confirmation timed out"),
                },
            )
            .to_string();
        assert_eq!(
            warning,
            "Warning: The reply exists and the review service recorded the dismissed disposition, but a later step failed: confirmation timed out\nCheck claim 01M71ZA6QAKR3HA7G41W0553BP in review 01M71ZA6QAKR3HA7G41W0553BN using 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options. Resume only if the check succeeds, the current disposition ID is \"D1\" and the action and message match.\nReply ID: 501"
        );
    }
}

#[cfg(test)]
mod standalone {
    use super::*;
    use crate::forge::fixture;
    use httpmock::prelude::*;
    use serde_json::json;

    fn comment(author: i64) -> Item {
        let issue = serde_json::from_value(json!({
            "id":401, "user":{"id":author,"login":"forgejo-actions"}, "body":crate::service::FINDING_BODY
        }))
        .unwrap();
        Item {
            id: 401,
            source: crate::actions::Source::Comment(Box::new(issue)),
        }
    }

    #[test]
    fn a_standalone_dismissal_allows_reopening_and_finds_only_the_viewers_replies() -> Result<()> {
        let server = MockServer::start();
        let forge = fixture(&server);
        server.mock(|when, then| {
            when.path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.json_body(json!([{"user":{"login":"maintainer"},"content":"hooray"}]));
        });
        server.mock(|when, then| {
            when.path("/api/v1/repos/owner/repo/issues/7/comments");
            then.json_body(json!([
                {"id":402,"user":{"login":"maintainer"},"created_at":"2026-11-10T11:01:00Z","body":"> Replying to comment #401\n\nNew evidence"},
                {"id":403,"user":{"login":"other"},"created_at":"2026-11-10T11:02:00Z","body":"> Replying to comment #401\n\nNew evidence"}
            ]));
        });
        let item = comment(-2);
        assert!(item.confirmed_service_finding(&forge)?.is_some());
        let transition = item.transition(&forge)?;
        assert_eq!(transition.status(), Status::Dismissed);
        assert!(matches!(
            (plan(Kind::Reopened).check)(401, transition.status())?,
            Access::NewOrRecorded
        ));
        let replies = item.own_replies(&forge)?;
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].reference.id, 402);
        assert_eq!(replies[0].text, "New evidence");
        assert_eq!(
            replies[0].created_at.as_deref(),
            Some("2026-11-10T11:01:00Z")
        );
        Ok(())
    }

    #[test]
    fn a_human_copy_cannot_dismiss_a_claim() {
        let item = comment(5);
        assert_eq!(item.service_finding(), None);
    }
}
