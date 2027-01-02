use anyhow::{Result, anyhow, ensure};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::json;

use super::client::{
    Anchor,
    RequestData::{Get, Post},
};
use super::{Finding, Kind, Service};
use crate::model::{PriorReply, ReplyRef};

#[derive(Deserialize)]
struct ReviewResponse {
    review: Review,
}

#[derive(Deserialize)]
struct Review {
    repo: Repository,
}

#[derive(Deserialize)]
struct Repository {
    forge_host: String,
    slug: String,
}

#[derive(Deserialize)]
struct ProjectedClaim {
    id: String,
    anchor: Anchor,
    disposition: Projection,
}

#[derive(Deserialize)]
struct Projection {
    #[serde(deserialize_with = "Option::deserialize")]
    current: Option<Current>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum DispositionKind {
    Fixed,
    WontFix,
    #[serde(untagged)]
    Command(Kind),
}

fn disposition_id<'de, D: serde::Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    let id = String::deserialize(input)?;
    if id.trim().is_empty() {
        return Err(serde::de::Error::custom("empty disposition ID"));
    }
    Ok(id)
}

#[derive(Deserialize)]
pub(super) struct Current {
    #[serde(deserialize_with = "disposition_id")]
    pub id: String,
    #[serde(flatten)]
    pub(super) action: Action,
    pub created_at: String,
}

#[derive(Deserialize)]
pub(super) struct Action {
    kind: DispositionKind,
    rationale: String,
}

impl Action {
    pub(super) fn matches(&self, kind: Kind, message: &str) -> bool {
        self.kind == DispositionKind::Command(kind) && self.rationale == message
    }
}

#[derive(Deserialize)]
struct StoredResponse {
    disposition: Stored,
}

#[derive(Deserialize)]
struct Stored {
    #[serde(deserialize_with = "disposition_id")]
    id: String,
    claim_id: String,
    #[serde(flatten)]
    action: Action,
}

impl Service {
    fn claim(&self, review_id: &str, claim_id: &str) -> Result<Option<ProjectedClaim>> {
        for page in self.claim_pages::<ProjectedClaim>(review_id, None) {
            if let Some(claim) = page?.into_iter().find(|claim| claim.id == claim_id) {
                return Ok(Some(claim));
            }
        }
        Ok(None)
    }

    pub(super) fn current(&self, finding: &Finding) -> Result<Option<Current>> {
        let response: ReviewResponse =
            self.request(&format!("/v1/reviews/{}", finding.review_id), Get(&[]))?;
        let owner = response.review.repo;
        let host = self.host.as_str();
        let slug = self.slug.as_str();
        ensure!(
            owner.forge_host == host && owner.slug == slug,
            "Error: The finding's review belongs to {} on {}, not {slug} on {host}.",
            owner.slug,
            owner.forge_host
        );
        let claim = self
            .claim(&finding.review_id, &finding.claim_id)?
            .ok_or_else(|| anyhow!("Error: The finding's claim does not belong to its review."))?;
        if let Some(path) = &finding.inline_path {
            ensure!(
                claim.anchor.path.as_ref() == Some(path),
                "Error: The claim's anchor path is missing or differs from the finding's inline path."
            );
        }
        Ok(claim.disposition.current)
    }

    pub(super) fn record(
        &self,
        claim_id: &str,
        key: &str,
        kind: Kind,
        message: &str,
    ) -> Result<String> {
        let response: StoredResponse = self.request(
            &format!("/v1/claims/{claim_id}/dispositions"),
            Post(&json!({"disposition_key": key, "kind": kind, "rationale": message})),
        )?;
        let stored = response.disposition;
        ensure!(
            stored.claim_id == claim_id && stored.action.matches(kind, message),
            "Review service returned a different disposition than the one sent; the requested disposition is unconfirmed."
        );
        Ok(stored.id)
    }

    pub(super) fn confirm(&self, stored_id: &str, finding: &Finding) -> Result<()> {
        let current = self
            .claim(&finding.review_id, &finding.claim_id)?
            .and_then(|claim| claim.disposition.current);
        ensure!(
            current.is_some_and(|decision| decision.id == stored_id),
            "Could not confirm the recorded disposition as current."
        );
        Ok(())
    }
}

pub(super) fn key(host: &str, slug: &str, pr: u64, reply: u64) -> String {
    format!("forgejo:{host}:{slug}:{pr}:outcome:{reply}")
}

fn millis(text: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|t| t.timestamp_millis())
}

fn normalized(text: &str) -> String {
    crate::markers::trim_text(text).replace("\r\n", "\n")
}

pub(super) fn reusable(
    replies: Vec<PriorReply>,
    message: &str,
    cutoff: Option<&str>,
) -> Option<ReplyRef> {
    let message = normalized(message);
    let cutoff = match cutoff {
        Some(text) => Some(millis(text)?),
        None => None,
    };
    replies
        .into_iter()
        .filter(|reply| normalized(&reply.text) == message)
        .map(|reply| {
            (
                reply.created_at.as_deref().and_then(millis),
                reply.reference,
            )
        })
        .filter(|(created, _)| match cutoff {
            Some(limit) => created.is_some_and(|time| time > limit),
            None => true,
        })
        .max_by_key(|(created, reply)| (*created, reply.id()))
        .map(|(_, reply)| reply)
}

#[cfg(test)]
mod tests {
    use super::super::tests::{dismissal_fixture, finding, service};
    use super::*;
    use crate::service::Failure;
    use httpmock::prelude::*;

    #[test]
    fn current_disposition_requires_a_nonblank_id() {
        let error = serde_json::from_value::<Current>(json!({
            "id": "  ", "kind": "dismissed", "rationale": "Why",
            "created_at": "2026-11-10T11:00:00Z"
        }))
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "empty disposition ID");
    }

    #[test]
    fn stored_disposition_requires_a_nonblank_id() {
        let error = serde_json::from_value::<Stored>(json!({
            "id": "  ", "claim_id": "C1", "kind": "dismissed", "rationale": "Why"
        }))
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "empty disposition ID");
    }

    fn reply(id: u64, text: &str, created_at: &str) -> PriorReply {
        PriorReply {
            reference: ReplyRef::new(id, Some(format!("https://forge.test/#{id}"))).unwrap(),
            text: text.into(),
            created_at: Some(created_at.into()),
        }
    }

    #[test]
    fn reuses_the_newest_matching_text_after_newline_normalization() {
        let replies = vec![
            reply(4, "a\nb", "2026-11-10T10:00:00Z"),
            reply(2, "a\r\nb\n", "2026-11-10T11:00:00Z"),
            reply(3, "other", "2026-11-10T12:00:00Z"),
        ];
        assert_eq!(reusable(replies, "a\nb", None).unwrap().id(), 2);
    }

    #[test]
    fn prefers_the_larger_id_on_a_millisecond_tie() {
        let replies = vec![
            reply(6, "Why", "2026-11-10T11:00:00.001900Z"),
            reply(8, "Why", "2026-11-10T11:00:00.001100Z"),
            reply(7, "Why", "2026-11-10T11:00:00.001500Z"),
        ];
        assert_eq!(
            reusable(replies, "Why", Some("2026-11-10T11:00:00Z"))
                .unwrap()
                .id(),
            8
        );
    }

    #[test]
    fn never_reuses_a_reply_at_or_before_the_current_decision() {
        let replies = vec![
            reply(8, "Why", "2026-11-10T11:00:00Z"),
            reply(7, "Why", "2026-11-10T11:59:59+01:00"),
        ];
        assert!(reusable(replies, "Why", Some("2026-11-10T11:00:00Z")).is_none());
    }

    #[test]
    fn a_dated_match_outranks_an_undated_reply_with_a_larger_id() {
        let replies = vec![
            reply(2, "Why", "2026-11-10T11:00:00Z"),
            reply(3, "Why", ""),
            reply(4, "Why", "2026-11-10T10:00:00Z"),
        ];
        assert_eq!(reusable(replies, "Why", None).unwrap().id(), 2);
    }

    #[test]
    fn an_unknown_cutoff_cannot_establish_that_a_reply_is_newer() {
        let replies = vec![reply(3, "Why", "2026-11-10T11:00:00Z")];
        assert!(reusable(replies, "Why", Some("invalid")).is_none());
    }

    #[test]
    fn an_undated_reply_cannot_clear_a_cutoff() {
        let replies = vec![reply(3, "Why", "")];
        assert!(reusable(replies, "Why", Some("2026-11-10T11:00:00Z")).is_none());
    }

    #[test]
    fn without_dates_or_a_cutoff_the_larger_id_wins() {
        let replies = vec![
            reply(1, "Why", ""),
            reply(3, "Why", ""),
            reply(2, "Why", ""),
        ];
        assert_eq!(reusable(replies, "Why", None).unwrap().id(), 3);
    }

    #[test]
    fn stops_pagination_if_the_cursor_repeats() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims");
            then.json_body(json!({"items":[],"next_after":"again"}));
        });
        let error = service(&server).claim("R", "C1").err().unwrap();
        assert_eq!(
            error.to_string(),
            "Review service claims cursor repeated for review R"
        );
    }

    #[test]
    fn confirms_a_matching_decision_from_a_later_page() -> Result<()> {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims")
                .query_param_missing("after");
            then.json_body(json!({
                "items": [{"id":"other","anchor":{},"disposition":{"current":null}}],
                "next_after":"more"
            }));
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims").query_param("after","more");
            then.json_body(json!({
                "items": [{
                    "id":"C1","anchor":{"path":"src/a.ts"},
                    "disposition":{"current":{
                        "id":"D1","kind":"dismissed","rationale":"Why","created_at":"2026-11-10T11:00:00Z"
                    }}
                }],
                "next_after":null
            }));
        });
        service(&server).confirm("D1", &finding())
    }

    #[test]
    fn checks_the_repository_and_claim_path_before_reusing_a_decision() -> Result<()> {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/v1/reviews/R");
            then.json_body(
                json!({"review":{"repo":{"forge_host":"forge.test","slug":"owner/repo"}}}),
            );
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims")
                .query_param_missing("destination");
            then.json_body(json!({
                "items": [{
                    "id": "C1", "anchor": {"path": "src/a.ts"},
                    "disposition": {"current": {
                        "id": "D1", "kind": "reopened", "rationale": "New evidence",
                        "created_at": "2026-11-10T11:00:00Z"
                    }}
                }],
                "next_after": "unneeded"
            }));
        });
        let api = service(&server);
        use crate::service::Decision;
        let subject = finding();
        let existing = Decision::check(
            service(&server),
            7,
            &subject,
            Kind::Reopened,
            "New evidence",
        )?;
        assert_eq!(
            existing.current_decision(),
            "Current disposition \"D1\" matches the requested action and message."
        );
        let Decision::Recorded(receipt) = existing else {
            panic!("a matching decision must be reused")
        };
        assert_eq!(receipt.id(), "D1");
        assert!(receipt.reply().is_none());
        let changed = Decision::check(
            service(&server),
            7,
            &subject,
            Kind::Dismissed,
            "New evidence",
        )?;
        assert_eq!(
            changed.current_decision(),
            "Current disposition \"D1\" differs in action or message."
        );
        let Decision::Pending(pending) = changed else {
            panic!("a different decision cannot be reused")
        };
        let old = reply(501, "New evidence", "2026-11-10T10:59:59Z");
        assert!(pending.reusable(vec![old]).is_none());
        let newer = reply(502, "New evidence", "2026-11-10T11:00:01Z");
        assert_eq!(pending.reusable(vec![newer]).unwrap().id(), 502);
        let standalone = Finding {
            inline_path: None,
            ..finding()
        };
        let changed_message =
            Decision::check(service(&server), 7, &standalone, Kind::Reopened, "Other")?;
        assert_eq!(
            changed_message.current_decision(),
            "Current disposition \"D1\" differs in action or message."
        );
        assert!(matches!(changed_message, Decision::Pending(_)));
        let wrong_repo = Service::new(
            "forge.test",
            "owner/other",
            server.base_url(),
            "fixture-capability".into(),
        )
        .current(&finding())
        .err()
        .unwrap();
        assert_eq!(
            wrong_repo.to_string(),
            "Error: The finding's review belongs to owner/repo on forge.test, not owner/other on forge.test."
        );
        let wrong_host = Service::new(
            "other.test",
            "owner/repo",
            server.base_url(),
            "fixture-capability".into(),
        )
        .current(&finding())
        .err()
        .unwrap();
        assert_eq!(
            wrong_host.to_string(),
            "Error: The finding's review belongs to owner/repo on forge.test, not owner/repo on other.test."
        );
        let other = Finding {
            inline_path: Some("src/b.ts".into()),
            ..finding()
        };
        let wrong_path = api.current(&other).err().unwrap();
        assert_eq!(
            wrong_path.to_string(),
            "Error: The claim's anchor path is missing or differs from the finding's inline path."
        );
        Ok(())
    }

    #[test]
    fn posts_the_persisted_reply_key_and_detects_a_different_current_decision() {
        let server = MockServer::start();
        let write = server.mock(|when, then| {
            when.method(POST)
                .path("/v1/claims/C1/dispositions")
                .header("authorization", "Bearer fixture-capability")
                .header("content-type", "application/json")
                .json_body(json!({
                    "disposition_key": "forgejo:forge.test:owner/repo:7:outcome:501",
                    "kind": "dismissed", "rationale": "Not a defect"
                }));
            then.status(201).json_body(json!({"disposition": {
                "id": "D1", "claim_id": "C1", "kind": "dismissed", "rationale": "Not a defect"
            }}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/v1/reviews/R/claims")
                .query_param_missing("after");
            then.json_body(json!({
                "items": [{
                    "id": "other", "anchor": {},
                    "disposition": {"current": {
                        "id": "D1", "kind": "dismissed", "rationale": "Not a defect",
                        "created_at": "2026-11-10T10:00:00Z"
                    }}
                }],
                "next_after": "next"
            }));
        });
        let second_page = server.mock(|when, then| {
            when.method(GET)
                .path("/v1/reviews/R/claims")
                .query_param("after", "next");
            then.json_body(json!({
                "items": [{
                    "id": "C1", "anchor": {"path": "src/a.ts"},
                    "disposition": {"current": {
                        "id": "D2", "kind": "dismissed", "rationale": "Not a defect",
                        "created_at": "2026-11-10T11:00:00Z"
                    }}
                }],
                "next_after": null
            }));
        });
        let subject = finding();
        let (pending, _) =
            dismissal_fixture(&server, &subject, Kind::Dismissed, "Not a defect", "C1");
        let failure = pending
            .record(ReplyRef::new(501, None).unwrap())
            .err()
            .unwrap();
        let Failure::Recorded { receipt, error } = failure else {
            panic!("expected recorded disposition")
        };
        write.assert_calls(1);
        second_page.assert_calls(1);
        assert_eq!(receipt.id(), "D1");
        assert_eq!(
            error.to_string(),
            "Could not confirm the recorded disposition as current."
        );
    }

    #[test]
    fn rejects_a_matching_action_stored_for_another_claim() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(POST).path("/v1/claims/C1/dispositions");
            then.json_body(json!({"disposition": {
                "id": "D1", "claim_id": "C2", "kind": "dismissed", "rationale": "Why"
            }}));
        });
        let error = service(&server)
            .record("C1", "key", Kind::Dismissed, "Why")
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Review service returned a different disposition than the one sent; the requested disposition is unconfirmed."
        );
    }

    #[test]
    fn a_different_stored_rationale_is_a_conflict_before_confirming_the_id() {
        let server = MockServer::start();
        server.mock(|when,then|{
            when.method(POST).path("/v1/claims/C1/dispositions");
            then.json_body(json!({"disposition":{"id":"D1","claim_id":"C1","kind":"dismissed","rationale":"Other"}}));
        });
        let confirmation = server.mock(|when, then| {
            when.method(GET).path("/v1/reviews/R/claims");
            then.status(500);
        });
        let subject = finding();
        let (pending, _) = dismissal_fixture(&server, &subject, Kind::Dismissed, "Why", "C1");
        let failure = pending
            .record(reply(501, "Why", "2026-11-10T11:00:00Z").reference)
            .err()
            .unwrap();
        let Failure::UnverifiedWrite { reply, error } = failure else {
            panic!("cannot trust a different rationale")
        };
        confirmation.assert_calls(0);
        assert_eq!(reply.url(), Some("https://forge.test/#501"));
        assert_eq!(
            error.to_string(),
            "Review service returned a different disposition than the one sent; the requested disposition is unconfirmed."
        );
    }
}
