use super::*;
use crate::{display, snapshot};
use httpmock::prelude::*;

fn pull(number: u64, repo: Option<&str>, branch: &str, state: &str) -> Pull {
    serde_json::from_value(json!({"number":number,"state":state,"html_url":"https://forge.test/p","title":"Change","head":{"ref":branch,"sha":"a","repo":repo.map(|full_name|json!({"full_name":full_name}))}})).unwrap()
}

#[test]
fn branch_selection_prefers_origin_then_requires_a_unique_branch() {
    let pulls = [
        pull(1, Some("fork/repo"), "topic", "open"),
        pull(2, Some("OWNER/Repo"), "topic", "open"),
        pull(3, None, "else", "open"),
        pull(4, None, "topic", "closed"),
    ];
    assert_eq!(select(&pulls, "topic", "owner/repo").unwrap(), 2);
    assert_eq!(select(&pulls, "else", "owner/repo").unwrap(), 3);
    assert_eq!(
        select(&pulls, "topic", "third/repo")
            .unwrap_err()
            .to_string(),
        "Error: 2 open pull requests have branch 'topic' as their head in third/repo (#1, #2). Pass --pr <number> to select one."
    );
    assert_eq!(
        select(&pulls, "absent", "owner/repo")
            .unwrap_err()
            .to_string(),
        "Error: No open pull request has branch 'absent' as its head in owner/repo. Pass --pr <number> to select one."
    );
}

#[test]
fn canonical_host_strips_paths_and_credentials() {
    assert_eq!(
        host(" https://test.example:8123/api/v1 ").unwrap(),
        "test.example:8123"
    );
    assert_eq!(host("test.example:8123").unwrap(), "test.example:8123");
    assert_eq!(
        host("https://unused@test.example:443/").unwrap(),
        "test.example"
    );
    assert_eq!(host("").unwrap(), "code.j4k.dev");
    assert!(host("not a hostname").is_err());
}
fn get(server: &MockServer, path: &str, data: Value) {
    server.mock(|when, then| {
        when.method(GET)
            .path(format!("/api/v1/{path}"))
            .header("Authorization", "token fixture");
        then.json_body(data);
    });
}
fn counted(server: &MockServer, path: &str, total: &str, data: Value) {
    server.mock(|when, then| {
        when.method(GET)
            .path(format!("/api/v1/repos/owner/repo/{path}"));
        then.header("X-Total-Count", total).json_body(data);
    });
}
fn standard(server: &MockServer) {
    get(server, "settings/api", json!({"max_response_items":2}));
    get(
        server,
        "repos/owner/repo/pulls/7",
        json!({"number":7,"state":"open","html_url":"link","title":"Title","head":null,"ignored":true}),
    );
}
fn reviews(server: &MockServer, page: &str, body: Value) {
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews")
            .query_param("limit", "2")
            .query_param("page", page);
        then.header("X-Total-Count", "6").json_body(body);
    });
}

#[test]
fn complete_passes_cross_empty_review_pages_and_keep_drafts_unactionable() -> Result<()> {
    let server = MockServer::start();
    standard(&server);
    reviews(&server, "1", json!([]));
    reviews(
        &server,
        "2",
        json!([{"id":11,"state":"PENDING","body":"Draft","html_url":"url#issuecomment-99"}]),
    );
    reviews(
        &server,
        "3",
        json!([{"id":10,"state":"COMMENT","body":"Feedback","html_url":"url#issuecomment-100"},{"id":12,"state":"COMMENT","body":"Missing anchor"}]),
    );
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/10/comments",
        json!([
            {"id":201,"position":4,"path":"src/a","pull_request_review_id":10,"body":"First"},
            {"id":202,"position":4,"path":"src/a","pull_request_review_id":10,"body":"Second"},
            {"id":203,"position":4,"path":"src/a","pull_request_review_id":10,"body":"<!-- gh-feedback:reply-to:201 -->\r\n\r\nFixed first","user":{"login":"maintainer"}}
        ]),
    );
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/11/comments",
        json!([{"id":301,"body":"Draft inline"}]),
    );
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/12/comments",
        Value::Null,
    );
    counted(
        &server,
        "issues/7/comments",
        "4",
        json!([
            {"id":401,"body":"Issue finding"},
            {"id":402,"body":"> Replying to comment #401\n\nWhich case?","user":{"login":"maintainer"}},
            {"id":403,"body":"> Replying to review comment #301\n\nStill a draft","user":{"login":"maintainer"}},
            {"id":404,"user":{"id":-2,"login":"forgejo-actions"},"body":"<!-- review:claim:01M71ZA6QAKR3HA7G41W0553BP -->\nclaim `01M71ZA6QAKR3HA7G41W0553BP` of review `01M71ZA6QAKR3HA7G41W0553BN`"}
        ]),
    );
    let reactions = server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/100/reactions");
        then.json_body(json!([{"content":"+1","user":{"login":"maintainer"}}]));
    });
    get(
        &server,
        "repos/owner/repo/issues/comments/201/reactions",
        Value::Null,
    );
    get(
        &server,
        "repos/owner/repo/issues/comments/202/reactions",
        json!([{"content":"rocket","user":{"login":"maintainer"}}]),
    );
    get(
        &server,
        "repos/owner/repo/issues/comments/401/reactions",
        json!([
            {"content":"new","user":{"login":"maintainer"}},{"content":"-1","user":{"login":"maintainer"}},
            {"content":"rocket","user":{"login":"reviewer"}},{"content":"+1","user":{"login":"maintainer"}},{"content":"+1","user":{"login":"maintainer"}}
        ]),
    );
    get(
        &server,
        "repos/owner/repo/issues/comments/403/reactions",
        json!([]),
    );
    get(
        &server,
        "repos/owner/repo/issues/comments/404/reactions",
        json!([{"content":"hooray","user":{"login":"maintainer"}}]),
    );
    let snapshot = snapshot::snapshot(&fixture(&server), None)?;
    let wire: Value = serde_json::from_str(&display::snapshot(&snapshot, false)?)?;
    assert!(wire.get("summary").is_none());
    assert_eq!(wire["schema"], "pr-feedback.snapshot");
    assert_eq!(wire["version"], 1);
    assert_eq!(wire["viewer"], "maintainer");
    assert_eq!(wire["stable"], true);
    assert_eq!(
        wire["pull"],
        json!({"number":7,"state":"open","html_url":"link","title":"Title","body":"","head":null})
    );
    assert_eq!(wire["reviews"]["countGap"], 3);
    assert_eq!(wire["reviews"]["records"][0]["backingCommentId"], 100);
    assert_eq!(wire["reviews"]["records"][0]["status"], "agreed");
    assert_eq!(wire["reviews"]["records"][1]["unpublished"], true);
    assert_eq!(
        wire["reviews"]["records"][1]["backingCommentId"],
        Value::Null
    );
    assert_eq!(wire["reviews"]["records"][2]["status"], Value::Null);
    assert_eq!(wire["unpublishedInlineComments"][0]["id"], 301);
    assert_eq!(wire["unpublishedInlineComments"][0]["status"], Value::Null);
    assert_eq!(
        wire["issueComments"]["records"][0]["viewerReactions"],
        json!(["+1", "+1", "-1", "new"])
    );
    assert_eq!(
        wire["issueComments"]["records"][0]["conflictingFinalReactions"],
        true
    );
    assert_eq!(wire["issueComments"]["records"][1]["replyTo"], 401);
    assert_eq!(wire["issueComments"]["records"][2]["kind"], "finding");
    assert_eq!(wire["issueComments"]["records"][3]["status"], "dismissed");
    assert_eq!(wire["conversations"][0]["comments"][2]["replyTo"], 201);
    assert_eq!(
        wire["diagnostics"],
        json!([
            "review 12: html_url carries no #issuecomment anchor, so its status is underivable",
            "reviews: X-Total-Count 6 vs 3 distinct visible — a gap of 3 may reflect other users' unpublished drafts"
        ])
    );
    let summary: Value = serde_json::from_str(&display::summary(&snapshot, false, true, false)?)?;
    let mut combined: Value = serde_json::from_str(&display::snapshot(&snapshot, true)?)?;
    assert_eq!(
        combined.as_object_mut().unwrap().remove("summary"),
        Some(summary.clone())
    );
    assert_eq!(combined, wire);
    reactions.assert_calls(2);
    assert_eq!(summary["items"][2]["responses"][0]["body"], "Fixed first");
    assert_eq!(summary["items"][3]["responses"], json!([]));
    assert_eq!(summary["items"][4]["responses"][0]["body"], "Which case?");
    Ok(())
}
#[test]
fn wrong_or_incomplete_listings_never_become_empty_snapshots() {
    let server = MockServer::start();
    let forge = fixture(&server);
    counted(
        &server,
        "issues/7/comments",
        "2",
        json!([{"id":1},{"id":1}]),
    );

    get(&server, "settings/api", json!({"max_response_items":0}));
    assert_eq!(
        forge.limit().unwrap_err().to_string(),
        "GET settings/api: invalid max_response_items"
    );

    assert_eq!(
        forge.counted_issues().unwrap_err().to_string(),
        "GET repos/owner/repo/issues/7/comments: 1 distinct comment ids vs X-Total-Count 2 — completeness unproven"
    );
}

#[test]
fn rejects_a_non_array_review_list() {
    let server = MockServer::start();
    get(&server, "settings/api", json!({"max_response_items":2}));
    counted(&server, "pulls/7/reviews", "3", json!({"items":[]}));
    assert_eq!(
        fixture(&server).reviews().unwrap_err().to_string(),
        "Forgejo repos/owner/repo/pulls/7/reviews: expected a JSON array"
    );
}

#[test]
fn count_must_be_an_unsigned_safe_decimal() {
    let count = |total: Option<&str>| {
        Response {
            data: Value::Null,
            total: total.map(str::to_owned),
        }
        .count("reviews")
    };
    assert_eq!(count(Some("007")).unwrap(), 7);
    assert!(count(Some("9007199254740992")).is_err());
    assert!(count(Some("1.5")).is_err());
    assert!(count(Some("-1")).is_err());
    assert!(count(Some("+1")).is_err());
    assert!(count(Some("")).is_err());
    assert!(count(None).is_err());
}

#[test]
fn same_origin_redirect_preserves_post_and_token() -> Result<()> {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(307).header("Location", "/moved");
    });
    let target = server.mock(|when, then| {
        when.method(POST)
            .path("/moved")
            .header("Authorization", "token fixture")
            .body(r#"{"content":"rocket"}"#);
        then.status(204);
    });
    fixture(&server).react(123, "rocket", true)?;
    target.assert();
    Ok(())
}

#[test]
fn redirected_reads_never_forward_credentials_to_a_different_origin() -> Result<()> {
    let server = MockServer::start();
    let other = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/api/v1/settings/api");
        then.status(302).header("Location", other.url("/settings"));
    });
    other.mock(|when, then| {
        when.method(GET)
            .path("/settings")
            .header_missing("Authorization");
        then.json_body(json!({"max_response_items":50}));
    });
    assert_eq!(fixture(&server).limit()?, 50);
    Ok(())
}

#[test]
fn reaction_drift_returns_the_second_pass_without_certifying_it() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let server = MockServer::start();
    standard(&server);
    counted(&server, "pulls/7/reviews", "0", json!([]));
    counted(
        &server,
        "issues/7/comments",
        "1",
        json!([{"id":401,"body":"An issue"}]),
    );
    let seen = AtomicUsize::new(0);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.respond_with(move |_| {
            let content = match seen.fetch_add(1, Ordering::Relaxed) {
                0 => "eyes",
                1 => "rocket",
                _ => "+1",
            };
            ureq::http::Response::new(
                json!([{"content":content,"user":{"login":"maintainer"}}]).to_string(),
            )
            .into()
        });
    });
    let second = snapshot::snapshot(&fixture(&server), None)?;
    assert!(!second.stable);
    let wire = serde_json::to_value(second)?;
    assert_eq!(
        wire["issueComments"]["records"][0]["viewerReactions"],
        json!(["rocket"])
    );
    Ok(())
}
