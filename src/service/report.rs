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
    title: String,
    anchor: Anchor,
}

fn pass_state(
    mut passes: Vec<Pass>,
    fetch_coverage: impl FnOnce(&str) -> Result<Coverage>,
) -> Result<Value> {
    let Some(Pass { id, sealed_at }) = passes.pop() else {
        return Ok(json!({"state": "none"}));
    };
    let Some(sealed_at) = sealed_at else {
        return Ok(json!({"state": "pending", "id": id}));
    };
    let coverage = fetch_coverage(&id)?;
    Ok(json!({
        "state": "sealed",
        "id": id,
        "sealedAt": sealed_at,
        "complete": coverage.complete,
        "slots": coverage.slots,
    }))
}

impl Service {
    fn newest_pass(&self, review_id: &str) -> Result<Value> {
        let response: Passes =
            self.request(&format!("/v1/reviews/{review_id}/passes"), Get(&[]))?;
        pass_state(response.passes, |id| {
            self.request(
                &format!("/v1/reviews/{review_id}/coverage"),
                Get(&[("pass_id", id)]),
            )
        })
    }

    fn claims(&self, review_id: &str, destination: &str) -> Result<Vec<Value>> {
        let mut claims = Vec::new();
        for page in self.claim_pages::<Claim>(review_id, Some(destination)) {
            claims.extend(page?.into_iter().map(|claim| {
                json!({
                    "id": claim.id,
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
            Issue {
                updated_at: Some("2026-11-12T05:36:22Z".into()),
                ..issue(
                    10,
                    -2,
                    &body.replace("01M71ZA6QAKR3HA7G41W0553BN", "01M71ZA6QAKR3HA7G41W0553BP"),
                )
            },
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
        let pass = |id: &str, sealed_at: Option<&str>| Pass {
            id: id.into(),
            sealed_at: sealed_at.map(Into::into),
        };
        let no_coverage = |_: &str| -> Result<Coverage> { Err(anyhow!("coverage was fetched")) };
        assert_eq!(
            pass_state(vec![], no_coverage).unwrap(),
            json!({"state":"none"})
        );
        assert_eq!(
            pass_state(
                vec![pass("OLD", Some("yesterday")), pass("NEW", None)],
                no_coverage
            )
            .unwrap(),
            json!({"state":"pending","id":"NEW"})
        );
    }

    #[test]
    fn a_missing_seal_field_is_not_an_unsealed_pass() {
        assert!(serde_json::from_value::<Passes>(json!({"passes":[{"id":"P"}]})).is_err());
    }

    #[test]
    fn projects_claims_with_or_without_severity_from_every_destination() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims")
                .query_param("destination", "unadjudicated")
                .query_param("limit", "500")
                .query_param_missing("after");
            then.json_body(json!({
                "items": [{
                    "id": "C1", "severity": "high", "title": "A",
                    "anchor": {"path": "src/a.ts", "line": 3}
                }],
                "next_after": "next + page"
            }));
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims")
                .query_param("destination", "unadjudicated")
                .query_param("after", "next + page");
            then.json_body(json!({
                "items": [{"id": "C2", "title": "B", "anchor": {}}],
                "next_after": null
            }));
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims")
                .query_param("destination", "ungrounded");
            then.json_body(json!({
                "items": [
                    {"id": "C3", "title": "C", "anchor": {"path": "src/c.ts"}},
                    {"id": "C4", "severity": "low", "title": "D", "anchor": {}}
                ],
                "next_after": null
            }));
        });
        server.mock(|when, then| {
            when.path("/v1/reviews/R/claims")
                .query_param("destination", "grounding-pending");
            then.json_body(json!({
                "items": [
                    {"id": "C5", "severity": "low", "title": "E", "anchor": {"path": null}},
                    {"id": "C6", "title": "F", "anchor": {"path": "src/f.ts"}}
                ],
                "next_after": null
            }));
        });
        let service = service(&server);
        assert_eq!(
            service.claims("R", "unadjudicated").unwrap(),
            vec![
                json!({"id": "C1", "title": "A", "path": "src/a.ts"}),
                json!({"id": "C2", "title": "B", "path": null}),
            ]
        );
        assert_eq!(
            service.claims("R", "ungrounded").unwrap(),
            vec![
                json!({"id": "C3", "title": "C", "path": "src/c.ts"}),
                json!({"id": "C4", "title": "D", "path": null}),
            ]
        );
        assert_eq!(
            service.claims("R", "grounding-pending").unwrap(),
            vec![
                json!({"id": "C5", "title": "E", "path": null}),
                json!({"id": "C6", "title": "F", "path": "src/f.ts"}),
            ]
        );
    }
}
