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
            {"id":404,"user":{"id":-2,"login":"forgejo-actions"},"body":crate::service::FINDING_BODY}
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
    let diagnostics = wire["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(
        diagnostics[0],
        "review 12: cannot determine status because html_url has no usable #issuecomment- ID"
    );
    let gap = diagnostics[1].as_str().unwrap();
    assert!(gap.contains("X-Total-Count (6)"), "{gap}");
    assert!(gap.contains("distinct visible reviews (3)"), "{gap}");
    assert!(gap.contains("unpublished drafts"), "{gap}");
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
        forge.issues().unwrap_err().to_string(),
        "GET repos/owner/repo/issues/7/comments: cannot verify the full PR comment list. Received 1 distinct comment IDs, but X-Total-Count was 2."
    );
}

#[test]
fn conflicting_pr_comments_cannot_hide_a_matching_reply() {
    let reply = json!({"id":402,"body":"> Replying to comment #401\n\nNoted","user":{"login":"maintainer"}});
    let changed = json!({"id":402,"body":"Edited","user":{"login":"maintainer"}});
    let server = MockServer::start();
    let reject_conflict = |records| {
        counted(&server, "issues/7/comments", "1", records);
        let error = fixture(&server).issues().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("conflicting copies of PR comment #402"),
            "{error:#}"
        );
    };
    reject_conflict(json!([reply, changed]));
    server.reset();
    reject_conflict(json!([changed, reply]));
}

#[test]
fn sweep_attaches_only_published_replies_by_the_requested_viewer() -> Result<()> {
    let server = MockServer::start();
    standard(&server);
    counted(
        &server,
        "pulls/7/reviews",
        "2",
        json!([
            {"id":10,"state":"COMMENT","html_url":"url#issuecomment-100"},
            {"id":11,"state":"PENDING","body":"Draft","html_url":"url#issuecomment-101"}
        ]),
    );
    counted(&server, "issues/7/comments", "0", json!([]));
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/10/comments",
        json!([
            {"id":201,"position":4,"path":"src/a","pull_request_review_id":10,"body":"First"},
            {"id":202,"position":4,"path":"src/a","pull_request_review_id":10,"body":"<!-- gh-feedback:reply-to:201 -->\n\nFirst reply","user":{"login":"maintainer"}},
            {"id":203,"position":4,"path":"src/a","pull_request_review_id":10,"body":"<!-- gh-feedback:reply-to:201 -->\n\nSecond reply","user":{"login":"reviewer"}}
        ]),
    );
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/11/comments",
        json!([
            {"id":204,"position":4,"path":"src/a","pull_request_review_id":11,"body":"<!-- gh-feedback:reply-to:201 -->\n\nDraft reply","user":{"login":"reviewer"}}
        ]),
    );
    let (comments, diagnostics) = snapshot::sweep(&fixture(&server), "reviewer")?;
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let replies: Vec<_> = comments
        .conversations
        .iter()
        .flat_map(|group| &group.comments)
        .filter_map(|comment| comment.reply_to.map(|parent| (comment.id, parent)))
        .collect();
    assert_eq!(replies, [(203, 201)]);
    Ok(())
}

#[test]
fn every_published_listing_checks_comment_identity_before_resolution() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let server = MockServer::start();
    let forge = fixture(&server);
    let first = AtomicBool::new(true);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.respond_with(move |_| {
            let item = json!({"id":402, "path":"src/a","position":3,"pull_request_review_id":10});
            let mut other = item.clone();
            if !first.swap(false, Ordering::Relaxed) {
                other["position"] = json!(4);
            }
            ureq::http::Response::new(json!([item, other]).to_string()).into()
        });
    });
    let reviews = [Review {
        id: 10,
        ..Review::default()
    }];
    assert_eq!(forge.published(&reviews, "maintainer").unwrap().len(), 1);
    let error = forge.published(&reviews, "maintainer").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conflicting copies of inline comment #402"),
        "{error:#}"
    );
}

#[test]
fn conflicting_review_copies_cannot_hide_a_draft_transition() {
    let server = MockServer::start();
    standard(&server);
    reviews(
        &server,
        "1",
        json!([{"id":11,"state":"PENDING","body":"Draft"}]),
    );
    reviews(&server, "2", json!([]));
    reviews(
        &server,
        "3",
        json!([{"id":11,"state":"COMMENT","body":"Submitted"}]),
    );
    let error = fixture(&server).reviews().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conflicting copies of review #11"),
        "{error:#}"
    );
}

#[test]
fn update_warnings_include_the_context_and_its_cause() {
    let error =
        UpdateError::Failed(anyhow::anyhow!("connection refused").context("reading reactions"));
    assert_eq!(error.to_string(), "reading reactions");
    assert_eq!(
        format!("{error:#}"),
        "reading reactions: connection refused"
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
fn a_trailing_slash_redirect_preserves_post_and_token() -> Result<()> {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(307).header(
            "Location",
            "/api/v1/repos/owner/repo/issues/comments/123/reactions/",
        );
    });
    let target = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions/")
            .header("Authorization", "token fixture")
            .body(r#"{"content":"rocket"}"#);
        then.status(204);
    });
    fixture(&server)
        .react(123, "rocket", true)
        .map_err(super::UpdateError::into_report)?;
    target.assert();
    Ok(())
}

#[test]
fn reaction_removal_is_bound_to_the_selected_item() {
    let server = MockServer::start();
    let expected = server.mock(|when, then| {
        when.method(DELETE)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(307).header(
            "Location",
            "/api/v1/repos/owner/repo/issues/comments/456/reactions",
        );
    });
    let other = server.mock(|when, then| {
        when.path("/api/v1/repos/owner/repo/issues/comments/456/reactions");
        then.status(204);
    });
    let result = fixture(&server).react(123, "rocket", false);
    expected.assert();
    other.assert_calls(0);
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("different resource") && error.contains("Check the resulting reactions"),
        "{error}"
    );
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

fn snapshot_after_losing_open_resolver(state: &str) -> Result<Value> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let server = MockServer::start();
    standard(&server);
    counted(
        &server,
        "pulls/7/reviews",
        "1",
        json!([{"id":10,"state":state}]),
    );
    counted(&server, "issues/7/comments", "0", json!([]));
    get(
        &server,
        "repos/owner/repo/issues/comments/401/reactions",
        json!([]),
    );
    let seen = AtomicBool::new(false);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.respond_with(move |_| {
            let mut record = json!({"id":401,"position":1,"path":"a","pull_request_review_id":10});
            if !seen.swap(true, Ordering::Relaxed) {
                record["resolver"] = Value::Null;
            }
            ureq::http::Response::new(json!([record]).to_string()).into()
        });
    });
    let second = snapshot::snapshot(&fixture(&server), None)?;
    assert!(!second.stable);
    let wire: Value = serde_json::from_str(&display::snapshot(&second, true)?)?;
    assert!(wire.get("summary").is_none());
    Ok(wire)
}

#[test]
fn losing_an_explicit_open_resolver_invalidates_published_snapshots() -> Result<()> {
    let wire = snapshot_after_losing_open_resolver("COMMENT")?;
    assert_eq!(
        wire["conversations"][0]["comments"][0].get("resolver"),
        Some(&Value::Null)
    );
    Ok(())
}

#[test]
fn losing_an_explicit_open_resolver_invalidates_draft_snapshots() -> Result<()> {
    let wire = snapshot_after_losing_open_resolver("PENDING")?;
    assert_eq!(
        wire["unpublishedInlineComments"][0].get("resolver"),
        Some(&Value::Null)
    );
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

#[test]
fn invalid_authors_identify_the_comment_lookup_and_listing_record() {
    let server = MockServer::start();
    let bad = json!({"id":401,"user":[1,"maintainer"]});
    counted(&server, "issues/7/comments", "2", json!([{"id":400},bad]));
    get(&server, "repos/owner/repo/issues/comments/401", bad);
    let forge = fixture(&server);
    let listing = forge.issues().unwrap_err().to_string();
    assert!(
        listing.contains("GET repos/owner/repo/issues/7/comments, record 2:"),
        "{listing}"
    );
    let item = forge.issue(401).unwrap_err().to_string();
    assert!(
        item.contains("GET repos/owner/repo/issues/comments/401:"),
        "{item}"
    );
}
#[test]
fn review_cannot_conclude_there_is_no_summary_from_a_short_issue_list() {
    let server = MockServer::start();
    counted(&server, "issues/7/comments", "1", json!([]));
    let error = crate::service::review(&fixture(&server)).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot verify the full PR comment list"),
        "{error:#}"
    );
}

#[test]
fn reactions_stay_on_the_original_forge() {
    let server = MockServer::start();
    let other = MockServer::start();
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(307).header("Location", other.url("/moved"));
    });
    let target = other.mock(|when, then| {
        when.path("/moved");
        then.status(204);
    });
    let error = fixture(&server).react(123, "rocket", true).unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains("another origin") && text.contains("may already have landed"),
        "{text}"
    );
    target.assert_calls(0);
}

#[test]
fn redirected_reaction_add_identifies_the_rejected_post() {
    let text = redirect_failure(
        true,
        POST,
        307,
        POST,
        403,
        "/api/v1/repos/owner/repo/issues/comments/123/reactions/",
    );
    assert!(
        text.contains("Forgejo POST redirect target failed (403)")
            && !text.contains("may already have landed"),
        "{text}"
    );
}

#[test]
fn unconfirmed_reaction_removal_identifies_the_failed_get() {
    let text = redirect_failure(false, DELETE, 303, GET, 404, "/moved?private=hidden");
    assert!(
        text.contains("Forgejo GET redirect target failed (404)")
            && text.contains("DELETE")
            && text.contains("Check the resulting reactions"),
        "{text}"
    );
}

fn redirect_failure(
    add: bool,
    original: Method,
    redirect: u16,
    follow: Method,
    code: u16,
    location: &str,
) -> String {
    let server = MockServer::start();
    let original = server.mock(|when, then| {
        when.method(original)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(redirect).header("Location", location);
    });
    let attempted = server.mock(|when, then| {
        when.method(follow)
            .path(location.split('?').next().unwrap());
        then.status(code).body("Forbidden /moved?private=hidden");
    });
    let error = fixture(&server).react(123, "rocket", add).unwrap_err();
    original.assert();
    attempted.assert();
    let text = format!("{error:#}");
    assert!(
        text.contains("repos/owner/repo/issues/comments/123/reactions"),
        "{text}"
    );
    assert!(!text.contains("hidden"), "{text}");
    text
}

#[test]
fn an_unusable_location_does_not_claim_a_followup_read_was_sent() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(303).header("Location", "https://[");
    });
    let error = fixture(&server).react(123, "rocket", true).unwrap_err();
    let text = format!("{error:#}");
    assert!(
        text.contains("POST")
            && text.contains("Location")
            && text.contains("may already have landed"),
        "{text}"
    );
    assert!(!text.contains("GET"), "{text}");
}

#[test]
fn a_redirected_read_does_not_confirm_reaction_removal() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(DELETE)
            .path("/api/v1/repos/owner/repo/issues/comments/123/reactions");
        then.status(303).header("Location", "/moved");
    });
    let read = server.mock(|when, then| {
        when.method(GET).path("/moved");
        then.json_body(json!({}));
    });
    let error = fixture(&server).react(123, "rocket", false).unwrap_err();
    read.assert();
    assert!(
        error.to_string().contains("Check the resulting reactions"),
        "{error:#}"
    );
}

#[test]
fn a_slash_redirect_cannot_change_the_query_on_a_write() {
    let server = MockServer::start();
    let path = "/api/v1/repos/owner/repo/issues/comments/123/reactions";
    let first = server.mock(|when, then| {
        when.method(POST).path(path);
        then.status(307)
            .header("Location", format!("{path}/?flag=1"));
    });
    let target = server.mock(|when, then| {
        when.path(format!("{path}/"));
        then.status(204);
    });
    let result = fixture(&server).react(123, "rocket", true);
    first.assert();
    target.assert_calls(0);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("different resource")
    );
}

#[test]
fn a_reply_redirected_to_itself_is_not_repeated() {
    let server = MockServer::start();
    let path = "/api/v1/repos/owner/repo/issues/7/comments";
    let post = server.mock(|when, then| {
        when.method(POST).path(path);
        then.status(307).header("Location", path);
    });
    let result = fixture(&server).post_reply(None, json!({"body":"note"}));
    post.assert();
    let message = result.err().unwrap().to_string();
    assert!(
        message.contains("POST may already have landed"),
        "{message}"
    );
}

#[test]
fn an_unsent_post_has_no_reaction_to_restore() {
    let attempt = Attempt {
        original: Request::Post {
            body: &json!({"content":"eyes"}),
            viewer: "sam",
        },
        path: "comments/1/reactions",
        target: Target::Original,
    };
    let error = attempt.request_error(Evidence::NotSent, anyhow::anyhow!("could not send"));
    assert!(matches!(error, UpdateError::Unchanged(_)));
}

#[test]
fn resolution_transport_failures_keep_the_request_path_and_cause() {
    let forge = fixture_at("unsupported://fixture.invalid/api/v1/".into());
    let error = forge
        .update_resolution(
            Anchor {
                review: 8,
                comment: ActionId::new(7).unwrap(),
            },
            Resolution::Resolve,
        )
        .unwrap_err()
        .into_report();
    assert_eq!(
        error.to_string(),
        "Forgejo resolution request failed for repos/owner/repo/pulls/7/reviews/8/comments/7/resolution"
    );
    assert!(error.downcast_ref::<ureq::Error>().is_some(), "{error:#}");
}

#[test]
fn invalid_resolution_endpoints_are_rejected_before_writing() {
    let result = fixture_at("not a url".into()).update_resolution(TARGET, Resolution::Resolve);
    assert!(matches!(result, Err(UpdateError::Unchanged(_))));
}
const TARGET: Anchor = Anchor {
    review: 8,
    comment: ActionId::new(7).unwrap(),
};
fn rejected_update(status: u16, data: Value, change: Resolution) -> UpdateError {
    let server = MockServer::start();
    let update = server.mock(|when, then| {
        when.path("/api/v1/repos/owner/repo/pulls/7/reviews/8/comments/7/resolution");
        then.status(status).json_body(data);
    });
    let result = fixture(&server).update_resolution(TARGET, change);
    update.assert();
    result.unwrap_err()
}
#[test]
fn denied_reopening_is_not_confirmed() {
    assert!(matches!(
        rejected_update(
            403,
            json!({"message":"not allowed to mark this conversation"}),
            Resolution::Reopen
        ),
        UpdateError::Unchanged(error) if error.to_string().contains("(403)") && error.to_string().contains("not allowed to mark this conversation")
    ))
}
#[test]
fn server_errors_do_not_confirm_resolution() {
    assert!(matches!(
        rejected_update(
            500,
            json!({"message":"no conversation-resolution API"}),
            Resolution::Resolve
        ),
        UpdateError::Failed(_)
    ))
}
#[test]
fn accepted_is_not_confirmation_even_with_a_resolver() {
    assert!(matches!(
        rejected_update(
            202,
            json!({"id":7,"pull_request_review_id":8,"resolver":{"login":"viewer"}}),
            Resolution::Resolve
        ),
        UpdateError::Failed(_)
    ))
}
#[test]
fn resolution_receipt_must_name_the_anchor() {
    assert!(
        Resolution::Resolve
            .verify(
                TARGET,
                br#"{"id":8,"pull_request_review_id":8,"resolver":{"login":"viewer"}}"#
            )
            .is_err()
    )
}

#[test]
fn reopening_receipt_must_name_the_review() {
    assert!(
        Resolution::Reopen
            .verify(
                TARGET,
                br#"{"id":7,"pull_request_review_id":9,"resolver":null}"#
            )
            .is_err()
    )
}

#[test]
fn reopening_requires_an_explicit_null_resolver() {
    assert!(
        Resolution::Reopen
            .verify(TARGET,br#"{"id":7,"pull_request_review_id":8,"resolver":{"$serde_json::private::RawValue":"null"}}"#)
            .is_err()
    );
    assert!(
        Resolution::Reopen
            .verify(TARGET, br#"{"id":7,"pull_request_review_id":8}"#)
            .is_err()
    )
}

#[test]
fn an_author_alone_cannot_confirm_resolution() {
    assert!(
        Resolution::Resolve
            .verify(
                TARGET,
                br#"{"id":7,"pull_request_review_id":8,"user":{"login":"author"},"resolver":null}"#
            )
            .is_err()
    )
}

#[test]
fn contradictory_resolvers_do_not_confirm_a_reopening() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(DELETE)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/8/comments/7/resolution");
        then.body(
            r#"{"id":7,"pull_request_review_id":8,"resolver":{"login":"other"},"resolver":null}"#,
        );
    });
    let result = fixture(&server).update_resolution(TARGET, Resolution::Reopen);
    assert!(
        matches!(result,Err(UpdateError::Failed(error)) if format!("{error:#}").contains("duplicate field"))
    );
}

#[test]
fn a_contradictory_login_does_not_confirm_a_resolution() {
    assert!(
        Resolution::Resolve
            .verify(
                TARGET,
                br#"{"id":7,"pull_request_review_id":8,"resolver":{"login":"","login":"viewer"}}"#
            )
            .is_err()
    );
}

fn assert_zero_identity_error(review: u64, id: u64, expected: &str) {
    let server = MockServer::start();
    get(
        &server,
        &format!("repos/owner/repo/pulls/7/reviews/{review}/comments"),
        json!([{"id":id,"pull_request_review_id":review}]),
    );
    let reviews = [Review {
        id: review,
        ..Review::default()
    }];
    let error = fixture(&server)
        .published(&reviews, "maintainer")
        .unwrap_err();
    assert_eq!(error.to_string(), expected);
}

#[test]
fn a_zero_comment_id_cannot_supply_a_snapshot_identity() {
    assert_zero_identity_error(
        10,
        0,
        "GET repos/owner/repo/pulls/7/reviews/10/comments, record 1: Inline comment ID is zero",
    );
}

#[test]
fn a_zero_review_id_cannot_supply_a_snapshot_identity() {
    assert_zero_identity_error(
        0,
        10,
        "GET repos/owner/repo/pulls/7/reviews/0/comments, record 1: Enclosing review ID is zero",
    );
}

fn assert_bad_inline_record(bad: Value, expected: &str) {
    let server = MockServer::start();
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/9/comments",
        json!([]),
    );
    get(
        &server,
        "repos/owner/repo/pulls/7/reviews/10/comments",
        json!([{"id":400,"pull_request_review_id":10},bad]),
    );
    let reviews = [9, 10].map(|id| Review {
        id,
        ..Review::default()
    });
    let error = fixture(&server)
        .published(&reviews, "maintainer")
        .unwrap_err();
    assert_eq!(error.to_string(), expected);
}

#[test]
fn inline_listings_identify_a_positional_comment_author() {
    assert_bad_inline_record(
        json!({"id":401,"user":[null,"vercel"]}),
        "GET repos/owner/repo/pulls/7/reviews/10/comments, record 2: expected a user object or null",
    );
}

#[test]
fn inline_listings_identify_a_blank_resolver_login() {
    assert_bad_inline_record(
        json!({"id":401,"resolver":{"login":"  "}}),
        "GET repos/owner/repo/pulls/7/reviews/10/comments, record 2: expected a valid resolver login for inline comment #401",
    );
}

#[test]
fn inline_listings_identify_a_newline_in_resolver_login() {
    assert_bad_inline_record(
        json!({"id":401,"resolver":{"login":"a\nb"}}),
        "GET repos/owner/repo/pulls/7/reviews/10/comments, record 2: expected a valid resolver login for inline comment #401",
    );
}

#[test]
fn inline_listings_identify_a_positional_comment_record() {
    assert_bad_inline_record(
        json!([401,null,"body","src/a",3,null,null,null,10,null,{"login":"maintainer"}]),
        "GET repos/owner/repo/pulls/7/reviews/10/comments, record 2: expected a comment object",
    );
}

#[test]
fn inline_listings_identify_a_positional_resolver_record() {
    assert_bad_inline_record(
        json!({"id":401,"pull_request_review_id":10,"path":"src/a","position":3,"resolver":[null,"maintainer"]}),
        "GET repos/owner/repo/pulls/7/reviews/10/comments, record 2: invalid resolver: expected a user object or null",
    );
}

#[test]
fn the_author_of_the_anchor_is_not_the_resolver() -> Result<()> {
    let server = MockServer::start();
    let update=server.mock(|when,then|{
        when.method(POST).path("/api/v1/repos/owner/repo/pulls/7/reviews/8/comments/7/resolution");
        then.json_body(json!({"id":7,"pull_request_review_id":8,"resolver":{"login":"maintainer"},"user":{"login":"author"}}));
    });
    fixture(&server)
        .update_resolution(
            Anchor {
                review: 8,
                comment: ActionId::new(7).unwrap(),
            },
            Resolution::Resolve,
        )
        .map_err(UpdateError::into_report)?;
    update.assert();
    Ok(())
}

#[test]
fn equal_review_text_does_not_hide_a_draft_transition() {
    let server = MockServer::start();
    standard(&server);
    reviews(
        &server,
        "1",
        json!([{"id":11,"state":"PENDING","body":"Feedback"}]),
    );
    reviews(&server, "2", json!([]));
    reviews(
        &server,
        "3",
        json!([{"id":11,"state":"COMMENT","body":"Feedback"}]),
    );
    let error = fixture(&server).reviews().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("conflicting copies of review #11"),
        "{error:#}"
    );
}

#[test]
fn reopening_rejects_positional_receipts() {
    assert!(
        Resolution::Reopen
            .verify(TARGET, br#"[null,7,8,null]"#)
            .is_err()
    );
}

#[test]
fn resolving_rejects_a_login_containing_a_newline() {
    assert!(
        Resolution::Resolve
            .verify(
                TARGET,
                br#"{"id":7,"pull_request_review_id":8,"resolver":{"login":"a\nb"}}"#
            )
            .is_err()
    );
}

#[test]
fn resolving_rejects_positional_resolvers() {
    assert!(
        Resolution::Resolve
            .verify(
                TARGET,
                br#"{"id":7,"pull_request_review_id":8,"resolver":[null,"viewer"]}"#
            )
            .is_err()
    );
}

#[test]
fn a_valid_receipt_does_not_confirm_resolution_after_a_server_error() {
    assert!(matches!(
        rejected_update(
            500,
            json!({"id":7,"pull_request_review_id":8,"resolver":{"login":"viewer"}}),
            Resolution::Resolve
        ),
        UpdateError::Failed(_)
    ));
}

#[test]
fn issue_and_review_listings_reject_positional_users() {
    assert!(
        serde_json::from_value::<Issue>(json!([
            401,
            null,
            "Finding",
            null,
            null,
            null,
            null,
            "https://forge.test/owner/repo/issues/7"
        ]))
        .is_err()
    );
    assert!(
        serde_json::from_value::<Review>(json!([
            11,
            "COMMENT",
            null,
            "Feedback",
            null,
            null,
            "url#issuecomment-401"
        ]))
        .is_err()
    );
    assert!(serde_json::from_value::<Issue>(json!({"id":4,"user":[1,"maintainer"]})).is_err());
    assert!(
        serde_json::from_value::<Review>(json!({"id":4,"state":"COMMENT","user":[1,"maintainer"]}))
            .is_err()
    );
}

#[test]
fn a_resolution_write_does_not_follow_even_a_trailing_slash_redirect() {
    let server = MockServer::start();
    let path = "/api/v1/repos/owner/repo/pulls/7/reviews/8/comments/7/resolution";
    let update = server.mock(|when, then| {
        when.method(POST).path(path);
        then.status(307).header("Location", format!("{path}/"));
    });
    let follow = server.mock(|when, then| {
        when.path(format!("{path}/"));
        then.status(200).json_body(
            json!({"id":7,"pull_request_review_id":8,"resolver":{"login":"maintainer"}}),
        );
    });
    assert!(matches!(
        fixture(&server).update_resolution(TARGET, Resolution::Resolve),
        Err(UpdateError::Failed(_))
    ));
    update.assert();
    follow.assert_calls(0);
}

fn valid_pull_json() -> Value {
    json!({"number":7,"html_url":"https://forge.test/p","state":"open","title":"Change","body":"","user":{"id":1,"login":"author"},"head":{"ref":"topic","sha":"a","repo":{"full_name":"owner/repo"}},"base":{"ref":"main"},"draft":false})
}

fn assert_pull_rejects_positional(pointer: &str, value: Value, expected: &str) {
    let mut malformed = valid_pull_json();
    *malformed.pointer_mut(pointer).unwrap() = value;
    let error = serde_json::from_value::<Pull>(malformed).unwrap_err();
    assert_eq!(error.to_string(), expected);
}

#[test]
fn valid_pull_record_round_trips() {
    let valid = valid_pull_json();
    let pull = serde_json::from_value::<Pull>(valid.clone()).unwrap();
    assert_eq!(serde_json::to_value(pull).unwrap(), valid);
}

#[test]
fn pull_record_rejects_positional_pull_array() {
    assert_pull_rejects_positional(
        "",
        json!([
            7,
            "https://forge.test/p",
            "open",
            "Change",
            "",
            null,
            null,
            null,
            false
        ]),
        "expected a pull request object",
    );
}

#[test]
fn pull_record_rejects_positional_author_array() {
    assert_pull_rejects_positional(
        "/user",
        json!([1, "author"]),
        "expected a pull request author object",
    );
}

#[test]
fn pull_record_rejects_positional_head_array() {
    assert_pull_rejects_positional(
        "/head",
        json!(["topic", "a", null]),
        "expected a pull request head object",
    );
}

#[test]
fn pull_record_rejects_positional_head_repo_array() {
    assert_pull_rejects_positional(
        "/head/repo",
        json!(["owner/repo"]),
        "expected a repository object",
    );
}

#[test]
fn pull_record_rejects_positional_base_array() {
    assert_pull_rejects_positional(
        "/base",
        json!(["main"]),
        "expected a pull request base object",
    );
}
