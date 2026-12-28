use crate::{
    forge::{Anchor, Forge, Resolution, UpdateError},
    model::{ActionId, Inline, Kind, Status, User, ViewerState},
    write_diagnostic,
};
use anyhow::{Result, bail};

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub(super) enum Start {
    Reopen(Anchor),
    Preserved,
    UnknownGrouping,
    React,
}

pub(super) const REOPEN_FIRST: &str = "reopen the conversation if you resolved it, then ";

impl Start {
    pub(super) fn preview(self, reaction: String) -> String {
        match self {
            Self::Reopen(_) => format!("{REOPEN_FIRST}{reaction}"),
            Self::React => reaction,
            Self::Preserved => {
                format!("{reaction}; keep the other user’s resolution")
            }
            Self::UnknownGrouping => format!(
                "{reaction}; skip reopening: {}",
                SkipReason::UnknownGrouping
            ),
        }
    }
}

pub(super) fn start_for(all: &[Inline], id: u64, viewer: &str) -> Result<Start> {
    start_plan(Members::collect(all, id)?, viewer, None)
}

impl From<Start> for Plan {
    fn from(start: Start) -> Self {
        match start {
            Start::React => Self::Keep,
            Start::Reopen(anchor) => Self::Write(anchor, Resolution::Reopen),
            Start::Preserved => Self::Skip(SkipReason::Preserved),
            Start::UnknownGrouping => Self::Skip(SkipReason::UnknownGrouping),
        }
    }
}

fn require_finding(target: &Inline) -> Result<()> {
    if target.kind == Kind::Reply {
        bail!(
            "The inline comment #{} is now a reply. Check the finding in Forgejo before retrying.",
            target.id
        );
    }
    Ok(())
}
fn start_plan(members: Members<'_>, viewer: &str, previous: Option<Start>) -> Result<Start> {
    match Assessment::read(members)? {
        Assessment::Verified(conversation)
            if matches!(previous, Some(Start::Reopen(_)))
                && conversation.anchor.resolver.is_none() =>
        {
            bail!(
                "Reopen failed: Forgejo omitted the resolver for #{} after reporting that you resolved the conversation. Check its current state before retrying.",
                conversation.anchor.id
            )
        }
        Assessment::Verified(conversation) => conversation.start_for(viewer),
        Assessment::Uncertain(possible)
            if matches!(previous, Some(Start::Reopen(_)))
                || possible.iter().any(|comment| {
                    comment.resolved_by().and_then(|u| u.login.as_deref()) == Some(viewer)
                }) =>
        {
            bail!("Reopen failed: {}", SkipReason::UnknownGrouping)
        }
        Assessment::Uncertain(_) => Ok(Start::UnknownGrouping),
    }
}

struct Members<'a> {
    target: &'a Inline,
    group: crate::model::Matches<'a>,
}

impl<'a> Members<'a> {
    fn collect(all: &'a [Inline], id: u64) -> Result<Self> {
        let target = all.iter().find(|c| c.id == id).ok_or_else(|| {
            anyhow::anyhow!("could not find inline comment #{id} while checking its resolution")
        })?;
        require_finding(target)?;
        Ok(Self {
            target,
            group: crate::model::Matches::containing(all, target),
        })
    }
    fn current(all: &'a [Inline], original: &Inline) -> Result<Self> {
        let id = original.id;
        let members = Self::collect(all, id)?;
        if members.target.service_finding != original.service_finding {
            bail!(
                "The review-service finding on inline comment #{id} changed. Check the original decision and the current comment in Forgejo before retrying."
            );
        }
        Ok(members)
    }
    fn siblings(&self) -> impl Iterator<Item = &'a Inline> {
        self.group.comments().filter(|other| {
            other.id != self.target.id && other.kind != Kind::Reply && !other.user.ignored()
        })
    }
}

struct Conversation<'a> {
    anchor: &'a Inline,
    members: Members<'a>,
}

enum Assessment<'a> {
    Verified(Conversation<'a>),
    Uncertain(Vec<&'a Inline>),
}

impl<'a> Assessment<'a> {
    fn read(members: Members<'a>) -> Result<Self> {
        Ok(match members.group.first()? {
            crate::model::First::Verified(anchor) => {
                Self::Verified(Conversation { anchor, members })
            }
            crate::model::First::Possible(possible) => Self::Uncertain(possible),
        })
    }
}
impl<'a> Conversation<'a> {
    fn find(members: Members<'a>) -> Result<Option<Self>> {
        match Assessment::read(members)? {
            Assessment::Verified(conversation) => Ok(Some(conversation)),
            Assessment::Uncertain(_) => Ok(None),
        }
    }

    fn start_for(&self, viewer: &str) -> Result<Start> {
        match self.anchor.resolved_by() {
            None => Ok(Start::React),
            Some(user) if user.login.as_deref() != Some(viewer) => Ok(Start::Preserved),
            Some(_) => Ok(Start::Reopen(self.address()?)),
        }
    }

    fn address(&self) -> Result<Anchor> {
        Ok(Anchor {
            review: self.anchor.pull_request_review_id,
            comment: anchor_comment(self.anchor.id)?,
        })
    }
}

fn anchor_comment(id: u64) -> Result<ActionId> {
    ActionId::new(id).ok_or_else(|| {
        anyhow::anyhow!(
            "Invalid conversation anchor #{id} ({})",
            ActionId::expected()
        )
    })
}
#[derive(PartialEq, Eq, Debug, Clone, Copy)]
pub(super) enum SkipReason {
    Preserved,
    UnknownGrouping,
    IgnoredAuthor,
    UnsettledSiblings,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Preserved => {
                f.write_str("conversation resolution belongs to another user and was preserved")
            }
            Self::UnknownGrouping => {
                f.write_str("Forgejo did not provide enough information to group the comments")
            }
            Self::IgnoredAuthor => write!(
                f,
                "acting on a finding from {} does not resolve its conversation",
                User::IGNORED_LOGIN
            ),
            Self::UnsettledSiblings => {
                f.write_str("conversation resolution deferred until its other findings settle")
            }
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
        "tries to resolve the inline conversation only if no resolver is reported (including when the server omits the field), the CLI can determine which findings belong to it, {}. Check stderr for skipped resolution",
        sibling_requirements()
    )
}

const MISSING_RESOLVER: &str = "A null resolver in the snapshot may mean the server omitted it.";

pub(super) fn response_recovery(outcome: Status, error: &UpdateError) -> String {
    if matches!(error, UpdateError::Unchanged(_)) {
        let condition = if outcome.settled() {
            format!(
                "Leave the conversation open unless you confirm that {}",
                sibling_requirements()
            )
        } else {
            "Reopen only if you are still the resolver".to_string()
        };
        return format!(
            "Stop and review the original finding in Forgejo. Do not change the conversation until you verify that the target is still the same finding and the status matches your reply. Before any manual change, follow the README’s recovery steps. Verify grouping, order and who resolved the conversation. {condition}."
        );
    }
    format!(
        "Verify that the target is still the same finding and the status matches your reply. Stop if either is uncertain. {}",
        recovery(outcome)
    )
}
pub(super) fn recovery(outcome: Status) -> String {
    if outcome.settled() {
        format!(
            "Resolve the inline conversation only if you can verify in Forgejo that the snapshot includes every comment, including replies, and anchorId identifies the first comment. Stop if grouping or order is uncertain. Verify in Forgejo that the conversation is open. {MISSING_RESOLVER} Resolve only if {}.",
            sibling_requirements()
        )
    } else {
        "Before reopening, verify in Forgejo which comments belong together and which came first. Stop if you cannot verify either. Reopen the inline conversation only if you are still the resolver.".into()
    }
}

#[derive(PartialEq, Eq, Debug, Clone, Copy)]
enum Intent {
    Settle,
    Start(Start),
    ReopenIfOwned(Option<Start>),
}
impl Intent {
    fn for_status(status: Status, previous: Option<Start>) -> Option<Self> {
        if status.settled() {
            Some(Self::Settle)
        } else if status == Status::Disagreed {
            Some(Self::ReopenIfOwned(previous))
        } else {
            None
        }
    }
}

enum Plan {
    Keep,
    Skip(SkipReason),
    Write(Anchor, Resolution),
}
pub(super) fn confirm_dismissal(forge: &Forge, original: &Inline) -> Result<()> {
    let review = forge.published_actions_review(original.pull_request_review_id)?;
    let comments = forge.inline(std::iter::once(&review), forge.viewer()?)?;
    Members::current(&comments, original).map(drop)
}

fn plan(forge: &Forge, original: &Inline, intent: Intent) -> Result<Plan> {
    let (_, reviews) = forge.reviews()?;
    let all = forge.published(&reviews, forge.viewer()?)?;
    let members = Members::current(&all, original).map_err(|error| match intent {
        Intent::Start(_) => anyhow::anyhow!("Reopen failed: {error}"),
        Intent::Settle | Intent::ReopenIfOwned(_) => error,
    })?;
    match intent {
        Intent::Start(previous) => {
            start_plan(members, forge.viewer()?, Some(previous)).map(Plan::from)
        }
        Intent::ReopenIfOwned(previous) => {
            start_plan(members, forge.viewer()?, previous).map(Plan::from)
        }
        Intent::Settle => settlement_plan(members, |sibling| {
            Ok(ViewerState::for_viewer(
                forge.required_reactions(sibling.id)?,
                forge.viewer()?,
                sibling.service_finding.is_some(),
            )
            .status)
        }),
    }
}

fn settlement_plan(
    members: Members<'_>,
    status: impl Fn(&Inline) -> Result<Status>,
) -> Result<Plan> {
    let target = members.target;
    if target.user.ignored() {
        return Ok(Plan::Skip(SkipReason::IgnoredAuthor));
    }
    let Some(conversation) = Conversation::find(members)? else {
        return Ok(Plan::Skip(SkipReason::UnknownGrouping));
    };
    if conversation.anchor.resolved_by().is_some() {
        return Ok(Plan::Keep);
    }
    for sibling in conversation.members.siblings() {
        if !status(sibling)?.settled() {
            return Ok(Plan::Skip(SkipReason::UnsettledSiblings));
        }
    }
    Ok(Plan::Write(conversation.address()?, Resolution::Resolve))
}
pub(super) fn complete(
    forge: &Forge,
    original: &Inline,
    outcome: Status,
    previous: Option<Start>,
) -> Result<(), UpdateError> {
    let Some(intent) = Intent::for_status(outcome, previous) else {
        return Ok(());
    };
    let next = plan(forge, original, intent).map_err(UpdateError::Unchanged)?;
    apply(forge, next, intent).map(drop)
}

pub(super) fn reopen(
    forge: &Forge,
    original: &Inline,
    previous: Start,
    prior: &ViewerState,
) -> Result<bool, UpdateError> {
    let intent = Intent::Start(previous);
    let next = plan(forge, original, intent).map_err(UpdateError::Unchanged)?;
    let current = ViewerState::for_viewer(
        forge
            .required_reactions(original.id)
            .map_err(UpdateError::Unchanged)?,
        forge.viewer().map_err(UpdateError::Unchanged)?,
        original.service_finding.is_some(),
    );
    if !prior.same_markers(&current) {
        return Err(UpdateError::Unchanged(anyhow::anyhow!(
            "Status reactions on #{} changed while checking the conversation. Review the current status before retrying.",
            original.id
        )));
    }
    apply(forge, next, intent)
}

fn apply(forge: &Forge, next: Plan, intent: Intent) -> Result<bool, UpdateError> {
    crate::verbose!("Applying conversation policy...");
    match next {
        Plan::Keep => (),
        Plan::Skip(reason) if matches!(intent, Intent::Start(_)) => {
            write_diagnostic(format_args!("Note: reopen skipped - {reason}."))
        }
        Plan::Skip(SkipReason::UnknownGrouping) => write_diagnostic(format_args!(
            "Note: conversation resolution skipped - {}.",
            SkipReason::UnknownGrouping
        )),
        Plan::Skip(
            reason @ (SkipReason::Preserved
            | SkipReason::IgnoredAuthor
            | SkipReason::UnsettledSiblings),
        ) => write_diagnostic(format_args!("Note: {reason}.")),
        Plan::Write(anchor, change) => {
            forge.update_resolution(anchor, change)?;
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn snapshot(forge: &Forge) -> String {
    let host = forge.host.replace('\'', "'\\''");
    format!(
        "PR_FEEDBACK_FORGEJO_API_HOST='{host}' pr-feedback snapshot --repo {} --pr {}",
        forge.slug, forge.pr
    )
}

pub(super) fn ack_recovery(id: u64, forge: &Forge) -> String {
    format!(
        "Warning: Forgejo may already have resolved the conversation for #{id}. Check the resolver and your reactions in a stable snapshot (exit 0) before retrying ack. {MISSING_RESOLVER} Verify the state in Forgejo if uncertain. Run: {}",
        snapshot(forge)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    #[test]
    fn snapshot_preserves_a_quoted_host_as_one_shell_word() {
        let server = httpmock::MockServer::start();
        let mut forge = crate::forge::fixture(&server);
        forge.host = "example'host.test:8443".into();
        assert_eq!(
            snapshot(&forge),
            r#"PR_FEEDBACK_FORGEJO_API_HOST='example'\''host.test:8443' pr-feedback snapshot --repo owner/repo --pr 7"#
        );
    }

    fn reopening(review: u64, id: u64) -> Start {
        Start::Reopen(Anchor {
            review,
            comment: ActionId::new(id).unwrap(),
        })
    }

    #[test]
    fn settlement_preview_includes_servers_that_omit_resolution_status() {
        assert!(
            preview()
                .contains("no resolver is reported (including when the server omits the field)")
        );
    }

    fn comment(raw: Value) -> Inline {
        let enclosing = raw
            .get("pull_request_review_id")
            .map_or(7, |id| id.as_u64().unwrap());
        Inline::in_review(
            raw,
            &crate::model::Review {
                id: enclosing,
                ..Default::default()
            },
            "viewer",
        )
        .unwrap()
    }
    #[test]
    fn unverified_grouping_uses_reactions_without_claiming_an_open_conversation() {
        let target = comment(json!({"id":8}));
        assert_eq!(
            start_for(std::slice::from_ref(&target), target.id, "viewer").unwrap(),
            Start::UnknownGrouping
        );
    }

    #[test]
    fn submillisecond_timestamps_choose_the_earliest_resolver() {
        let all = [
            comment(
                json!({"id":8,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00.0002Z","resolver":{"login":"later"}}),
            ),
            comment(
                json!({"id":9,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00.0001Z","resolver":{"login":"earlier"}}),
            ),
        ];
        assert_eq!(
            start_for(&all, all[0].id, "earlier").unwrap(),
            reopening(7, 9)
        );
        assert_eq!(
            start_for(&all, all[0].id, "later").unwrap(),
            Start::Preserved
        );
        assert_eq!(crate::snapshot::conversations(all.to_vec())[0].anchor_id, 9);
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
        let snapshot = crate::snapshot::conversations(all.to_vec());
        assert_eq!(
            snapshot[0].resolver.as_ref().unwrap().author(),
            "maintainer"
        );
        assert!(Conversation::find(Members::collect(&all, all[0].id).unwrap()).is_err());
        assert_eq!(
            Conversation::find(Members::collect(&all[1..], all[1].id).unwrap())
                .unwrap()
                .unwrap()
                .address()
                .unwrap()
                .comment
                .get(),
            3
        );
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
        let ids: Vec<_> = Members::collect(&all, all[0].id)
            .unwrap()
            .siblings()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, [2]);
    }
    #[test]
    fn resolution_depends_on_non_ignored_siblings_in_the_same_conversation() -> Result<()> {
        let mut all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":2,"path":"a","position":20,"pull_request_review_id":7})),
            comment(
                json!({"id":3,"path":"a","position":20,"pull_request_review_id":7,"user":{"login":"vercel"}}),
            ),
            comment(json!({"id":4,"path":"b","pull_request_review_id":7})),
        ];
        let error = settlement_plan(Members::collect(&all, all[0].id)?, |_| Ok(Status::Agreed))
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("Cannot verify the first comment")
        );
        for comment in &mut all[..3] {
            comment.created_at = Some("2026-01-01T00:00:00Z".into());
        }
        let status = |sibling: &Inline| match sibling.id {
            1 => Ok(Status::Pending),
            2 => Ok(Status::Agreed),
            id => panic!("unexpected status request for #{id}"),
        };
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[1].id)?, status)?,
            Plan::Skip(SkipReason::UnsettledSiblings)
        ));
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[0].id)?, status)?,
            Plan::Write(
                Anchor {
                    comment,review:7},Resolution::Resolve) if comment.get()==1
        ));
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[1].id)?, |other| {
                assert_eq!(other.id, 1);
                Ok(Status::Agreed)
            })?,
            Plan::Write(
                Anchor {
                    comment,review:7},Resolution::Resolve) if comment.get()==1
        ));
        let Plan::Skip(reason @ SkipReason::IgnoredAuthor) =
            settlement_plan(Members::collect(&all, all[2].id)?, status)?
        else {
            panic!("an ignored author cannot trigger resolution")
        };
        assert_eq!(
            reason.to_string(),
            "acting on a finding from vercel does not resolve its conversation"
        );
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[3].id)?, status)?,
            Plan::Skip(SkipReason::UnknownGrouping)
        ));
        all[2].path.clear();
        all[1].created_at = None;
        let error = settlement_plan(Members::collect(&all, all[0].id)?, status)
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "Cannot verify the first comment: missing or invalid created_at on #2. Check that comment in Forgejo before retrying"
        );
        all[1].created_at = Some("2026-01-01T00:00:00Z".into());
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[0].id)?, status)?,
            Plan::Skip(SkipReason::UnknownGrouping)
        ));
        Ok(())
    }

    #[test]
    fn an_earlier_possible_anchor_resolved_by_the_viewer_blocks_start_even_when_the_target_lacks_a_key()
     {
        let all = [
            comment(
                json!({"id":8,"path":"a","position":20,"created_at":"2026-01-01T00:00:00Z","resolver":{"login":"viewer"}}),
            ),
            comment(
                json!({"id":9,"path":"a","position":20,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z"}),
            ),
            comment(json!({"id":10,"path":"a","position":20,"created_at":"2026-01-03T00:00:00Z"})),
        ];
        assert_eq!(
            start_for(&all, 9, "viewer").unwrap_err().to_string(),
            "Reopen failed: Forgejo did not provide enough information to group the comments"
        );
        assert_eq!(
            start_for(&all, 10, "viewer").unwrap_err().to_string(),
            "Reopen failed: Forgejo did not provide enough information to group the comments"
        );
        assert_eq!(
            start_for(&all, 9, "someone").unwrap(),
            Start::UnknownGrouping
        );
    }

    #[test]
    fn a_later_possible_resolver_cannot_own_the_anchor() {
        let all = [
            comment(
                json!({"id":9,"path":"a","position":20,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z"}),
            ),
            comment(
                json!({"id":10,"path":"a","position":20,"created_at":"2026-01-03T00:00:00Z","resolver":{"login":"viewer"}}),
            ),
        ];
        assert_eq!(
            start_for(&all, 9, "viewer").unwrap(),
            Start::UnknownGrouping
        );
    }

    #[test]
    fn incomplete_target_makes_grouping_ambiguous() {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":2,"path":"a","position":20})),
            comment(json!({"id":3,"pull_request_review_id":7})),
        ];
        let members = Members::collect(&all, 2).unwrap();
        assert!(matches!(
            members.group.first(),
            Ok(crate::model::First::Possible(_))
        ));
    }

    #[test]
    fn sibling_missing_review_makes_grouping_ambiguous() {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":2,"path":"a","position":20})),
        ];
        let members = Members::collect(&all, 1).unwrap();
        assert!(matches!(
            members.group.first(),
            Ok(crate::model::First::Possible(_))
        ));
    }

    #[test]
    fn sibling_missing_path_makes_grouping_ambiguous() {
        let all = [
            comment(json!({"id":1,"path":"a","position":20,"pull_request_review_id":7})),
            comment(json!({"id":3,"pull_request_review_id":7})),
        ];
        let members = Members::collect(&all, 1).unwrap();
        assert!(matches!(
            members.group.first(),
            Ok(crate::model::First::Possible(_))
        ));
    }

    #[test]
    fn replies_can_identify_the_anchor_without_blocking_settlement() -> Result<()> {
        let mut all = [
            comment(
                json!({"id":1,"path":"a","position":20,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:01Z"}),
            ),
            comment(
                json!({"id":2,"path":"a","position":20,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","user":{"login":"viewer"},"body":"<!-- gh-feedback:reply-to:1 -->"}),
            ),
        ];
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[0].id)?, |_| panic!(
                "replies have no finding status"
            ))?,
            Plan::Write(
                Anchor {
                    comment,review:7},Resolution::Resolve) if comment.get()==2
        ));
        let error = Members::current(&all, &all[1]).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("inline comment #2 is now a reply"),
            "{error}"
        );
        all[1].created_at = None;
        let error = settlement_plan(Members::collect(&all, all[0].id)?, |_| {
            panic!("unexpected status request")
        })
        .err()
        .unwrap();
        assert_eq!(
            error.to_string(),
            "Cannot verify the first comment: missing or invalid created_at on #2. Check that comment in Forgejo before retrying"
        );
        all[1].created_at = Some("2026-01-01T00:00:00Z".into());
        all[1].path.clear();
        assert!(matches!(
            settlement_plan(Members::collect(&all, all[0].id)?, |_| panic!(
                "unexpected status request"
            ))?,
            Plan::Skip(SkipReason::UnknownGrouping)
        ));
        Ok(())
    }

    #[test]
    fn an_unaddressable_reply_cannot_be_used_to_resolve_a_finding() -> Result<()> {
        let all = [
            comment(
                json!({"id":401,"path":"a","position":20,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z"}),
            ),
            comment(
                json!({"id":9007199254740992u64,"path":"a","position":20,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z","user":{"login":"viewer"},"body":"<!-- gh-feedback:reply-to:401 -->"}),
            ),
        ];
        let error = settlement_plan(Members::collect(&all, 401)?, |_| {
            panic!("a reply has no status")
        })
        .err()
        .unwrap();
        assert_eq!(
            error.to_string(),
            "Invalid conversation anchor #9007199254740992 (expected 1..=9007199254740991)"
        );
        Ok(())
    }

    #[test]
    fn a_target_outside_the_listing_cannot_authorize_reopening() {
        let target = comment(
            json!({"id":8,"path":"a","position":2,"pull_request_review_id":7,"resolver":{"login":"viewer"}}),
        );
        assert!(start_for(&[], target.id, "viewer").is_err());
    }

    fn review(server: &httpmock::MockServer, id: u64, comments: Value) -> Forge {
        use httpmock::prelude::*;
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/settings/api");
            then.json_body(json!({"max_response_items":100}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews");
            then.header("X-Total-Count", "1")
                .json_body(json!([{"id":id,"state":"COMMENT"}]));
        });
        server.mock(|when, then| {
            when.method(GET).path(format!(
                "/api/v1/repos/owner/repo/pulls/7/reviews/{id}/comments"
            ));
            then.json_body(comments);
        });
        crate::forge::fixture(server)
    }

    fn invalid_sibling_reactions(data: Value) -> String {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([
                {"id":401,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z"},
                {"id":402,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z"}
            ]),
        );
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/402/reactions");
            then.json_body(data);
        });
        let write = server.mock(|when, then| {
            when.method(POST);
            then.status(200);
        });
        let err = complete(
            &forge,
            &comment(json!({"id":401})),
            Status::Acknowledged,
            None,
        )
        .unwrap_err();
        write.assert_calls(0);
        err.to_string()
    }
    #[test]
    fn a_sibling_read_identifies_the_reaction_that_could_not_be_decoded() {
        assert_eq!(
            invalid_sibling_reactions(json!([{}])),
            "GET repos/owner/repo/issues/comments/402/reactions, record 1: missing field `content`"
        );
    }
    #[test]
    fn positional_reactions_cannot_authorize_resolution() {
        assert_eq!(
            invalid_sibling_reactions(json!([["+1", [null, "maintainer"]]])),
            "GET repos/owner/repo/issues/comments/402/reactions, record 1: expected a reaction object"
        );
        assert_eq!(
            invalid_sibling_reactions(json!([{"content":"+1","user":[null,"maintainer"]}])),
            "GET repos/owner/repo/issues/comments/402/reactions, record 1: expected a user object or null"
        );
    }

    #[test]
    fn a_missing_anchor_reaction_list_is_not_a_pending_sibling() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([
                {"id":401,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-01T00:00:00Z"},
                {"id":402,"path":"a","position":2,"pull_request_review_id":7,"created_at":"2026-01-02T00:00:00Z"}
            ]),
        );
        let missing = server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
            then.status(404).body("comment not found");
        });
        let error =
            complete(&forge, &comment(json!({"id":402})), Status::Agreed, None).unwrap_err();
        missing.assert();
        assert_eq!(
            error.to_string(),
            "Forgejo GET repos/owner/repo/issues/comments/401/reactions failed (404): comment not found"
        );
    }

    #[test]
    fn a_comment_from_another_review_cannot_supply_a_resolution_target() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([
                {"id":10,"path":"a","position":2,"pull_request_review_id":8}
            ]),
        );
        let update = server.mock(|when, then| {
            when.method(POST);
            then.status(200).json_body(
                json!({"id":10,"pull_request_review_id":8,"resolver":{"login":"maintainer"}}),
            );
        });
        let error = complete(
            &forge,
            &comment(json!({"id":10})),
            Status::Acknowledged,
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("another review"), "{error:#}");
        update.assert_calls(0);
    }

    #[test]
    fn reopening_a_viewer_owned_comment_without_a_path_never_sends_delete() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([{"id":10,"position":1,"pull_request_review_id":7,"resolver":{"login":"maintainer"}}]),
        );
        let delete = server.mock(|when, then| {
            when.method(DELETE);
            then.status(200);
        });
        let Err(error) = plan(
            &forge,
            &comment(json!({"id":10})),
            Intent::ReopenIfOwned(None),
        ) else {
            panic!("expected unknown-grouping reopen error");
        };
        assert!(
            error
                .to_string()
                .contains("not provide enough information to group the comments"),
            "{error:#}"
        );
        let error = reopen(
            &forge,
            &comment(json!({"id":10})),
            reopening(7, 10),
            &ViewerState::for_viewer(Vec::new(), "maintainer", false),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not provide enough information to group the comments"),
            "{error:#}"
        );
        delete.assert_calls(0);
    }

    #[test]
    fn disagree_rejects_an_omitted_resolver_after_verified_ownership() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([{"id":10,"path":"a","position":1,"pull_request_review_id":7}]),
        );
        let error = plan(
            &forge,
            &comment(json!({"id":10,"path":"a","position":1,"pull_request_review_id":7})),
            Intent::ReopenIfOwned(Some(reopening(7, 10))),
        )
        .err()
        .unwrap();
        assert!(
            error.to_string().contains("omitted the resolver for #10"),
            "{error:#}"
        );
    }

    #[test]
    fn a_missing_native_id_in_a_different_review_does_not_obscure_the_target() {
        let target = comment(
            json!({"id":1,"path":"a","position":20,"pull_request_review_id":7,"resolver":{"login":"viewer"}}),
        );
        let other = Inline::in_review(
            json!({"id":2,"path":"a","position":20}),
            &crate::model::Review {
                id: 8,
                ..Default::default()
            },
            "viewer",
        )
        .unwrap();
        let all = [target, other];
        assert_eq!(
            start_for(&all, all[0].id, "viewer").unwrap(),
            reopening(7, 1)
        );
        assert_eq!(
            Conversation::find(Members::collect(&all, all[0].id).unwrap())
                .unwrap()
                .unwrap()
                .address()
                .unwrap()
                .comment
                .get(),
            1
        );
    }

    #[test]
    fn reopening_uses_the_comment_whose_resolver_was_checked() -> Result<()> {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            17,
            json!([
                {"id":8,"path":"a","position":2,"pull_request_review_id":17,"created_at":"2026-01-01T00:00:00.0002Z","resolver":{"login":"other"}},
                {"id":9,"path":"a","position":2,"pull_request_review_id":17,"created_at":"2026-01-01T00:00:00.0001Z","resolver":{"login":"maintainer"}}
            ]),
        );
        let reopened = server.mock(|when,then|{
            when.method(DELETE).path("/api/v1/repos/owner/repo/pulls/7/reviews/17/comments/9/resolution");
            then.json_body(json!({"id":9,"pull_request_review_id":17,"resolver":null,"user":{"login":"author"}}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/8/reactions");
            then.json_body(json!([]));
        });
        reopen(
            &forge,
            &comment(json!({"id":8})),
            reopening(17, 9),
            &ViewerState::for_viewer(Vec::new(), "maintainer", false),
        )
        .map_err(UpdateError::into_report)?;
        reopened.assert();
        Ok(())
    }

    fn pending_inline(server: &httpmock::MockServer) {
        use httpmock::prelude::*;
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/10");
            then.status(204);
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/api/v1/repos/owner/repo/issues/comments/10/reactions");
            then.json_body(json!([]));
        });
    }

    #[test]
    fn denied_reopening_before_reactions_preserves_the_rejection() {
        use crate::actions::{Finish, Item};
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([{"id":10,"path":"b","position":2,"pull_request_review_id":7,"resolver":{"login":"maintainer"}}]),
        );
        pending_inline(&server);
        let denied = server.mock(|when, then| {
            when.method(DELETE)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews/7/comments/10/resolution");
            then.status(403).body("forbidden");
        });
        let add = server.mock(|when, then| {
            when.method(POST);
            then.status(204);
        });
        let item = Item::detect(&forge, 10).unwrap();
        let transition = item.transition(&forge).unwrap();
        let error = Finish::Start
            .prepare(&transition)
            .unwrap()
            .apply()
            .unwrap_err();
        let UpdateError::Unchanged(reason) = error else {
            panic!("expected a rejection: {error:#}")
        };
        assert_eq!(
            reason.to_string(),
            "Forgejo did not confirm the conversation update for repos/owner/repo/pulls/7/reviews/7/comments/10/resolution (403): forbidden"
        );
        denied.assert();
        add.assert_calls(0);
    }

    #[test]
    fn an_ambiguous_not_found_after_ack_requires_verification() {
        use httpmock::prelude::*;
        let server = MockServer::start();
        let forge = review(
            &server,
            7,
            json!([
                {"id":10,"path":"b","position":2,"pull_request_review_id":7}
            ]),
        );
        let missing = server.mock(|when, then| {
            when.method(POST)
                .path("/api/v1/repos/owner/repo/pulls/7/reviews/7/comments/10/resolution");
            then.status(404).body("no conversation-resolution API");
        });
        pending_inline(&server);
        let add = server.mock(|when, then| {
            when.method(POST)
                .path("/api/v1/repos/owner/repo/issues/comments/10/reactions")
                .json_body(json!({"content":"rocket"}));
            then.status(204);
        });
        let restore = server.mock(|when, then| {
            when.method(DELETE)
                .path("/api/v1/repos/owner/repo/issues/comments/10/reactions")
                .json_body(json!({"content":"rocket"}));
            then.status(204);
        });
        let error =
            crate::actions::run(&forge, crate::actions::Verb::Ack, 10, "", false).unwrap_err();
        add.assert();
        restore.assert();
        missing.assert();
        let message = format!("{error:#}");
        assert!(
            message.contains("404")
                && message.contains("Check the resolver and your reactions")
                && message.contains("for #10.")
                && message.ends_with("Run: PR_FEEDBACK_FORGEJO_API_HOST='forge.test' pr-feedback snapshot --repo owner/repo --pr 7")
                && message.contains("stable snapshot")
                && message.contains("exit 0")
                && message.contains("before retrying ack") && message.contains("A null resolver in the snapshot may mean the server omitted it."),
            "{message}"
        );
    }
}
