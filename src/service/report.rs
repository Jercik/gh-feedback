use std::sync::LazyLock;
use std::thread;

use anyhow::{Result, anyhow};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::client::{Anchor, RequestData::Get};
use super::{Service, ULID, is_actions};
use crate::model::Issue;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Summary<'a> {
    comment_id: u64,
    updated_at: Option<&'a str>,
    pub stamp: Option<Stamp<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Stamp<'a> {
    pub review_id: &'a str,
    head: &'a str,
}

fn stamp(body: &str) -> Option<Stamp<'_>> {
    static STAMP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^\*\*Review\*\* `({ULID})` — head `([0-9a-f]{{40}})`$"
        ))
        .unwrap()
    });
    let (_, [review_id, head]) = STAMP.captures(body.lines().nth(1)?)?.extract();
    Some(Stamp { review_id, head })
}

pub(super) fn summary(issues: &[Issue]) -> Option<Summary<'_>> {
    let first = issues
        .iter()
        .filter(|issue| {
            is_actions(issue.user.id) && issue.body.starts_with("<!-- review:summary -->")
        })
        .min_by_key(|issue| issue.id)?;
    Some(Summary {
        comment_id: first.id,
        updated_at: first.updated_at.as_deref(),
        stamp: stamp(&first.body),
    })
}

#[derive(Deserialize)]
struct Passes {
    passes: Vec<Pass>,
}

#[derive(Deserialize)]
struct Pass {
    id: String,
    #[serde(deserialize_with = "Option::deserialize")]
    sealed_at: Option<String>,
}

#[derive(Deserialize)]
struct Coverage {
    complete: bool,
    slots: Vec<Slot>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase"))]
struct Slot {
    lens: String,
    part: String,
    arm: String,
    unit_status: UnitStatus,
    completed_with_loss: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum UnitStatus {
    ClaimsEmitted,
    NoClaims,
    UnitFailed,
    Pending,
    Abandoned,
}

#[derive(Deserialize)]
struct Claim {
    id: String,
    severity: String,
    title: String,
    anchor: Anchor,
}

impl Service {
    fn newest_pass(&self, review_id: &str) -> Result<Value> {
        let mut response: Passes =
            self.request(&format!("/v1/reviews/{review_id}/passes"), Get(&[]))?;
        let Some(Pass { id, sealed_at }) = response.passes.pop() else {
            return Ok(json!({"state": "none"}));
        };
        let Some(sealed_at) = sealed_at else {
            return Ok(json!({"state": "pending", "id": id}));
        };
        let coverage: Coverage = self.request(
            &format!("/v1/reviews/{review_id}/coverage"),
            Get(&[("pass_id", &id)]),
        )?;
        Ok(json!({
            "state": "sealed",
            "id": id,
            "sealedAt": sealed_at,
            "complete": coverage.complete,
            "slots": coverage.slots,
        }))
    }

    fn claims(&self, review_id: &str, destination: &str) -> Result<Vec<Value>> {
        let mut claims = Vec::new();
        for page in self.claim_pages::<Claim>(review_id, Some(destination)) {
            claims.extend(page?.into_iter().map(|claim| {
                json!({
                    "id": claim.id,
                    "severity": claim.severity,
                    "title": claim.title,
                    "path": claim.anchor.path,
                })
            }));
        }
        Ok(claims)
    }

    pub(super) fn facts(&self, review_id: &str) -> Result<Value> {
        let pass = self.newest_pass(review_id)?;
        thread::scope(|scope| {
            let unadjudicated = scope.spawn(|| self.claims(review_id, "unadjudicated"));
            let ungrounded = scope.spawn(|| self.claims(review_id, "ungrounded"));
            let pending = self.claims(review_id, "grounding-pending");
            let join = |task: thread::ScopedJoinHandle<'_, Result<Vec<Value>>>| {
                task.join()
                    .map_err(|_| anyhow!("Review service claim request panicked"))?
            };
            Ok(json!({
                "id": review_id,
                "pass": pass,
                "claims": {
                    "unadjudicated": join(unadjudicated)?,
                    "ungrounded": join(ungrounded)?,
                    "groundingPending": pending?,
                }
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::service;
    use super::*;
    use crate::model::User;
    use httpmock::MockServer;

    fn issue(id: u64, author: i64, body: &str) -> Issue {
        Issue {
            id,
            user: User {
                id: Some(author),
                login: Some("example".into()),
            },
            body: body.into(),
            ..Issue::default()
        }
    }

    #[test]
    fn first_actions_summary_wins_even_if_updated_or_listed_later() {
        let body = "<!-- review:summary -->\n**Review** `01M71ZA6QAKR3HA7G41W0553BN` — head `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa`\n\nReport";
        let issues = [
            issue(1, 5, body),
            issue(2, -2, &format!(" {body}")),
            issue(9, -2, "<!-- review:summary -->\nSkipped: fork PR"),
            Issue {
                updated_at: Some("2026-11-10T05:36:22Z".into()),
                ..issue(4, -2, body)
            },
            issue(
                10,
                -2,
                &body.replace("01M71ZA6QAKR3HA7G41W0553BN", "01M71ZA6QAKR3HA7G41W0553BP"),
            ),
        ];
        assert_eq!(
            json!(summary(&issues)),
            json!({
                "commentId":4,"updatedAt":"2026-11-10T05:36:22Z",
                "stamp":{"reviewId":"01M71ZA6QAKR3HA7G41W0553BN","head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
            })
        );
    }

    #[test]
    fn reads_the_second_line_of_a_crlf_report() {
        let body = "<!-- review:summary -->\r\n**Review** `01M71ZA6QAKR3HA7G41W0553BN` — head `aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa`\r\n\r\nReport";
        let found = stamp(body).unwrap();
        assert_eq!(found.review_id, "01M71ZA6QAKR3HA7G41W0553BN");
        assert_eq!(found.head, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    }

    #[test]
    fn ignores_an_uppercase_head_in_the_stamp() {
        assert!(stamp("summary\n**Review** `01M71ZA6QAKR3HA7G41W0553BN` — head `Aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa`").is_none());
    }

    #[test]
    fn absent_and_unsealed_passes_have_no_coverage() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/v1/reviews/R/passes");
            then.json_body(json!({"passes":[]}));
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/S/passes");
            then.json_body(json!({"passes": [
                {"id": "OLD", "sealed_at": "yesterday"},
                {"id": "NEW", "sealed_at": null},
            ]}));
        });
        let api = service(&server);
        assert_eq!(api.newest_pass("R").unwrap(), json!({"state":"none"}));
        assert_eq!(
            api.newest_pass("S").unwrap(),
            json!({"state":"pending","id":"NEW"})
        );
    }

    #[test]
    fn a_missing_seal_field_is_not_an_unsealed_pass() {
        assert!(serde_json::from_value::<Passes>(json!({"passes":[{"id":"P"}]})).is_err());
    }
}
