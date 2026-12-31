use super::*;
use httpmock::prelude::*;
use serde_json::json;

use crate::model::{Issue, User};

const COMMENT: &str = "<!-- review:claim:01M71ZA6QAKR3HA7G41W0553BP -->\r\n**High** Title\r\n\r\nclaim `01M71ZA6QAKR3HA7G41W0553BP` of review `01M71ZA6QAKR3HA7G41W0553BN`\r\n";

#[test]
fn matches_the_identity_line_to_the_leading_marker() {
    assert_eq!(
        parse_inline_finding(Some(-2), "src/a.ts", COMMENT),
        Some(Finding {
            claim_id: "01M71ZA6QAKR3HA7G41W0553BP".into(),
            review_id: "01M71ZA6QAKR3HA7G41W0553BN".into(),
            inline_path: Some("src/a.ts".into()),
        })
    );
}

#[test]
fn rejects_impersonated_or_ambiguous_findings() {
    assert_eq!(parse_inline_finding(Some(5), "src/a.ts", COMMENT), None);
    assert_eq!(parse_inline_finding(None, "src/a.ts", COMMENT), None);
    assert_eq!(parse_inline_finding(Some(-2), "", COMMENT), None);
    let misplaced = format!(" {COMMENT}");
    assert_eq!(parse_inline_finding(Some(-2), "a", &misplaced), None);
    let mismatch = COMMENT.replace("BP -->", "BQ -->");
    assert_eq!(parse_inline_finding(Some(-2), "a", &mismatch), None);
    let embedded = COMMENT.replace("claim `", "see claim `");
    assert_eq!(parse_inline_finding(Some(-2), "a", &embedded), None);
    let malformed = COMMENT.replace("BP", "BI");
    assert_eq!(parse_inline_finding(Some(-2), "a", &malformed), None);
}

#[test]
fn measures_rationales_in_utf16_units_and_rejects_nul() {
    rationale(&"🦀".repeat(8192)).unwrap();
    assert!(rationale(&"a".repeat(16385)).is_err());
    assert!(rationale(&"🦀".repeat(8193)).is_err());
    assert!(rationale("").is_err());
    assert!(rationale("a\0b").is_err());
}

pub(super) fn dismissal_fixture<'a, 'server>(
    server: &'server MockServer,
    finding: &'a Finding,
    kind: Kind,
    message: &'a str,
    returned_claim_id: &str,
) -> (Pending<'a>, httpmock::Mock<'server>) {
    let write = server.mock(|when, then| {
        when.method(POST)
            .path(format!("/v1/claims/{}/dispositions", finding.claim_id));
        then.status(201).json_body(json!({
            "disposition": {
                "id": "D1",
                "claim_id": returned_claim_id,
                "kind": kind,
                "rationale": message
            }
        }));
    });
    let pending = Pending {
        service: service(server),
        finding,
        current: None,
        kind,
        message,
        pr: 7,
    };
    (pending, write)
}

pub(super) fn finding() -> Finding {
    Finding {
        review_id: "R".into(),
        claim_id: "C1".into(),
        inline_path: Some("src/a.ts".into()),
    }
}

pub(super) fn service(server: &MockServer) -> Service {
    Service::new(
        "forge.test",
        "owner/repo",
        server.base_url(),
        "fixture-capability".into(),
    )
}

#[test]
fn a_mismatched_claim_cannot_confirm_the_write() {
    let server = MockServer::start();
    let subject = finding();
    let (pending, write) = dismissal_fixture(&server, &subject, Kind::Dismissed, "Why", "other");
    let failure = pending
        .record(ReplyRef::new(501, None).unwrap())
        .err()
        .unwrap();
    write.assert_calls(1);
    let Failure::UnverifiedWrite { reply, error } = failure else {
        panic!("a different claim cannot confirm this write")
    };
    assert_eq!(reply.id(), 501);
    assert_eq!(
        error.to_string(),
        "Review service returned a different disposition than the one sent; the requested disposition is unconfirmed."
    );
}

#[test]
fn a_failed_confirmation_read_keeps_the_recorded_receipt() {
    let server = MockServer::start();
    let subject = finding();
    let (pending, write) =
        dismissal_fixture(&server, &subject, Kind::Dismissed, "Why", &subject.claim_id);
    let read = server.mock(|when, then| {
        when.method(GET)
            .path(format!("/v1/reviews/{}/claims", subject.review_id));
        then.status(503);
    });
    let failure = pending
        .record(ReplyRef::new(501, None).unwrap())
        .err()
        .unwrap();
    write.assert_calls(1);
    read.assert_calls(1);
    let Failure::Recorded { receipt, error } = failure else {
        panic!("expected recorded disposition")
    };
    assert!(format!("{error:#}").contains("failed (503)"));
    assert_eq!(receipt.id(), "D1");
    assert_eq!(receipt.reply().unwrap().id(), 501);
}

#[test]
fn review_without_a_summary_reports_null_facts() -> Result<()> {
    let human_comment = Issue {
        id: 5,
        user: User {
            id: Some(2),
            login: Some("human".into()),
        },
        body: "Looks fine".into(),
        ..Issue::default()
    };
    assert_eq!(
        review_document("forge.test", "owner/repo", 7, &[human_comment], |_| {
            unreachable!("no summary means no facts request")
        })?,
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
    let skipped_summary = Issue {
        id: 6,
        user: User {
            id: Some(-2),
            login: Some("actions".into()),
        },
        body: "<!-- review:summary -->\nSkipped: fork PR".into(),
        ..Issue::default()
    };
    assert_eq!(
        review_document("forge.test", "owner/repo", 7, &[skipped_summary], |_| {
            unreachable!("a skipped review has no facts to fetch")
        })?,
        json!({
            "schema": "pr-feedback.review", "version": 1,
            "host": "forge.test", "slug": "owner/repo", "pr": 7,
            "summary": {"commentId": 6, "updatedAt": null, "stamp": null}, "review": null
        })
    );
    Ok(())
}

#[test]
fn refuses_a_redirect_without_following_it() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/v1/reviews/R/passes");
        then.status(302).header("Location", "/elsewhere");
    });
    let destination = server.mock(|when, then| {
        when.path("/elsewhere");
        then.status(200);
    });
    let error = service(&server).facts("R").unwrap_err();
    assert_eq!(
        error.to_string(),
        "Review service GET /v1/reviews/R/passes failed (302)"
    );
    destination.assert_calls(0);
}

pub(crate) const REVIEW_ID: &str = "01M71ZA6QAKR3HA7G41W0553BN";
pub(crate) const CLAIM_ID: &str = "01M71ZA6QAKR3HA7G41W0553BP";

pub(crate) fn finding_body(claim: &str) -> String {
    format!("<!-- review:claim:{claim} -->\nclaim `{claim}` of review `{REVIEW_ID}`")
}

pub(crate) fn recorded(
    server: &MockServer,
    forge: &Forge,
    finding: &Finding,
    kind: Kind,
    message: &str,
) -> Service {
    let review = format!("/v1/reviews/{}", finding.review_id);
    server.mock(|when, then| {
        when.method(GET).path(&review);
        then.json_body(json!({"review":{"repo":{"forge_host":forge.host,"slug":forge.slug}}}));
    });
    server.mock(|when, then| {
        when.method(GET).path(format!("{review}/claims"));
        then.json_body(json!({
            "items": [{
                "id":finding.claim_id, "anchor":{"path":finding.inline_path},
                "disposition":{"current":{
                    "id":"D1", "kind":kind, "rationale":message,
                    "created_at":"2026-11-10T11:00:00Z"
                }}
            }],
            "next_after":null
        }));
    });
    Service::new(
        &forge.host,
        &forge.slug,
        server.base_url(),
        "fixture-capability".into(),
    )
}

#[test]
fn quotes_and_escapes_disposition_ids_on_one_line() {
    assert_eq!(
        DisplayDispositionId("a\"b\\c\nd").to_string(),
        r#""a\"b\\c\nd""#
    );
}
