use super::{
    Item, Prepared, ReopenOrigin, dismissal_steps, dismissed,
    recovery::{OwnershipCheck, Recovery},
    refusal, reopen_steps, reply_reference, report_reply,
};
use crate::{
    forge::{Forge, UpdateError},
    model::Status,
    service::{Decision, Failure, Finding, Kind, Receipt, Service},
};
use anyhow::{Context, Result, anyhow, bail};

pub(super) struct Plan {
    pub(super) name: &'static str,
    purpose: &'static str,
    noun: &'static str,
    outcome: &'static str,
    kind: Kind,
    missing_finding: fn(u64) -> String,
    check: fn(u64, Status) -> Result<Access>,
}

enum Access {
    NewOrRecorded,
    RecordedOnly(fn(u64) -> String),
}

const ACCOUNT_CHECK: &str = "If an earlier response named another account, inspect the reactions before changing any. Compare the token account with the login stored by fgj. Correct the login only if they differ.";

const NO_DISPOSITION_ID_STOP: &str = "If you are resuming a dismissal and the warning gave no disposition ID, stop and review the finding again.";

fn restore_dismissal(id: u64) -> String {
    format!(
        "If a dismissal stopped partway, check the decision. Run {}. Stop and review the finding again if the decision does not match the warning.",
        plan(Kind::Dismissed).verification_command(id)
    )
}

fn not_dismissed(id: u64) -> String {
    format!(
        "Error: Your status on item #{id} is not dismissed. {ACCOUNT_CHECK} {NO_DISPOSITION_ID_STOP}\n{}\nIf no dismissal is pending, use 'start {id}' on the same PR to continue work. This can reopen a conversation you resolved.",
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
            kind,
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
            kind,
            missing_finding: |id| {
                format!(
                    "Error: #{id} is not a review-service finding. 'start' can clear your final status and reopen a conversation you resolved. To continue work, use 'start {id}' on the same PR."
                )
            },
            check: |id, status| match status {
                Status::Dismissed => Ok(Access::NewOrRecorded),
                s if s.done() => bail!(
                    "{} {ACCOUNT_CHECK} {NO_DISPOSITION_ID_STOP} {}\n{}",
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
    format!("{} ({})", plan.purpose, plan.preview(&plan.kind.preview()))
}

impl Plan {
    fn verified_retry(&self, context: &Recovery) -> String {
        context.verified_retry(self.name, self.kind)
    }

    fn manual_steps(&self, context: &Recovery) -> String {
        context.manual_disposition(self.name, self.kind)
    }

    fn preview(&self, steps: &str) -> String {
        format!(
            "post or reuse a reply, record and confirm the {} with the review service, then {}",
            self.noun, steps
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

    fn warning(&self, context: &Recovery, finding: &Finding, failure: Failure) -> anyhow::Error {
        match failure {
            Failure::UnverifiedWrite { reply, error } => Self::format_warning(
                "The reply exists",
                error,
                &format!(
                    "The write is unverified and no disposition ID was confirmed. {} Then review the finding again. A matching message alone cannot verify your decision. Do not retry automatically: you could post another reply or override a newer decision.",
                    self.verify(context.id, finding)
                ),
                Some(&reply),
            ),
            Failure::Recorded { receipt, error } => {
                self.recorded_warning(context, finding, receipt, UpdateError::Failed(error))
            }
        }
    }

    fn recorded_warning(
        &self,
        context: &Recovery,
        finding: &Finding,
        receipt: Receipt,
        error: UpdateError,
    ) -> anyhow::Error {
        let outcome = self.outcome;
        let verify = self.verify(context.id, finding);
        let conditions = context.verification_requirements(self.kind, Some(receipt.id()));
        let instruction = match &error {
            UpdateError::AccountMismatch(_) => format!(
                "Inspect the reactions.\n1. {verify}\n2. {conditions}\n3. {}",
                self.manual_steps(context)
            ),
            UpdateError::Failed(_) | UpdateError::Unchanged(_) => format!(
                "{verify}\n{conditions}\nIf any response, including an earlier one, named an unexpected account, do not rerun '{}' without --dry-run, even after correcting the login. Follow the steps under \"Unexpected account in a response\" in that dry run's output instead.\nIf no response did:\n{}",
                self.name,
                self.verified_retry(context)
            ),
        };
        let reply = receipt.reply();
        let landed = if reply.is_some() {
            format!("The reply exists and the review service recorded the {outcome} disposition")
        } else {
            format!("The {outcome} disposition was already recorded with the review service")
        };
        Self::format_warning(&landed, error.into_report(), &instruction, reply)
    }

    fn format_warning(
        landed: &str,
        error: anyhow::Error,
        instruction: &str,
        reply: Option<&crate::model::ReplyRef>,
    ) -> anyhow::Error {
        let mut warning =
            format!("Warning: {landed}, but a later step failed: {error:#}\n{instruction}");
        if let Some(reply) = reply {
            warning.push_str(&format!("\n{}", reply_reference(reply)));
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
    connect: impl FnOnce() -> Result<Service>,
) -> Result<()> {
    let id = item.id();
    let plan = plan(kind);
    let finding = item
        .confirmed_service_finding(forge)?
        .with_context(|| (plan.missing_finding)(id))?;
    let recovery = || item.recovery(super::recovery::snapshot(forge));
    let transition = item.transition(forge)?;
    let access = (plan.check)(id, transition.status())?;

    let read = || Decision::check(connect()?, forge.pr, &finding, kind, message);
    let steps = match plan.kind {
        Kind::Dismissed => dismissal_steps(),
        Kind::Reopened => match transition.start_plan() {
            Ok(start) => reopen_steps((start, ReopenOrigin::Recorded)),
            Err(error) => {
                let lookup = dry_run.then(|| read().map(|decision| decision.current_decision()));
                return Err(OwnershipCheck::Reopen(lookup).refusal(error));
            }
        },
    };
    let prepared = Prepared {
        transition: &transition,
        steps,
    };
    let decision = read()?;
    crate::verbose!("{}", decision.current_decision());
    match &decision {
        Decision::Recorded(_) => {
            item.found();
            crate::verbose!(
                "Recorded with the review service. Remaining actions: {}",
                prepared.preview()
            );
            if dry_run {
                let context = recovery();
                crate::verbose!(
                    "If resuming an incomplete decision: {}\n- No unexpected account in a response: {}\n- Unexpected account in a response: {}",
                    context.verification_requirements(kind, None),
                    plan.verified_retry(&context),
                    plan.manual_steps(&context)
                );
            }
        }
        Decision::Pending(_) => {
            if let Access::RecordedOnly(reason) = access {
                bail!(reason(id));
            }
            item.preview(&plan.preview(&prepared.preview()), "reply", message);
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
                .map_err(|failure| plan.warning(&recovery(), &finding, failure))?
        }
    };
    crate::verbose!("Finishing the item...");
    if let Err(error) = prepared.apply() {
        return Err(plan.recorded_warning(&recovery(), &finding, receipt, error));
    }
    crate::verbose!("{} {kind:?} #{}.", crate::success(), item.id());
    if let Some(reply) = receipt.reply() {
        report_reply(reply);
    }
    Ok(())
}

#[cfg(test)]
const MANUAL_DISMISSAL: &str = "Do not run 'dismiss' again without --dry-run.\n   Finish only the missing steps manually from the intended account: add hooray. Remove your other status reactions (eyes, confused, +1, -1, rocket).";

#[cfg(test)]
fn recovery(item: &Item) -> Recovery {
    item.recovery(
        "PR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7"
            .into(),
    )
}

#[cfg(test)]
macro_rules! reopening_reactions {
    () => {
        "add eyes. Remove your other status reactions (confused, +1, -1, rocket, hooray)."
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{Completion, Start};
    use crate::model::ReplyRef;
    use crate::service::{CLAIM_ID, REVIEW_ID, finding_body};

    fn inline_item() -> Item {
        use crate::{
            actions::{Source, Thread},
            model::{Inline, Review, SafeForgejoId},
        };
        let review: Review = serde_json::from_value(
            serde_json::json!({"id":10,"state":"COMMENT","user":{"id":-2,"login":"forgejo-actions"}}),
        )
        .unwrap();
        let record = serde_json::json!({"id":301,"user":{"id":-2,"login":"forgejo-actions"},"body":finding_body(CLAIM_ID),"path":"src/a.rs","position":3,"pull_request_review_id":10});
        let root = Inline::in_review(record, &review, "maintainer").unwrap();
        Item {
            id: SafeForgejoId::new(301).unwrap(),
            source: Source::Thread(Thread::find(vec![root], 301).unwrap()),
        }
    }

    #[test]
    fn inline_question_only_requires_reaction_repair() {
        assert_eq!(
            recovery(&inline_item()).manual_response(Status::AwaitingReply, None),
            "add confused. Remove your other status reactions (eyes, +1, -1, rocket, hooray)."
        );
    }

    #[test]
    fn inline_agreement_requires_verified_plus_one_before_resolving() {
        assert_eq!(
            recovery(&inline_item()).manual_response(Status::Agreed, Some(Completion::Settle)),
            "add +1. Remove your other status reactions (eyes, confused, -1, rocket, hooray). Run from the intended account:\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7\nContinue only on exit 0. Check the original finding. Stop unless status is agreed and +1 is the only status reaction in viewerReactions. Verify that the selected snapshot conversation contains exactly the same comments as the Forgejo conversation, including replies, and that its anchorId identifies the first comment. Stop if grouping or order is uncertain. Verify in Forgejo that the conversation is open. A null resolver in the snapshot may mean the server omitted it. Confirm that the target is not from vercel and your status on every other non-vercel finding in that conversation is one of: agreed, acknowledged, dismissed. Resolve only if all checks pass. Otherwise leave the conversation open."
        );
    }

    #[test]
    fn inline_disagreement_requires_verified_minus_one_before_reopening() {
        assert_eq!(
            recovery(&inline_item()).manual_response(
                Status::Disagreed,
                Some(Completion::ReopenIfOwned(Start::React.ownership()))
            ),
            "add -1. Remove your other status reactions (eyes, confused, +1, rocket, hooray). Run from the intended account:\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7\nContinue only on exit 0. Check the original finding. Stop unless status is disagreed and -1 is the only status reaction in viewerReactions. Verify which comments belong together, then verify the first comment and who resolved the conversation in Forgejo. Stop if uncertain. A null resolver in the snapshot may mean the server omitted it. Reopen only if you are still the resolver."
        );
    }

    #[test]
    fn inline_dismissal_recovery_requires_an_open_conversation_with_a_verified_anchor() {
        assert_eq!(
            plan(Kind::Dismissed)
                .manual_steps(&recovery(&inline_item()))
                .strip_prefix(MANUAL_DISMISSAL)
                .unwrap(),
            " Run from the intended account:\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7\nContinue only on exit 0. Check the original finding. Stop unless status is dismissed and hooray is the only status reaction in viewerReactions. Verify that the selected snapshot conversation contains exactly the same comments as the Forgejo conversation, including replies, and that its anchorId identifies the first comment. Stop if grouping or order is uncertain. Verify in Forgejo that the conversation is open. A null resolver in the snapshot may mean the server omitted it. Confirm that the target is not from vercel and your status on every other non-vercel finding in that conversation is one of: agreed, acknowledged, dismissed. Resolve only if all checks pass. Otherwise leave the conversation open.\nFinally, run from the intended account:\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7\nOn exit 0, verify viewerReactions and status on the original finding. Check the conversation’s state and resolver in Forgejo. Stop if the snapshot or result is uncertain."
        );
    }

    #[test]
    fn reopening_after_a_login_correction_clears_other_status_reactions() {
        assert_eq!(
            plan(Kind::Reopened).manual_steps(&recovery(&inline_item())),
            concat!(
                "Do not run 'reopen' again without --dry-run.\n",
                "   Finish only the missing steps manually from the intended account: ",
                "Verify which comments belong together, then verify the first comment and who resolved the conversation in Forgejo. ",
                "Stop if uncertain. A null resolver in the snapshot may mean the server omitted it. Reopen only if you are still the resolver. Then ",
                reopening_reactions!(),
                "\nFinally, run from the intended account:",
                "\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7",
                "\nOn exit 0, verify viewerReactions and status on the original finding. Check the conversation’s state and resolver in Forgejo. Stop if the snapshot or result is uncertain.",
            )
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
            "Error: Your status on item #301 is not dismissed. If an earlier response named another account, inspect the reactions before changing any. Compare the token account with the login stored by fgj. Correct the login only if they differ. If you are resuming a dismissal and the warning gave no disposition ID, stop and review the finding again.\nIf a dismissal stopped partway, check the decision. Run 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options. Stop and review the finding again if the decision does not match the warning.\nIf no dismissal is pending, use 'start 301' on the same PR to continue work. This can reopen a conversation you resolved."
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
            "Error: Item #301 is already \"acknowledged\". If an earlier response named another account, inspect the reactions before changing any. Compare the token account with the login stored by fgj. Correct the login only if they differ. If you are resuming a dismissal and the warning gave no disposition ID, stop and review the finding again. 'start' can reopen a conversation you resolved. To clear your final status, use 'start 301' on the same PR first.\nIf a dismissal stopped partway, check the decision. Run 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options. Stop and review the finding again if the decision does not match the warning."
        );
    }

    #[test]
    fn finishing_an_existing_decision_needs_no_reply_url() {
        let item = inline_item();
        let warning = plan(Kind::Reopened)
            .warning(
                &recovery(&item),
                &item.service_finding().unwrap(),
                Failure::Recorded {
                    receipt: Receipt::existing("D1".into()),
                    error: anyhow!("timeout"),
                },
            )
            .to_string();
        assert!(
            warning.contains("reopened disposition was already recorded")
                && warning.contains(r#"Confirm that the current disposition ID is "D1" and the action and message match."#)
                && warning.contains("If ownership blocks a matching dry run, follow the ownership checks and repeat the dry run.")
                && warning.contains("Continue only on exit 0 with the same match."),
            "{warning}"
        );
        assert!(!warning.to_ascii_lowercase().contains("reply"), "{warning}");
    }

    #[test]
    fn a_failed_write_after_a_reply_reports_the_url_and_warns_against_repeating_it() {
        let item = inline_item();
        let warning = plan(Kind::Reopened)
            .warning(
                &recovery(&item),
                &item.service_finding().unwrap(),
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
            warning.contains(&format!("Check claim {CLAIM_ID} in review {REVIEW_ID}")),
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
        let item = inline_item();
        let warning = plan(Kind::Dismissed)
            .warning(
                &recovery(&item),
                &item.service_finding().unwrap(),
                Failure::Recorded {
                    receipt: Receipt::written("D1".into(), ReplyRef::new(501, None).unwrap()),
                    error: anyhow!("confirmation timed out"),
                },
            )
            .to_string();
        assert_eq!(
            warning,
            format!(
                "Warning: The reply exists and the review service recorded the dismissed disposition, but a later step failed: confirmation timed out\nCheck claim {CLAIM_ID} in review {REVIEW_ID} using 'dismiss 301 --dry-run --verbose' with the original message and any original --repo and --pr options.\nContinue only if the check succeeds, the current disposition ID is \"D1\", and the action and message match. Otherwise, stop and review the finding again.\nIf any response, including an earlier one, named an unexpected account, do not rerun 'dismiss' without --dry-run, even after correcting the login. Follow the steps under \"Unexpected account in a response\" in that dry run's output instead.\nIf no response did:\nRun this command to get a stable snapshot. Continue only on exit 0:\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7\nVerify that the selected snapshot conversation contains exactly the same comments as the Forgejo conversation, including replies, and that its anchorId identifies the first comment. Stop if grouping or order is uncertain. Check the conversation’s resolver.login. A null resolver in the snapshot may mean the server omitted it. Compare the snapshot with the current resolution in Forgejo. Stop if uncertain. If Forgejo shows a resolution that the snapshot omits, retrying can repeat the resolution request. Restore reliable resolver reporting before retrying in that case. After verification, rerun 'dismiss' without --dry-run.\nReply ID: 501"
            )
        );
    }
}

#[cfg(test)]
mod standalone {
    use super::*;
    use crate::forge::fixture;
    use crate::service::{CLAIM_ID, REVIEW_ID, finding_body, recorded};
    use httpmock::prelude::*;
    use serde_json::json;

    const REPLACEMENT: &str = "01M71ZA6QAKR3HA7G41W0553BQ";

    fn comment(author: i64) -> Item {
        let issue = serde_json::from_value(json!({
            "id":401, "user":{"id":author,"login":"forgejo-actions"}, "body":finding_body(CLAIM_ID)
        }))
        .unwrap();
        Item {
            id: crate::model::SafeForgejoId::new(401).unwrap(),
            source: crate::actions::Source::Comment(Box::new(issue)),
        }
    }

    #[test]
    fn standalone_reopening_after_a_login_correction_needs_no_conversation_step() {
        assert_eq!(
            plan(Kind::Reopened).manual_steps(&recovery(&comment(-2))),
            concat!(
                "Do not run 'reopen' again without --dry-run.\n",
                "   Finish only the missing steps manually from the intended account: ",
                reopening_reactions!(),
                "\nFinally, run from the intended account:",
                "\nPR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7",
                "\nOn exit 0, verify viewerReactions and status on the original finding. Stop if the snapshot or result is uncertain.",
            )
        );
    }

    #[test]
    fn misplaced_reaction_does_not_advise_repeating_a_recorded_dismissal() {
        let item = comment(-2);
        let warning = plan(Kind::Dismissed)
            .recorded_warning(
                &recovery(&item),
                &item.service_finding().unwrap(),
                Receipt::existing("D1".into()),
                UpdateError::AccountMismatch(anyhow!(
                    "Reaction landed as 'other' (ID 501), but fgj auth user names 'maintainer'. Before acting again, compare the token account with the login stored by fgj."
                )),
            )
            .to_string();
        assert_eq!(
            warning
                .matches("compare the token account with the login stored by fgj")
                .count(),
            1,
            "{warning}"
        );
        assert!(
            warning.contains("landed as 'other' (ID 501), but fgj auth user names 'maintainer'")
                && warning.ends_with(&format!(r#"Inspect the reactions.
1. Check claim {CLAIM_ID} in review {REVIEW_ID} using 'dismiss 401 --dry-run --verbose' with the original message and any original --repo and --pr options.
2. Continue only if the check succeeds, the current disposition ID is "D1", and the action and message match. Otherwise, stop and review the finding again.
3. Do not run 'dismiss' again without --dry-run.
   Finish only the missing steps manually from the intended account: add hooray. Remove your other status reactions (eyes, confused, +1, -1, rocket).
Finally, run from the intended account:
PR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7
On exit 0, verify viewerReactions and status on the original finding. Stop if the snapshot or result is uncertain."#)),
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

        let error =
            crate::actions::apply(&forge, crate::actions::Verb::Start, item, "", true).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Error: Your Forgejo reactions mark item #401 as dismissed. Use 'reopen 401 -m <why>' to reconsider it."
        );
        Ok(())
    }

    fn undated_finding(server: &MockServer) -> Item {
        finding_with_sibling(
            server,
            json!({"id":402,"path":"src/a","position":3,"pull_request_review_id":10}),
        )
    }

    fn finding_with_sibling(server: &MockServer, sibling: serde_json::Value) -> Item {
        use crate::{
            actions::{Source, Thread},
            model::{Inline, Review, SafeForgejoId},
        };
        let raw = json!({"id":10,"state":"COMMENT","user":{"id":-2,"login":"forgejo-actions"}});
        let review: Review = serde_json::from_value(raw.clone()).unwrap();
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews/10");
            then.json_body(raw);
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.json_body(json!([{"user":{"login":"maintainer"},"content":"hooray"}]));
        });
        let records = [
            json!({"id":401,"user":{"id":-2,"login":"forgejo-actions"},"body":finding_body(CLAIM_ID),"path":"src/a","position":3,"pull_request_review_id":10,"created_at":"2026-01-02T00:00:00Z"}),
            sibling,
        ];
        let comments = records
            .into_iter()
            .map(|record| Inline::in_review(record, &review, "maintainer").unwrap())
            .collect();
        Item {
            id: SafeForgejoId::new(401).unwrap(),
            source: Source::Thread(Thread::find(comments, 401).unwrap()),
        }
    }

    #[test]
    fn a_standalone_decision_cannot_mark_a_replacement_claim() {
        let server = MockServer::start();
        let item = comment(-2);
        server.mock(|when,then|{
            when.method(GET).path("/api/v1/repos/owner/repo/issues/comments/401");
            then.json_body(json!({"id":401,"issue_url":"https://forge.test/owner/repo/issues/7","user":{"id":-2,"login":"forgejo-actions"},"body":finding_body(REPLACEMENT)}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.json_body(json!([{"user":{"login":"maintainer"},"content":"hooray"}]));
        });
        let writes = server.mock(|when, then| {
            when.method(POST);
            then.status(500);
        });
        let deletes = server.mock(|when, then| {
            when.method(DELETE);
            then.status(500);
        });
        let forge = fixture(&server);
        let error = dispose(&forge, &item, Kind::Reopened, "Decision", false, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                Kind::Reopened,
                "Decision",
            ))
        })
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("review-service finding on comment #401 changed"),
            "{error:#}"
        );
        writes.assert_calls(0);
        deletes.assert_calls(0);
    }

    #[test]
    fn a_recorded_dismissal_cannot_resolve_a_comment_without_the_claim() {
        changed_finding(
            Kind::Dismissed,
            "Edited comment".into(),
            serde_json::Value::Null,
        );
    }

    #[test]
    fn a_recorded_dismissal_does_not_mark_a_replacement_claim() {
        changed_finding(
            Kind::Dismissed,
            finding_body(REPLACEMENT),
            serde_json::Value::Null,
        );
    }

    #[test]
    fn a_recorded_reopening_cannot_reopen_a_replacement_claim() {
        changed_finding(
            Kind::Reopened,
            finding_body(REPLACEMENT),
            json!({"login":"maintainer"}),
        );
    }

    fn changed_finding(kind: Kind, body: String, resolver: serde_json::Value) {
        let server = MockServer::start();
        let item = finding_with_sibling(
            &server,
            json!({"id":402,"path":"src/b","position":3,"pull_request_review_id":10}),
        );
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/settings/api");
            then.json_body(json!({"max_response_items":100}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews");
            then.header("X-Total-Count", "1").json_body(
                json!([{"id":10,"state":"COMMENT","user":{"id":-2,"login":"forgejo-actions"}}]),
            );
        });
        server.mock(|when,then|{
            when.method(GET).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
            then.json_body(json!([{"id":401,"user":{"id":-2,"login":"forgejo-actions"},"body":body,"path":"src/a","position":3,"pull_request_review_id":10,"created_at":"2026-01-02T00:00:00Z","resolver":resolver}]));
        });
        let writes = server.mock(|when, then| {
            when.method(POST);
            then.status(500);
        });
        let deletes = server.mock(|when, then| {
            when.method(DELETE);
            then.status(500);
        });
        let forge = fixture(&server);
        let error = dispose(&forge, &item, kind, "Decision", false, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                kind,
                "Decision",
            ))
        })
        .unwrap_err();
        let warning = error.to_string();
        assert!(
            warning.contains("disposition was already recorded")
                && warning.contains("review-service finding on inline comment #401 changed")
                && warning.contains("current disposition ID is \"D1\""),
            "{warning}"
        );
        writes.assert_calls(0);
        deletes.assert_calls(0);
    }

    #[test]
    fn reopening_checks_the_owned_anchor_before_service_access_or_writes() {
        let server = MockServer::start();
        let item = finding_with_sibling(
            &server,
            json!({"id":9007199254740992_u64,"path":"src/a","position":3,"pull_request_review_id":10,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"maintainer"}}),
        );
        let post = server.mock(|when, then| {
            when.method(POST);
            then.status(500);
        });
        let delete = server.mock(|when, then| {
            when.method(DELETE);
            then.status(500);
        });
        let error = dispose(
            &fixture(&server),
            &item,
            Kind::Reopened,
            "New evidence",
            false,
            || panic!("unexpected service access"),
        )
        .unwrap_err();
        let report = format!("{error:#}");
        assert!(
            report.starts_with("Refused 'reopen'.")
                && report.contains("Reason: Invalid conversation anchor #9007199254740992"),
            "{report}"
        );
        post.assert_calls(0);
        delete.assert_calls(0);
    }

    const REFUSAL: &str = "Refused 'reopen'. This attempt posted no reply and made no changes. ";
    const HISTORY: &str = "No earlier 'reopen' warning: you need no disposition ID. Follow the ownership checks below before retrying.\nEarlier 'reopen' warning:";
    const OWNERSHIP: &str = "Ownership checks: If an earlier 'reopen' gave a warning, do not change the conversation, even manually, until the CLI confirms the warning's disposition ID is current and the action and message match. Before retrying, verify the first comment and who resolved the conversation in Forgejo. Stop if uncertain. If you resolved it but the CLI cannot verify that, restore missing grouping or resolver data, or reopen manually and confirm the conversation is open. Retry only when the conversation is open, someone else resolved it or the CLI can verify you resolved it. Reason: Cannot verify the first comment: missing or invalid created_at on #402. Check that comment in Forgejo before retrying";

    #[test]
    fn reopening_refuses_an_undated_sibling_before_service_access_or_writes() {
        let server = MockServer::start();
        let item = undated_finding(&server);
        let post = server.mock(|when, then| {
            when.method(POST);
            then.status(500);
        });
        let delete = server.mock(|when, then| {
            when.method(DELETE);
            then.status(500);
        });
        let error = dispose(
            &fixture(&server),
            &item,
            Kind::Reopened,
            "New evidence",
            false,
            || panic!("unexpected service access"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "{REFUSAL}{HISTORY} Before changing anything, repeat the original 'reopen' with --dry-run --verbose, the same message and any original --repo and --pr options. Stop unless the CLI confirms the warning's disposition ID is current and the action and message match. If ownership blocks a matching dry run, follow the ownership checks below and repeat the dry run. Continue only on exit 0 with the same match. Follow the warning's retry restrictions.\n{OWNERSHIP}"
            )
        );
        post.assert_calls(0);
        delete.assert_calls(0);
    }

    #[test]
    fn reopening_preview_reports_a_matching_decision_even_when_ownership_is_unknown() {
        let server = MockServer::start();
        let item = undated_finding(&server);
        let forge = fixture(&server);
        let error = dispose(&forge, &item, Kind::Reopened, "New evidence", true, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                Kind::Reopened,
                "New evidence",
            ))
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "{REFUSAL}Current disposition \"D1\" matches the requested action and message.\n{HISTORY} Stop unless this result confirms the warning's disposition ID is current and the action and message match. If they match, follow the ownership checks below. Then repeat the original command with --dry-run --verbose. Continue only on exit 0 with the same match. Follow the warning's retry restrictions.\n{OWNERSHIP}"
            )
        );
    }

    #[test]
    fn reopening_preview_reports_a_different_decision_before_ownership_checks() {
        let server = MockServer::start();
        let item = undated_finding(&server);
        let forge = fixture(&server);
        let error = dispose(&forge, &item, Kind::Reopened, "New evidence", true, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                Kind::Reopened,
                "Different evidence",
            ))
        })
        .unwrap_err();
        let report = error.to_string();
        assert!(
            report.starts_with(&format!(
                "{REFUSAL}Current disposition \"D1\" differs in action or message.\n{HISTORY} Stop unless this result confirms the warning's disposition ID is current and the action and message match."
            )) && report.ends_with(OWNERSHIP),
            "{report}"
        );
    }

    #[test]
    fn reopening_preview_preserves_the_ordering_error_when_the_lookup_fails() {
        let server = MockServer::start();
        let item = undated_finding(&server);
        let error = dispose(
            &fixture(&server),
            &item,
            Kind::Reopened,
            "New evidence",
            true,
            || anyhow::bail!("service unavailable"),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "{REFUSAL}Cannot read the current decision: service unavailable\n{HISTORY} Stop and review the finding again. Do not change anything until you can verify the decision.\n{OWNERSHIP}"
            )
        );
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
    fn recovery_rejects_an_oversized_inline_reply_id() {
        use crate::{
            actions::{Source, Thread},
            model::{Inline, Review},
        };
        const UNUSED_API: &str = "not a url";
        let review = Review {
            id: 10,
            ..Review::default()
        };
        let records = [
            json!({"id":9007199254740992_u64,"user":{"login":"maintainer"},"body":"<!-- gh-feedback:reply-to:201 -->\n\nNew evidence","path":"src/a","position":3,"pull_request_review_id":10}),
            json!({"id":201,"body":"Please fix","path":"src/a","position":3,"pull_request_review_id":10}),
        ];
        let invalid: Vec<_> = records
            .into_iter()
            .map(|record| Inline::in_review(record, &review, "maintainer").unwrap())
            .collect();

        let item = Item {
            id: crate::model::SafeForgejoId::new(201).unwrap(),
            source: Source::Thread(Thread::find(invalid, 201).unwrap()),
        };
        let error = item
            .own_replies(&crate::forge::fixture_at(UNUSED_API.into()))
            .err()
            .unwrap();
        assert_eq!(
            format!("{error:#}"),
            "invalid existing inline reply: invalid reply ID 9007199254740992 (expected 1..=9007199254740991)"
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

    #[test]
    fn a_standalone_decision_stops_when_status_reactions_change_while_recording() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let server = MockServer::start();
        let item = comment(-2);
        let first = AtomicBool::new(true);
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401");
            then.json_body(json!({"id":401,"issue_url":"https://forge.test/owner/repo/issues/7","user":{"id":-2,"login":"forgejo-actions"},"body":finding_body(CLAIM_ID)}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.respond_with(move |_| {
                let data = if first.swap(false, Ordering::Relaxed) {
                    json!([])
                } else {
                    json!([{"user":{"login":"maintainer"},"content":"rocket"}])
                };
                ureq::http::Response::new(data.to_string()).into()
            });
        });
        let writes = server.mock(|when, then| {
            when.method(POST);
            then.status(500);
        });
        let deletes = server.mock(|when, then| {
            when.method(DELETE);
            then.status(500);
        });
        let forge = fixture(&server);
        let error = dispose(&forge, &item, Kind::Dismissed, "Decision", false, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                Kind::Dismissed,
                "Decision",
            ))
        })
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("changed while recording the decision"),
            "{error:#}"
        );
        writes.assert_calls(0);
        deletes.assert_calls(0);
    }

    #[test]
    fn an_inline_dismissal_stops_when_status_reactions_change_while_recording() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let server = MockServer::start();
        let first = AtomicBool::new(true);
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.respond_with(move |_| {
                let data = if first.swap(false, Ordering::Relaxed) {
                    json!([])
                } else {
                    json!([{"user":{"login":"maintainer"},"content":"rocket"}])
                };
                ureq::http::Response::new(data.to_string()).into()
            });
        });
        let item = finding_with_sibling(
            &server,
            json!({"id":402,"path":"src/b","position":3,"pull_request_review_id":10}),
        );
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/settings/api");
            then.json_body(json!({"max_response_items":100}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews");
            then.header("X-Total-Count", "1").json_body(
                json!([{"id":10,"state":"COMMENT","user":{"id":-2,"login":"forgejo-actions"}}]),
            );
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
            then.json_body(json!([{"id":401,"user":{"id":-2,"login":"forgejo-actions"},"body":finding_body(CLAIM_ID),"path":"src/a","position":3,"pull_request_review_id":10,"created_at":"2026-01-02T00:00:00Z","resolver":null}]));
        });
        let writes = server.mock(|when, then| {
            when.method(POST);
            then.status(500);
        });
        let deletes = server.mock(|when, then| {
            when.method(DELETE);
            then.status(500);
        });
        let forge = fixture(&server);
        let error = dispose(&forge, &item, Kind::Dismissed, "Decision", false, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                Kind::Dismissed,
                "Decision",
            ))
        })
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("changed while recording the decision"),
            "{error:#}"
        );
        writes.assert_calls(0);
        deletes.assert_calls(0);
    }

    #[test]
    fn dismissal_skips_resolution_if_the_reaction_disappears() {
        assert_dismissal_skips_resolution(Vec::new(), "pending");
    }

    #[test]
    fn dismissal_skips_resolution_if_the_finding_is_in_progress() {
        assert_dismissal_skips_resolution(vec!["eyes"], "in-progress");
    }

    #[test]
    fn dismissal_skips_resolution_if_the_finding_is_acknowledged() {
        assert_dismissal_skips_resolution(vec!["rocket"], "acknowledged");
    }

    #[test]
    fn dismissal_skips_resolution_if_another_marker_survives() {
        assert_dismissal_skips_resolution(vec!["hooray", "eyes"], "dismissed");
    }

    fn assert_dismissal_skips_resolution(markers: Vec<&'static str>, status: &str) {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let server = MockServer::start();
        let written = Arc::new(AtomicBool::new(false));
        let observed = Arc::clone(&written);
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.respond_with(move |_| {
                let data = if !observed.load(Ordering::Acquire) {
                    json!([])
                } else {
                    json!(
                        markers
                            .iter()
                            .map(|name| json!({"user":{"login":"maintainer"},"content":name}))
                            .collect::<Vec<_>>()
                    )
                };
                ureq::http::Response::new(data.to_string()).into()
            });
        });
        let item = finding_with_sibling(
            &server,
            json!({"id":402,"path":"src/b","position":3,"pull_request_review_id":10}),
        );
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/settings/api");
            then.json_body(json!({"max_response_items":100}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews");
            then.header("X-Total-Count", "1").json_body(
                json!([{"id":10,"state":"COMMENT","user":{"id":-2,"login":"forgejo-actions"}}]),
            );
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
            then.json_body(json!([{"id":401,"user":{"id":-2,"login":"forgejo-actions"},"body":finding_body(CLAIM_ID),"path":"src/a","position":3,"pull_request_review_id":10,"created_at":"2026-01-02T00:00:00Z","resolver":null}]));
        });
        let reaction_write = server.mock(|when, then| {
            when.method(POST)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions")
                .json_body(json!({"content":"hooray"}));
            then.respond_with(move |_| {
                written.store(true, Ordering::Release);
                ureq::http::Response::builder()
                    .status(201)
                    .body(json!({"user":{"login":"maintainer"},"content":"hooray"}).to_string())
                    .unwrap()
                    .into()
            });
        });
        let resolution = server.mock(|when, then| {
            when.path_includes("/resolution");
            then.status(500);
        });
        let forge = fixture(&server);
        let error = dispose(&forge, &item, Kind::Dismissed, "Decision", false, || {
            Ok(recorded(
                &server,
                &forge,
                &item.service_finding().unwrap(),
                Kind::Dismissed,
                "Decision",
            ))
        })
        .unwrap_err();
        assert!(
            error.to_string().contains(
                &format!("(status: {status}): expected only the dismissal reaction; skipped resolving its conversation")
            ),
            "{error:#}"
        );
        reaction_write.assert_calls(1);
        resolution.assert_calls(0);
    }
}
