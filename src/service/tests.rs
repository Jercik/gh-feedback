use super::*;
use httpmock::prelude::*;
use serde_json::json;

const COMMENT: &str = "<!-- review:claim:01M71ZA6QAKR3HA7G41W0553BP -->\r\n**High** Title\r\n\r\nclaim `01M71ZA6QAKR3HA7G41W0553BP` of review `01M71ZA6QAKR3HA7G41W0553BN`\r\n";

#[test]
fn matches_the_identity_line_to_the_leading_marker() {
    assert_eq!(
        parse_finding(Some(-2), "src/a.ts", COMMENT),
        Some(Finding {
            claim_id: "01M71ZA6QAKR3HA7G41W0553BP".into(),
            review_id: "01M71ZA6QAKR3HA7G41W0553BN".into(),
            path: "src/a.ts".into(),
        })
    );
}

#[test]
fn rejects_impersonated_or_ambiguous_findings() {
    assert_eq!(parse_finding(Some(5), "src/a.ts", COMMENT), None);
    assert_eq!(parse_finding(None, "src/a.ts", COMMENT), None);
    assert_eq!(parse_finding(Some(-2), "", COMMENT), None);
    let misplaced = format!(" {COMMENT}");
    assert_eq!(parse_finding(Some(-2), "a", &misplaced), None);
    let mismatch = COMMENT.replace("BP -->", "BQ -->");
    assert_eq!(parse_finding(Some(-2), "a", &mismatch), None);
    let embedded = COMMENT.replace("claim `", "see claim `");
    assert_eq!(parse_finding(Some(-2), "a", &embedded), None);
    let malformed = COMMENT.replace("BP", "BI");
    assert_eq!(parse_finding(Some(-2), "a", &malformed), None);
}

#[test]
fn measures_rationales_in_utf16_units_and_rejects_nul() {
    rationale(&"🦀".repeat(8192)).unwrap();
    assert!(rationale(&"a".repeat(16385)).is_err());
    assert!(rationale(&"🦀".repeat(8193)).is_err());
    assert!(rationale("").is_err());
    assert!(rationale("a\0b").is_err());
}

pub(super) fn service(server: &MockServer) -> Service {
    Service::new(server.base_url(), "fixture-capability".into())
}

#[test]
fn review_without_a_summary_reports_null_facts() -> Result<()> {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.json_body(
            json!([{"id": 5, "user": {"id": 2, "login": "human"}, "body": "Looks fine"}]),
        );
    });
    assert_eq!(
        review(&crate::forge::fixture(&server))?,
        json!({
            "schema": "pr-feedback.review", "version": 1,
            "host": "forge.test", "slug": "owner/repo", "pr": 7,
            "summary": null, "review": null
        })
    );
    Ok(())
}

#[test]
fn skipped_review_retains_the_summary_without_fetching_facts() -> Result<()> {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.json_body(json!([{
            "id": 6, "user": {"id": -2, "login": "actions"},
            "body": "<!-- review:summary -->\nSkipped: fork PR"
        }]));
    });
    assert_eq!(
        review(&crate::forge::fixture(&server))?,
        json!({
            "schema": "pr-feedback.review", "version": 1,
            "host": "forge.test", "slug": "owner/repo", "pr": 7,
            "summary": {"commentId": 6, "updatedAt": null, "stamp": null}, "review": null
        })
    );
    Ok(())
}

#[test]
fn a_failed_write_after_a_reply_reports_the_url_and_how_to_resume() {
    let warning = partial_failure(
        "Reply posted (https://forge.test/#501)",
        anyhow!("Review service POST /v1/claims/C1/dispositions failed (503)"),
        Kind::Reopened,
        301,
        Some("https://forge.test/#501"),
    );
    assert_eq!(
        warning.to_string(),
        "Warning: Reply posted (https://forge.test/#501), but a later step failed: Review service POST /v1/claims/C1/dispositions failed (503)\nRerun 'reopen 301' with the same message: it is safe and completes the missing steps.\nReply URL: https://forge.test/#501"
    );
}

#[test]
fn newest_sealed_pass_and_complete_destination_lists() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/v1/reviews/R/passes")
            .header("authorization", "Bearer fixture-capability")
            .header("accept", "application/json");
        then.json_body(json!({"passes": [
            {"id": "OLD", "sealed_at": null},
            {"id": "NEW", "sealed_at": "2026-11-10T05:36:45.478Z", "extra": true}
        ]}));
    });
    server.mock(|when, then| {
        when.path("/v1/reviews/R/coverage")
            .query_param("pass_id", "NEW");
        then.json_body(json!({"complete": false, "slots": [{
            "lens": "general-bug", "part": "whole", "arm": "default",
            "unit_status": "unit-failed", "completed_with_loss": true, "runs": []
        }]}));
    });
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
            "items": [{"id": "C2", "severity": "low", "title": "B", "anchor": {}}],
            "next_after": null
        }));
    });
    server.mock(|when, then| {
        when.path("/v1/reviews/R/claims")
            .query_param("destination", "ungrounded");
        then.json_body(json!({"items": [], "next_after": null}));
    });
    server.mock(|when, then| {
        when.path("/v1/reviews/R/claims")
            .query_param("destination", "grounding-pending");
        then.json_body(json!({
            "items": [{"id": "C3", "severity": "low", "title": "C", "anchor": {"path": null}}],
            "next_after": null
        }));
    });
    assert_eq!(
        service(&server).facts("R").unwrap(),
        json!({
            "id": "R",
            "pass": {
                "state": "sealed", "id": "NEW", "sealedAt": "2026-11-10T05:36:45.478Z",
                "complete": false, "slots": [{
                    "lens": "general-bug", "part": "whole", "arm": "default",
                    "unitStatus": "unit-failed", "completedWithLoss": true
                }]
            },
            "claims": {
                "unadjudicated": [
                    {"id": "C1", "severity": "high", "title": "A", "path": "src/a.ts"},
                    {"id": "C2", "severity": "low", "title": "B", "path": null}
                ],
                "ungrounded": [],
                "groundingPending": [{"id": "C3", "severity": "low", "title": "C", "path": null}]
            }
        })
    );
}

#[test]
fn refuses_a_redirect_without_following_it() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/v1/reviews/R/passes");
        then.status(302).header("Location", "/elsewhere");
    });
    let error = service(&server).facts("R").unwrap_err();
    assert_eq!(
        error.to_string(),
        "Review service GET /v1/reviews/R/passes failed (302)"
    );
}
