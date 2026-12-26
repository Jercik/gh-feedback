use super::{Finish, Item, dismissed, refusal, report_reply};
use crate::{
    forge::Forge,
    model::{ReplyRef, Status},
    service::{Decision, Failure, Kind, Receipt, Recovery},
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

fn not_dismissed(id: u64) -> String {
    format!(
        "Error: Item #{id} is not dismissed; 'reopen' reconsiders a dismissal. Use 'start' for other items."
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
            missing_finding: not_dismissed,
            check: |id, status| match status {
                Status::Dismissed => Ok(Access::NewOrRecorded),
                s if s.done() => bail!(not_dismissed(id)),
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

    fn warning(&self, id: u64, failure: Failure) -> anyhow::Error {
        let outcome = self.outcome;
        let recovery = failure.recovery();
        let Failure { receipt, error } = failure;
        let landed = match &receipt {
            Receipt::Posted(reply) => posted(reply),
            Receipt::Recorded(reply) => {
                format!(
                    "{} and {outcome} recorded with the review service",
                    posted(reply)
                )
            }
            Receipt::AlreadyRecorded => {
                format!("The {outcome} disposition is already recorded with the review service")
            }
        };
        let mut warning = format!("Warning: {landed}, but a later step failed: {error:#}");
        if recovery != Recovery::InspectClaim {
            warning.push_str(&format!(
                "\nRerun '{} {id}' with the same message and any original --repo and --pr options to complete the missing steps.",
                self.name
            ));
            if recovery == Recovery::RetryMayPost {
                warning.push_str(
                    " A retry may post another reply if it cannot identify the earlier one.",
                );
            }
        }
        if let Some(url) = receipt.reply().and_then(ReplyRef::url) {
            warning.push_str(&format!("\nReply URL: {url}"));
        }
        anyhow!(warning)
    }
}

fn posted(reply: &ReplyRef) -> String {
    match reply.url() {
        Some(url) => format!("Reply posted ({url})"),
        None => format!("Reply #{} posted", reply.id),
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

    let decision = Decision::read(forge, finding, kind, message)?;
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
        crate::write_diagnostic(format_args!("Dry run: no changes made."));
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
                .map_err(|failure| plan.warning(id, failure))?
        }
    };
    crate::verbose!("Finishing the item...");
    if let Err(error) = plan.finish.apply(&transition) {
        return Err(plan.warning(id, receipt.failure(error)));
    }
    crate::verbose!("{} {kind:?} #{}.", crate::success(), item.id);
    if let Some(reply) = receipt.reply() {
        report_reply(reply);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finishing_an_existing_decision_needs_no_reply_url() {
        assert_eq!(
            plan(Kind::Reopened)
                .warning(301, Receipt::AlreadyRecorded.failure(anyhow!("timeout")))
                .to_string(),
            "Warning: The reopened disposition is already recorded with the review service, but a later step failed: timeout\nRerun 'reopen 301' with the same message and any original --repo and --pr options to complete the missing steps."
        );
    }

    #[test]
    fn a_failed_write_after_a_reply_reports_the_url_and_how_to_resume() {
        let failure = Receipt::Posted(ReplyRef {
            id: 501,
            url: Some("https://forge.test/#501".into()),
        })
        .failure(anyhow!(
            "Review service POST /v1/claims/C1/dispositions failed (503)"
        ));
        let warning = plan(Kind::Reopened).warning(301, failure);
        assert_eq!(
            warning.to_string(),
            "Warning: Reply posted (https://forge.test/#501), but a later step failed: Review service POST /v1/claims/C1/dispositions failed (503)\nRerun 'reopen 301' with the same message and any original --repo and --pr options to complete the missing steps. A retry may post another reply if it cannot identify the earlier one.\nReply URL: https://forge.test/#501"
        );
    }

    #[test]
    fn a_reused_reply_without_a_url_is_identified_by_comment_id() {
        let prior = crate::model::PriorReply {
            reference: ReplyRef { id: 501, url: None },
            text: "The issue is fixed".into(),
            created_at: None,
        };
        let selected = crate::service::reusable(vec![prior], "The issue is fixed", None).unwrap();
        let receipt = Receipt::Posted(selected);
        assert_eq!(receipt.reply().unwrap().url(), None);
        let warning = plan(Kind::Dismissed).warning(301, receipt.failure(anyhow!("timeout")));
        assert_eq!(
            warning.to_string(),
            "Warning: Reply #501 posted, but a later step failed: timeout\nRerun 'dismiss 301' with the same message and any original --repo and --pr options to complete the missing steps. A retry may post another reply if it cannot identify the earlier one."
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
    fn a_standalone_dismissal_can_be_reopened_with_an_existing_pr_reply() -> Result<()> {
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
        let selected =
            crate::service::reusable(replies, "New evidence", Some("2026-11-10T11:00:00Z"))
                .unwrap();
        assert_eq!(selected.id, 402);
        Ok(())
    }

    #[test]
    fn a_human_copy_cannot_dismiss_a_claim() {
        let item = comment(5);
        assert_eq!(item.service_finding(), None);
    }
}
