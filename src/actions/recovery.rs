use super::{
    Item, ReopenOrigin, Response, Step, Verb, add_reaction,
    resolution::{self, Completion, sibling_requirements},
};
use crate::{
    forge::{Forge, UpdateError},
    model::Status,
    service::{DisplayDispositionId, Kind},
};
pub(super) struct Recovery {
    pub(super) id: u64,
    inline: bool,
    snapshot: String,
}

impl Item {
    pub(super) fn recovery(&self, snapshot: String) -> Recovery {
        Recovery {
            id: self.id(),
            inline: self.inline().is_some(),
            snapshot,
        }
    }
}

impl ReopenOrigin {
    pub(super) fn reopen_error(self, error: resolution::ReopenError<UpdateError>) -> UpdateError {
        let guidance = |message: String| match self {
            Self::Start => format!(
                "{}. Before retrying start, {}",
                message.trim_end_matches('.'),
                ownership_check()
            ),
            Self::Recorded => message,
        };
        match error {
            resolution::ReopenError::Unverified(reason) => {
                UpdateError::Unchanged(anyhow::Error::msg(guidance(format!("{reason:#}"))))
            }
            resolution::ReopenError::Other(error) => error.with_failure_guidance(|| {
                guidance("The conversation may already be open.".to_owned())
            }),
        }
    }
}
const VERIFY_OWNERSHIP: &str =
    "verify the first comment and who resolved the conversation in Forgejo. Stop if uncertain.";

fn ownership_check() -> String {
    format!(
        "{VERIFY_OWNERSHIP} If you resolved it but the CLI cannot verify that, restore missing grouping or resolver data, or reopen manually and confirm the conversation is open. Retry only when the conversation is open, someone else resolved it or the CLI can verify you resolved it."
    )
}

pub(super) enum OwnershipCheck {
    Start,
    Disagree,
    Reopen(Option<anyhow::Result<String>>),
}

impl OwnershipCheck {
    pub(super) fn refusal(self, cause: anyhow::Error) -> anyhow::Error {
        let (verb, previous) = match self {
            Self::Disagree => (Verb::Respond(Response::Disagree), String::new()),
            Self::Start => (Verb::Start, String::new()),
            Self::Reopen(lookup) => (Verb::Disposition(Kind::Reopened), reopen_checks(lookup)),
        };
        anyhow::anyhow!(
            "Refused '{}'. This attempt posted no reply and made no changes. {previous}Before retrying, {} Reason: {cause:#}",
            verb.name(),
            ownership_check()
        )
    }
}

fn reopen_checks(lookup: Option<anyhow::Result<String>>) -> String {
    let (result, earlier) = match lookup {
        None => (
            String::new(),
            "Before changing anything, repeat the original 'reopen' with --dry-run --verbose, the same message and any original --repo and --pr options. Stop unless the CLI confirms the warning's disposition ID is current and the action and message match. If ownership blocks a matching dry run, follow the ownership checks below and repeat the dry run. Continue only on exit 0 with the same match. Follow the warning's retry restrictions.",
        ),
        Some(Ok(decision)) => (
            format!("{decision}\n"),
            "Stop unless this result confirms the warning's disposition ID is current and the action and message match. If they match, follow the ownership checks below. Then repeat the original command with --dry-run --verbose. Continue only on exit 0 with the same match. Follow the warning's retry restrictions.",
        ),
        Some(Err(error)) => (
            format!("Cannot read the current decision: {error:#}\n"),
            "Stop and review the finding again. Do not change anything until you can verify the decision.",
        ),
    };
    format!(
        "{result}No earlier 'reopen' warning: you need no disposition ID. Follow the ownership checks below before retrying.\nEarlier 'reopen' warning: {earlier}\nOwnership checks: If an earlier 'reopen' gave a warning, do not change the conversation, even manually, until the CLI confirms the warning's disposition ID is current and the action and message match. "
    )
}

fn manual_reactions(outcome: Status) -> String {
    let others = outcome.other_reactions().collect::<Vec<_>>().join(", ");
    format!(
        "{}. Remove your other status reactions ({others}).",
        add_reaction(outcome)
    )
}

fn manual_reopen() -> String {
    format!(
        "Verify which comments belong together, then {VERIFY_OWNERSHIP} {MISSING_RESOLVER} Reopen only if you are still the resolver."
    )
}

const VERIFY_ANCHOR: &str = "Verify that the selected snapshot conversation contains exactly the same comments as the Forgejo conversation, including replies, and that its anchorId identifies the first comment. Stop if grouping or order is uncertain.";
const MISSING_RESOLVER: &str = "A null resolver in the snapshot may mean the server omitted it.";

pub(super) fn response_recovery(intent: Completion, error: &UpdateError) -> String {
    let unchanged = matches!(error, UpdateError::Unchanged(_));
    let check = if unchanged {
        "Stop and review the original finding in Forgejo. Do not change the conversation unless you can confirm that the target is still the same finding, not a reply or a different claim, and that your status matches your posted reply."
    } else {
        "Verify that the target is still the same finding and the status matches your reply. Stop if either is uncertain."
    };
    let action = match intent {
        Completion::ReopenIfOwned(_) => manual_reopen(),
        Completion::Settle if unchanged => format!(
            "{} Leave the conversation open if any check fails or is uncertain.",
            resolution_requirements()
        ),
        Completion::Settle => manual_resolve(),
    };
    format!("{check} {action}")
}

impl Recovery {
    pub(super) fn verification_requirements(
        &self,
        kind: Kind,
        disposition: Option<&str>,
    ) -> String {
        let identity = match disposition {
            Some(id) => format!("the current disposition ID is {}", DisplayDispositionId(id)),
            None => "the warning gave a disposition ID and that ID is still current".to_owned(),
        };
        if self.inline && kind == Kind::Reopened {
            return format!(
                "Confirm that {identity} and the action and message match. Otherwise, stop and review the finding again. If ownership blocks a matching dry run, follow the ownership checks and repeat the dry run. Continue only on exit 0 with the same match."
            );
        }
        format!(
            "Continue only if the check succeeds, {identity}, and the action and message match. Otherwise, stop and review the finding again."
        )
    }

    pub(super) fn verified_retry(&self, name: &str, kind: Kind) -> String {
        let retry = format!("After verification, rerun '{}' without --dry-run.", name);
        if !self.inline {
            return retry;
        }
        match kind {
            Kind::Reopened => format!(
                "Before retrying an inline reopen, {} {retry}",
                ownership_check()
            ),
            Kind::Dismissed => {
                format!("{} {retry}", self.resolution_check())
            }
        }
    }

    pub(super) fn manual_disposition(&self, name: &str, kind: Kind) -> String {
        let steps: String = kind
            .steps()
            .into_iter()
            .map(|step| match step {
                Step::Reopen(()) if self.inline => format!("{} Then ", manual_reopen()),
                Step::MarkInProgress => manual_reactions(Status::InProgress),
                Step::MarkDismissed => manual_reactions(Status::Dismissed),
                Step::Resolve if self.inline => {
                    self.after_reactions(Status::Dismissed, Completion::Settle)
                }
                Step::Reopen(()) | Step::Resolve => String::new(),
            })
            .collect();
        format!(
            "Do not run '{name}' again without --dry-run.\n   Finish only the missing steps manually from the intended account: {steps}\n{}",
            self.final_check()
        )
    }

    pub(super) fn manual_response(
        &self,
        outcome: Status,
        completion: Option<Completion>,
    ) -> String {
        let mut reactions = manual_reactions(outcome);
        if self.inline
            && let Some(intent) = completion
        {
            reactions.push_str(&self.after_reactions(outcome, intent));
        }
        reactions
    }

    fn after_reactions(&self, outcome: Status, intent: Completion) -> String {
        let reaction = outcome.reaction().expect("a final status has a reaction");
        let action = match intent {
            Completion::Settle => manual_resolve(),
            Completion::ReopenIfOwned(_) => manual_reopen(),
        };
        format!(
            " Run from the intended account:\n{}\nContinue only on exit 0. Check the original finding. Stop unless status is {} and {reaction} is the only status reaction in viewerReactions. {action}",
            self.snapshot,
            outcome.as_str(),
        )
    }

    fn final_check(&self) -> String {
        let resolver = if self.inline {
            " Check the conversation’s state and resolver in Forgejo."
        } else {
            ""
        };
        format!(
            "Finally, run from the intended account:\n{}\nOn exit 0, verify viewerReactions and status on the original finding.{resolver} Stop if the snapshot or result is uncertain.",
            self.snapshot
        )
    }
}

fn resolution_requirements() -> String {
    format!(
        "{VERIFY_ANCHOR} Verify in Forgejo that the conversation is open. {MISSING_RESOLVER} Confirm that {}.",
        sibling_requirements()
    )
}

fn manual_resolve() -> String {
    format!(
        "{} Resolve only if all checks pass. Otherwise leave the conversation open.",
        resolution_requirements()
    )
}

pub(super) fn snapshot(forge: &Forge) -> String {
    let host = forge.host.replace('\'', "'\\''");
    format!(
        "PR_FEEDBACK_FORGEJO_API_HOST='{host}' pr-feedback snapshot --repo {} --pr {}",
        forge.slug, forge.pr
    )
}

const RESOLVE_RETRY: &str = "Compare the snapshot with the current resolution in Forgejo. Stop if uncertain. If Forgejo shows a resolution that the snapshot omits, retrying can repeat the resolution request. Restore reliable resolver reporting before retrying in that case.";

impl Recovery {
    fn resolution_check(&self) -> String {
        format!(
            "Run this command to get a stable snapshot. Continue only on exit 0:\n{}\n{VERIFY_ANCHOR} Check the conversation’s resolver.login. {MISSING_RESOLVER} {RESOLVE_RETRY}",
            self.snapshot
        )
    }

    pub(super) fn ack_failure(&self) -> String {
        let id = self.id;
        format!(
            "Warning: Forgejo may already have resolved the conversation for #{id}. {} Check your reactions on the original finding before retrying ack.",
            self.resolution_check()
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_preserves_a_quoted_host_as_one_shell_word() {
        let mut forge = crate::forge::fixture_at("https://forge.test/api/v1/".into());
        forge.host = "example'host.test:8443".into();
        assert_eq!(
            snapshot(&forge),
            r#"PR_FEEDBACK_FORGEJO_API_HOST='example'\''host.test:8443' pr-feedback snapshot --repo owner/repo --pr 7"#
        );
    }
}
