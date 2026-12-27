use super::{Finish, Item, dismissed, refusal, reply_reference, report_reply};
use crate::{
    forge::{Forge, UpdateError},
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

const ACCOUNT_CHECK: &str = "If an earlier response named another account, inspect the reactions before changing any. Compare the token account with the login stored by fgj. Correct the login only if they differ.";

fn verification_requirements(disposition: Option<&str>) -> String {
    let identity = match disposition {
        Some(id) => format!("the current disposition ID is {id:?}"),
        None => "the warning gave a disposition ID and that ID is still current".to_owned(),
    };
    format!(
        "Continue only if the check succeeds, {identity}, and the action and message match. Otherwise, stop and review the finding again."
    )
}

fn restore_dismissal(id: u64) -> String {
    format!(
        "If a dismissal stopped partway, check the decision. Run {}. Stop and review the finding again if the decision does not match the warning.",
        plan(Kind::Dismissed).verification_command(id)
    )
}

fn not_dismissed(id: u64) -> String {
    format!(
        "Error: Your status on item #{id} is not dismissed. {ACCOUNT_CHECK}\n{}\nIf no dismissal is pending, use 'start {id}' on the same PR to continue work. This can reopen a conversation you resolved.",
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
                    "Error: #{id} is not a review-service finding. 'start' can clear your final status and reopen a conversation you resolved. To continue work, use 'start {id}' on the same PR."
                )
            },
            check: |id, status| match status {
                Status::Dismissed => Ok(Access::NewOrRecorded),
                s if s.done() => bail!(
                    "{} {ACCOUNT_CHECK} If you are resuming a dismissal and the warning gave no disposition ID, stop and review the finding again. {}\n{}",
                    super::already(id, s),
                    super::clear_status(id),
                    restore_dismissal(id)
                ),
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
    fn verified_retry(&self) -> String {
        format!(
            "After verification, rerun '{}' without --dry-run.",
            self.name
        )
    }

    fn manual_steps(&self) -> String {
        format!(
            "Do not run '{}' again without --dry-run.\n   Finish only the missing steps manually from the intended account: {}",
            self.name,
            super::manual_steps(self.finish.status())
        )
    }

    fn preview(&self) -> String {
        format!(
            "post or reuse a reply, record and confirm the {} with the review service, then {}",
            self.noun,
            self.finish.preview()
        )
    }

    fn verification_command(&self, id: u64) -> String {
        format!(
            "'{} {id} --dry-run --verbose' with the original message and any original --repo and --pr options",
            self.name
        )
    }

    fn verify(&self, id: u64, finding: &Finding) -> String {
        format!("Check {finding} using {}.", self.verification_command(id))
    }

    fn warning(&self, id: u64, finding: &Finding, failure: Failure) -> anyhow::Error {
        match failure {
            Failure::UnverifiedWrite { reply, error } => Self::format_warning(
                "The reply exists",
                error,
                &format!(
                    "The write is unverified and no disposition ID was confirmed. {} Then review the finding again. A matching message alone cannot verify your decision. Do not retry automatically: you could post another reply or override a newer decision.",
                    self.verify(id, finding)
                ),
                Some(reply),
            ),
            Failure::Recorded { receipt, error } => {
                self.recorded_warning(id, finding, receipt, UpdateError::Failed(error))
            }
        }
    }

    fn recorded_warning(
        &self,
        id: u64,
        finding: &Finding,
        receipt: Receipt,
        error: UpdateError,
    ) -> anyhow::Error {
        let outcome = self.outcome;
        let verify = self.verify(id, finding);
        let conditions = verification_requirements(Some(receipt.id()));
        let instruction = match &error {
            UpdateError::AccountMismatch(_) => format!(
                "Inspect the reactions.\n1. {verify}\n2. {conditions}\n3. {}",
                self.manual_steps()
            ),
            UpdateError::Failed(_) | UpdateError::Unchanged(_) => {
                format!("{verify}\n{conditions}\n{}", self.verified_retry())
            }
        };
        let (landed, reply) = match receipt {
            Receipt::Written { reply, .. } => (
                format!(
                    "The reply exists and the review service recorded the {outcome} disposition"
                ),
                Some(reply),
            ),
            Receipt::Existing { .. } => (
                format!("The {outcome} disposition was already recorded with the review service"),
                None,
            ),
        };
        Self::format_warning(&landed, error.into_report(), &instruction, reply)
    }

    fn format_warning(
        landed: &str,
        error: anyhow::Error,
        instruction: &str,
        reply: Option<crate::model::ReplyRef>,
    ) -> anyhow::Error {
        let mut warning =
            format!("Warning: {landed}, but a later step failed: {error:#}\n{instruction}");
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
    let id = item.id();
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
                plan.finish.preview()
            );
            if dry_run {
                crate::verbose!(
                    "If resuming an incomplete decision: {}\n- No unexpected account in a response: {}\n- Unexpected account in a response: {}",
                    verification_requirements(None),
                    plan.verified_retry(),
                    plan.manual_steps()
                );
            }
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
        return Err(plan.recorded_warning(id, &finding, receipt, error));
    }
    crate::verbose!("{} {kind:?} #{}.", crate::success(), item.id());
    if let Receipt::Written { reply, .. } = &receipt {
        report_reply(reply);
    }
    Ok(())
}

#[cfg(test)]
const MANUAL_DISMISSAL: &str = "Do not run 'dismiss' again without --dry-run.\n   Finish only the missing steps manually from the intended account: add hooray. Remove your other status reactions (eyes, confused, +1, -1, rocket). Resolve the inline conversation only if it is open, you can tell from Forgejo which findings belong to it, the target is not from vercel and your status on every other non-vercel finding in that conversation is one of: agreed, acknowledged, dismissed.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReplyRef;
    use crate::service::{FINDING_BODY, parse_inline_finding};

    const DISMISSAL_RECOVERY: &str = "If a dismissal stopped partway, check the decision. Run 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options. Stop and review the finding again if the decision does not match the warning.";

    fn finding() -> Finding {
        parse_inline_finding(Some(-2), "src/a.rs", FINDING_BODY).unwrap()
    }

    #[test]
    fn reopening_after_a_login_correction_clears_other_status_reactions() {
        assert_eq!(
            plan(Kind::Reopened).manual_steps(),
            "Do not run 'reopen' again without --dry-run.\n   Finish only the missing steps manually from the intended account: reopen the conversation if you resolved it, then add eyes. Remove your other status reactions (confused, +1, -1, rocket, hooray)."
        );
    }

    #[test]
    fn pending_reopen_explains_how_to_finish_a_partial_dismissal() -> Result<()> {
        let Access::RecordedOnly(reason) = (plan(Kind::Reopened).check)(301, Status::Pending)?
        else {
            panic!("a new reopening requires a dismissal");
        };
        assert_eq!(
            reason(301),
            format!(
                "Error: Your status on item #301 is not dismissed. If an earlier response named another account, inspect the reactions before changing any. Compare the token account with the login stored by fgj. Correct the login only if they differ.\n{DISMISSAL_RECOVERY}\nIf no dismissal is pending, use 'start 301' on the same PR to continue work. This can reopen a conversation you resolved."
            )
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
            format!(
                "Error: Item #301 is already \"acknowledged\". If an earlier response named another account, inspect the reactions before changing any. Compare the token account with the login stored by fgj. Correct the login only if they differ. If you are resuming a dismissal and the warning gave no disposition ID, stop and review the finding again. 'start' can reopen a conversation you resolved. To clear your final status, use 'start 301' on the same PR first.\n{DISMISSAL_RECOVERY}"
            )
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
                    reply: ReplyRef::new(501, Some("https://forge.test/#501".into())).unwrap(),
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
                        reply: ReplyRef::new(501, None).unwrap(),
                    },
                    error: anyhow!("confirmation timed out"),
                },
            )
            .to_string();
        assert_eq!(
            warning,
            "Warning: The reply exists and the review service recorded the dismissed disposition, but a later step failed: confirmation timed out\nCheck claim 01M71ZA6QAKR3HA7G41W0553BP in review 01M71ZA6QAKR3HA7G41W0553BN using 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options.\nContinue only if the check succeeds, the current disposition ID is \"D1\", and the action and message match. Otherwise, stop and review the finding again.\nAfter verification, rerun 'dismiss' without --dry-run.\nReply ID: 501"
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
            id: crate::model::ActionId::new(401).unwrap(),
            source: crate::actions::Source::Comment(Box::new(issue)),
        }
    }

    #[test]
    fn misplaced_reaction_does_not_advise_repeating_a_recorded_dismissal() {
        let server = MockServer::start();
        let write = server.mock(|when, then| {
            when.method(POST)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.status(201)
                .json_body(json!({"id":501,"user":{"login":"other"}}));
        });
        let error = fixture(&server).react(401, "hooray", true).unwrap_err();
        let warning = plan(Kind::Dismissed)
            .recorded_warning(
                401,
                &comment(-2).service_finding().unwrap(),
                Receipt::Existing { id: "D1".into() },
                error,
            )
            .to_string();
        write.assert();
        assert_eq!(
            warning
                .matches("compare the token account with the login stored by fgj")
                .count(),
            1,
            "{warning}"
        );
        assert!(
            warning.contains("landed as 'other' (ID 501), but fgj auth user names 'maintainer'")
                && warning.contains(&format!(r#"Inspect the reactions.
1. Check claim 01M71ZA6QAKR3HA7G41W0553BP in review 01M71ZA6QAKR3HA7G41W0553BN using 'dismiss 401 --dry-run --verbose' with the original message and any original --repo and --pr options.
2. Continue only if the check succeeds, the current disposition ID is "D1", and the action and message match. Otherwise, stop and review the finding again.
3. {MANUAL_DISMISSAL}"#)),
            "{warning}"
        );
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
            then.header("X-Total-Count","2").json_body(json!([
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
        assert_eq!(replies[0].reference.id(), 402);
        assert_eq!(replies[0].text, "New evidence");
        assert_eq!(
            replies[0].created_at.as_deref(),
            Some("2026-11-10T11:01:00Z")
        );
        Ok(())
    }

    #[test]
    fn recovery_rejects_an_invalid_reply_id_in_a_complete_listing() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/api/v1/repos/owner/repo/issues/7/comments");
            then.header("X-Total-Count", "1").json_body(json!([
                {"id":9007199254740992_u64,"html_url":"https://forge.test/reply","user":{"login":"maintainer"},"body":"> Replying to comment #401\n\nNew evidence"}
            ]));
        });
        let error = comment(-2).own_replies(&fixture(&server)).err().unwrap();
        assert_eq!(
            format!("{error:#}"),
            "invalid existing issue reply: invalid reply ID 9007199254740992 (expected 1..=9007199254740991) at https://forge.test/reply"
        );
    }

    #[test]
    fn recovery_rejects_a_zero_id_even_when_it_sorts_before_the_finding() {
        use crate::{
            actions::{Source, Thread},
            model::{RawInline, Review},
        };
        let server = MockServer::start();
        let review = Review {
            id: 10,
            ..Review::default()
        };
        let records:Vec<RawInline>=serde_json::from_value(json!([
            {"id":0,"user":{"login":"maintainer"},"body":"<!-- gh-feedback:reply-to:201 -->\n\nNew evidence","path":"src/a","position":3,"pull_request_review_id":10},
            {"id":201,"body":"Please fix","path":"src/a","position":3,"pull_request_review_id":10}
        ])).unwrap();
        let item = Item {
            id: crate::model::ActionId::new(201).unwrap(),
            source: Source::Thread(
                Thread::find(
                    records
                        .into_iter()
                        .map(|record| record.normalize(&review, "maintainer"))
                        .collect(),
                    201,
                )
                .unwrap(),
            ),
        };
        let error = item.own_replies(&fixture(&server)).err().unwrap();
        assert_eq!(
            format!("{error:#}"),
            "invalid existing inline reply: invalid reply ID 0 (expected 1..=9007199254740991)"
        );
    }

    #[test]
    fn recovery_cannot_rule_out_a_reply_from_a_short_comment_list() {
        let server = MockServer::start();
        let forge = fixture(&server);
        server.mock(|when, then| {
            when.path("/api/v1/repos/owner/repo/issues/7/comments");
            then.header("X-Total-Count", "1").json_body(json!([]));
        });
        let error = comment(-2).own_replies(&forge).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("cannot verify the full PR comment list")
        );
    }

    #[test]
    fn a_human_copy_cannot_dismiss_a_claim() {
        let item = comment(5);
        assert_eq!(item.service_finding(), None);
    }
}
