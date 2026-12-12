use std::fmt;

use anyhow::{Result, anyhow, ensure};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::json;

use super::client::{
    Anchor,
    RequestData::{Get, Post},
};
use super::{Finding, Kind, Service};
use crate::actions::Reply;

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

#[derive(Deserialize)]
pub(super) struct Current {
    id: String,
    kind: DispositionKind,
    rationale: String,
    pub created_at: String,
}

impl Current {
    pub(super) fn matches(&self, kind: Kind, message: &str) -> bool {
        self.kind == DispositionKind::Command(kind) && self.rationale == message
    }
}

#[derive(Deserialize)]
struct StoredResponse {
    disposition: Stored,
}

#[derive(Deserialize)]
pub(super) struct Stored {
    id: String,
    claim_id: String,
    kind: DispositionKind,
    rationale: String,
}

#[derive(Debug)]
pub(super) struct Conflict(&'static str);

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Conflict {}

impl Service {
    fn claim(&self, review_id: &str, claim_id: &str) -> Result<Option<ProjectedClaim>> {
        for page in self.claim_pages::<ProjectedClaim>(review_id, None) {
            if let Some(claim) = page?.into_iter().find(|claim| claim.id == claim_id) {
                return Ok(Some(claim));
            }
        }
        Ok(None)
    }

    pub(super) fn current(
        &self,
        host: &str,
        slug: &str,
        finding: &Finding,
    ) -> Result<Option<Current>> {
        let response: ReviewResponse =
            self.request(&format!("/v1/reviews/{}", finding.review_id), Get(&[]))?;
        let owner = response.review.repo;
        ensure!(
            owner.forge_host == host && owner.slug == slug,
            "Error: The finding's review belongs to {} on {}, not {slug} on {host}.",
            owner.slug,
            owner.forge_host
        );
        let claim = self
            .claim(&finding.review_id, &finding.claim_id)?
            .filter(|claim| claim.anchor.path.as_deref() == Some(&finding.path))
            .ok_or_else(|| {
                anyhow!("Error: The finding's claim and path do not belong to its review.")
            })?;
        Ok(claim.disposition.current)
    }

    pub(super) fn record(
        &self,
        claim_id: &str,
        key: &str,
        kind: Kind,
        message: &str,
    ) -> Result<Stored> {
        let stored: StoredResponse = self.request(
            &format!("/v1/claims/{claim_id}/dispositions"),
            Post(&json!({"disposition_key": key, "kind": kind, "rationale": message})),
        )?;
        Ok(stored.disposition)
    }

    pub(super) fn confirm(
        &self,
        stored: Stored,
        finding: &Finding,
        kind: Kind,
        message: &str,
    ) -> Result<()> {
        ensure!(
            stored.claim_id == finding.claim_id
                && stored.kind == DispositionKind::Command(kind)
                && stored.rationale == message,
            Conflict(
                "Review service returned a different disposition than the one sent; inspect the claim before deciding again"
            )
        );
        let current = self
            .claim(&finding.review_id, &finding.claim_id)?
            .and_then(|claim| claim.disposition.current);
        ensure!(
            current.is_some_and(|decision| decision.id == stored.id),
            Conflict(
                "disposition was superseded by a later decision; inspect the claim before deciding again"
            )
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

pub(super) fn reusable(replies: Vec<Reply>, message: &str, cutoff: Option<&str>) -> Option<Reply> {
    let message = normalized(message);
    let cutoff = cutoff.map(millis);
    replies
        .into_iter()
        .filter(|reply| normalized(&reply.text) == message)
        .filter_map(|reply| {
            let created = millis(&reply.created_at);
            if let Some(time) = cutoff
                && created? <= time?
            {
                return None;
            }
            Some((created, reply))
        })
        .max_by(|(time_a, a), (time_b, b)| {
            time_a
                .zip(*time_b)
                .map_or(std::cmp::Ordering::Equal, |(left, right)| left.cmp(&right))
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|(_, reply)| reply)
}

#[cfg(test)]
mod tests {
    use super::super::tests::service;
    use super::*;
    use httpmock::prelude::*;

    fn reply(id: u64, text: &str, created_at: &str) -> Reply {
        Reply {
            id,
            url: format!("https://forge.test/#{id}"),
            text: text.into(),
            created_at: created_at.into(),
        }
    }

    #[test]
    fn reuses_the_newest_matching_text_after_newline_normalization() {
        let replies = vec![
            reply(1, "a\nb", "2026-11-10T10:00:00Z"),
            reply(2, "a\r\nb\n", "2026-11-10T11:00:00Z"),
            reply(3, "other", "2026-11-10T12:00:00Z"),
        ];
        assert_eq!(reusable(replies, "a\nb", None).unwrap().id, 2);
    }

    #[test]
    fn prefers_the_larger_id_on_a_millisecond_tie() {
        let replies = vec![
            reply(8, "Why", "2026-11-10T11:00:00.001100Z"),
            reply(7, "Why", "2026-11-10T11:00:00.001500Z"),
        ];
        assert_eq!(
            reusable(replies, "Why", Some("2026-11-10T11:00:00Z"))
                .unwrap()
                .id,
            8
        );
    }

    #[test]
    fn never_reuses_a_reply_at_or_before_the_current_decision() {
        let replies = vec![
            reply(8, "Why", "2026-11-10T11:00:00Z"),
            reply(7, "Why", "2026-11-10T12:00:00+01:00"),
        ];
        assert!(reusable(replies, "Why", Some("2026-11-10T11:00:00Z")).is_none());
    }

    fn finding() -> Finding {
        Finding {
            review_id: "R".into(),
            claim_id: "C1".into(),
            path: "src/a.ts".into(),
        }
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
        let stored = Stored {
            id: "D1".into(),
            claim_id: "C1".into(),
            kind: DispositionKind::Command(Kind::Dismissed),
            rationale: "Why".into(),
        };
        service(&server).confirm(stored, &finding(), Kind::Dismissed, "Why")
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
        let current = api
            .current("forge.test", "owner/repo", &finding())?
            .unwrap();
        assert!(current.matches(Kind::Reopened, "New evidence"));
        assert!(!current.matches(Kind::Dismissed, "New evidence"));
        assert!(!current.matches(Kind::Reopened, "Other"));
        let wrong_repo = api
            .current("forge.test", "owner/other", &finding())
            .err()
            .unwrap();
        assert_eq!(
            wrong_repo.to_string(),
            "Error: The finding's review belongs to owner/repo on forge.test, not owner/other on forge.test."
        );
        let other = Finding {
            path: "src/b.ts".into(),
            ..finding()
        };
        let wrong_path = api
            .current("forge.test", "owner/repo", &other)
            .err()
            .unwrap();
        assert_eq!(
            wrong_path.to_string(),
            "Error: The finding's claim and path do not belong to its review."
        );
        Ok(())
    }

    #[test]
    fn posts_the_persisted_reply_key_and_refuses_a_later_decision() -> Result<()> {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(POST)
                .path("/v1/claims/C1/dispositions")
                .header("authorization", "Bearer fixture-capability")
                .header("content-type", "application/json")
                .json_body(json!({
                    "disposition_key": "forgejo:code.j4k.dev:owner/repo:7:outcome:501",
                    "kind": "dismissed", "rationale": "Not a defect"
                }));
            then.status(201).json_body(json!({"disposition": {
                "id": "D1", "claim_id": "C1", "kind": "dismissed", "rationale": "Not a defect"
            }}));
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims");
            then.json_body(json!({
                "items": [{
                    "id": "C1", "anchor": {"path": "src/a.ts"},
                    "disposition": {"current": {
                        "id": "D2", "kind": "fixed", "rationale": "Fixed",
                        "created_at": "2026-11-10T11:00:00Z"
                    }}
                }],
                "next_after": null
            }));
        });
        let api = service(&server);
        let key = key("code.j4k.dev", "owner/repo", 7, 501);
        let stored = api.record("C1", &key, Kind::Dismissed, "Not a defect")?;
        let error = api
            .confirm(stored, &finding(), Kind::Dismissed, "Not a defect")
            .unwrap_err();
        let warning = super::super::partial_failure(
            "Reply posted (https://forge.test/#501) and dismissed recorded with the review service",
            error,
            Kind::Dismissed,
            301,
            Some("https://forge.test/#501"),
        );
        assert_eq!(
            warning.to_string(),
            "Warning: Reply posted (https://forge.test/#501) and dismissed recorded with the review service, but a later step failed: disposition was superseded by a later decision; inspect the claim before deciding again\nReply URL: https://forge.test/#501"
        );
        Ok(())
    }

    #[test]
    fn a_different_stored_rationale_is_a_conflict_before_confirming_the_id() {
        let server = MockServer::start();
        let stored = Stored {
            id: "D1".into(),
            claim_id: "C1".into(),
            kind: DispositionKind::Command(Kind::Dismissed),
            rationale: "Other".into(),
        };
        let error = service(&server)
            .confirm(stored, &finding(), Kind::Dismissed, "Why")
            .unwrap_err();
        assert!(error.is::<Conflict>());
        assert_eq!(
            error.to_string(),
            "Review service returned a different disposition than the one sent; inspect the claim before deciding again"
        );
    }
}
