use super::*;
use crate::actions;
use httpmock::prelude::*;

fn prepare(server: &MockServer, reviews: Value) {
    server.mock(|when, then| {
        when.method(GET).path("/api/v1/settings/api");
        then.json_body(json!({"max_response_items":100}));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews");
        then.header("X-Total-Count", "2").json_body(reviews);
    });
}
fn issue_record(server: &MockServer) {
    prepare(server, json!([]));
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/issues/comments/401");
        then.json_body(json!({"id":401,"pull_request_url":"https://forge.test/owner/repo/pulls/7","user":{"login":"reviewer"}}));
    });
}

fn issue(server: &MockServer, reactions: Value) {
    issue_record(server);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.json_body(reactions);
    });
}
fn reply<'a>(server: &'a MockServer, user: &str) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .header("Content-Type", "application/json")
            .json_body(json!({"body":"> Replying to comment #401\n\nNoted"}));
        then.status(201).json_body(
            json!({"id":501,"html_url":"https://forge.test/reply","user":{"login":user}}),
        );
    })
}
fn reaction<'a>(
    server: &'a MockServer,
    method: Method,
    name: &str,
    status: u16,
) -> httpmock::Mock<'a> {
    server.mock(|when, then| {
        when.method(method)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions")
            .json_body(json!({"content":name}));
        then.status(status);
    })
}

#[test]
fn agreement_replies_and_replaces_active_status_without_touching_other_reactions() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}},{"content":"eyes","user":{"login":"maintainer"}},{"content":"heart","user":{"login":"maintainer"}},{"content":"rocket","user":{"login":"other"}}]),
    );
    let posted = reply(&server, "maintainer");
    let agreed = reaction(&server, POST, "+1", 204);
    let removed = reaction(&server, DELETE, "eyes", 204);
    actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )?;
    posted.assert();
    agreed.assert();
    removed.assert();
    Ok(())
}
#[test]
fn dry_run_neither_posts_nor_removes_the_viewers_reaction() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"eyes","user":{"login":"maintainer"}}]),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(500);
    });
    actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Disagree),
        401,
        "Noted",
        true,
    )?;
    writes.assert_calls(0);
    deletes.assert_calls(0);
    Ok(())
}

#[test]
fn ask_rejects_an_agreed_comment_but_reply_succeeds() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"+1","user":{"login":"maintainer"}}]),
    );
    let posted = reply(&server, "maintainer");
    let forge = fixture(&server);
    assert_eq!(
        actions::run(
            &forge,
            actions::Verb::Respond(actions::Response::Ask),
            401,
            "Noted",
            false
        )
        .unwrap_err()
        .to_string(),
        "Error: Item #401 is already \"agreed\". 'start' can reopen a conversation you resolved. To clear your final status, use 'start 401' on the same PR first."
    );
    posted.assert_calls(0);
    actions::run(&forge, actions::Verb::Reply, 401, "Noted", false)?;
    posted.assert();
    Ok(())
}

#[test]
fn another_account_posting_stops_followup_reactions() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let posted = reply(&server, "other");
    let agreed = reaction(&server, POST, "+1", 204);
    let e = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(
        e.to_string(),
        "Error: Forgejo POST repos/owner/repo/issues/7/comments landed as 'other', but fgj auth user names 'maintainer'; make fgj store the token's own login before acting again"
    );
    posted.assert();
    agreed.assert_calls(0);
}
#[test]
fn a_failed_reaction_warns_against_repeating_the_post() {
    let server = MockServer::start();
    issue(&server, Value::Null);
    let posted = reply(&server, "maintainer");
    let rejected = reaction(&server, POST, "confused", 500);
    let e = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Ask),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert!(e.to_string().contains("Warning: Question posted, but status update failed: Forgejo POST repos/owner/repo/issues/comments/401/reactions failed (500)"));
    assert!(e.to_string().contains("Do not repeat ask;"));
    assert!(
        e.to_string()
            .ends_with("Reply URL: https://forge.test/reply")
    );
    posted.assert();
    rejected.assert();
}
#[test]
fn ack_restores_previous_status_even_on_partial_write() -> Result<()> {
    use std::{collections::BTreeSet, sync::Mutex};
    let server = MockServer::start();
    issue_record(&server);
    let reactions = Mutex::new(BTreeSet::from(["eyes".to_owned()]));
    server.mock(|when, then| {
        when.path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.respond_with(move |request| {
            let mut active = reactions.lock().unwrap();
            if request.method_str() == "GET" {
                let body: Vec<_> = active
                    .iter()
                    .map(|name| json!({"content":name,"user":{"login":"maintainer"}}))
                    .collect();
                return ureq::http::Response::new(json!(body).to_string()).into();
            }
            let data: Value = serde_json::from_slice(request.body_ref()).unwrap();
            let content = data["content"].as_str().unwrap();
            let code = match request.method_str() {
                "POST" => {
                    active.insert(content.to_owned());
                    204
                }
                "DELETE" => {
                    active.remove(content);
                    if content == "eyes" && active.contains("rocket") {
                        500
                    } else {
                        204
                    }
                }
                _ => 405,
            };
            ureq::http::Response::builder()
                .status(code)
                .body(String::new())
                .unwrap()
                .into()
        });
    });
    let forge = fixture(&server);
    let e = actions::run(&forge, actions::Verb::Ack, 401, "", false).unwrap_err();
    assert!(
        e.to_string()
            .contains("DELETE repos/owner/repo/issues/comments/401/reactions failed (500)")
    );
    let restored = forge.required_reactions(401)?;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].content, "eyes");
    Ok(())
}
fn reply_to_review_91(server: &MockServer) -> httpmock::Mock<'_> {
    server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .json_body(json!({"body":"> Replying to review #91\n\nFixed"}));
        then.status(201)
            .json_body(json!({"id":501,"html_url":"url"}));
    })
}

#[test]
fn a_native_backing_id_wins_over_a_colliding_draft_id() -> Result<()> {
    let server = MockServer::start();
    prepare(
        &server,
        json!([
            {"id":91,"state":"PENDING","html_url":"pr#issuecomment-92","body":"Different review"},
            {"id":17,"state":"COMMENTED","html_url":"pr#issuecomment-91","body":"Looks good"}
        ]),
    );
    let posted = reply_to_review_91(&server);
    let forge = fixture(&server);
    actions::run(&forge, actions::Verb::Reply, 91, "Fixed", false)?;
    posted.assert();
    Ok(())
}

#[test]
fn a_published_entity_id_cannot_redirect_a_reply_to_its_own_backing_id() -> Result<()> {
    let server = MockServer::start();
    prepare(
        &server,
        json!([
            {"id":91,"state":"COMMENTED","html_url":"pr#issuecomment-92","body":"Different review","user":{"login":"other"}},
            {"id":17,"state":"COMMENTED","html_url":"pr#issuecomment-91","body":"Looks good","user":{"login":"reviewer"}}
        ]),
    );
    let posted = reply_to_review_91(&server);
    actions::run(&fixture(&server), actions::Verb::Reply, 91, "Fixed", false)?;
    posted.assert();
    Ok(())
}
#[test]
fn viewer_reply_id_targets_the_original_finding_on_the_old_side() -> Result<()> {
    let server = MockServer::start();
    prepare(
        &server,
        json!([{"id":10,"state":"COMMENT"},{"id":11,"state":"PENDING"}]),
    );
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202");
        then.status(204);
    });
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(json!([
            {"id":201,"body":"Please fix","path":"src/a","pull_request_review_id":10,"position":0,"original_position":42,"extra_lines_count":2},
            {"id":202,"body":"<!-- gh-feedback:reply-to:201 -->\n\nFirst reply","user":{"login":"maintainer"}}
        ]));
    });
    let posted=server.mock(|when,then|{
        when.method(POST).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments")
        .json_body(json!({"body":"<!-- gh-feedback:reply-to:201 -->\n\nFixed","path":"src/a","old_position":42,"extra_lines_count":2}));
        then.status(201).json_body(json!({"id":501,"html_url":"url"}));
    });
    actions::run(&fixture(&server), actions::Verb::Reply, 202, "Fixed", false)?;
    posted.assert();
    Ok(())
}
fn orphan_inline_reply(server: &MockServer) {
    prepare(server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202");
        then.status(204);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(
            json!([{"id":202,"path":"src/a","position":3,"pull_request_review_id":10,
            "body":"<!-- gh-feedback:reply-to:201 -->\n\nMy reply","user":{"login":"maintainer"}}]),
        );
    });
}

#[test]
fn ack_cannot_mark_an_inline_reply_if_its_finding_disappeared() {
    let server = MockServer::start();
    orphan_inline_reply(&server);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202/reactions");
        then.json_body(json!([]));
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Ack, 202, "", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Error: Inline reply #202 has no tracked finding. Use 'reply' to comment without changing status."
    );
    writes.assert_calls(0);
}

#[test]
fn an_inline_reply_without_a_finding_still_accepts_replies() -> Result<()> {
    let server = MockServer::start();
    orphan_inline_reply(&server);
    let posted=server.mock(|when,then|{
        when.method(POST).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments")
            .json_body(json!({"body":"<!-- gh-feedback:reply-to:202 -->\n\nUpdated","path":"src/a","new_position":3}));
        then.status(201).json_body(json!({"id":501,"html_url":"https://forge.test/#501"}));
    });
    actions::run(
        &fixture(&server),
        actions::Verb::Reply,
        202,
        "Updated",
        false,
    )?;
    posted.assert();
    Ok(())
}

#[test]
fn start_follows_an_attached_inline_reply_to_its_finding() -> Result<()> {
    let server = MockServer::start();
    prepare(&server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/402");
        then.status(204);
    });
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.json_body(json!([
            {"id":401,"body":"Please fix","path":"src/a","position":3,"pull_request_review_id":10},
            {"id":402,"body":"<!-- gh-feedback:reply-to:401 -->\n\nMy reply","user":{"login":"maintainer"}}
        ]));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.json_body(json!([]));
    });
    let marked = reaction(&server, POST, "eyes", 204);
    actions::run(&fixture(&server), actions::Verb::Start, 402, "", false)?;
    marked.assert();
    Ok(())
}

#[test]
fn draft_and_unconfirmed_ids_never_authorize_writes() {
    let server = MockServer::start();
    prepare(
        &server,
        json!([{"id":91,"state":"PENDING","html_url":"pr#issuecomment-201"}]),
    );
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/91");
        then.json_body(json!({"id":91,"issue_url":"https://forge.test/issues/17"}));
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(500);
    });
    let forge = fixture(&server);
    assert_eq!(
        actions::run(&forge, actions::Verb::Reply, 201, "Fixed", false)
            .unwrap_err()
            .to_string(),
        "Error: Could not find item #201 in Forgejo PR #7."
    );
    assert_eq!(
        actions::run(&forge, actions::Verb::Reply, 91, "Fixed", false)
            .unwrap_err()
            .to_string(),
        "Error: Could not find item #91 in Forgejo PR #7."
    );
    writes.assert_calls(0);
}

#[test]
fn starting_a_plain_item_clears_a_stray_dismissal_marker() -> Result<()> {
    let server = MockServer::start();
    issue(
        &server,
        json!([{"content":"hooray","user":{"login":"maintainer"}}]),
    );
    let started = reaction(&server, POST, "eyes", 204);
    let cleared = reaction(&server, DELETE, "hooray", 204);
    actions::run(&fixture(&server), actions::Verb::Start, 401, "", false)?;
    started.assert();
    cleared.assert();
    Ok(())
}

#[test]
fn a_status_update_on_a_pr_reply_names_its_root_without_writing() -> Result<()> {
    let server = MockServer::start();
    prepare(&server, json!([]));
    let attached = json!({"id":401,"pull_request_url":"https://forge.test/owner/repo/pulls/7","user":{"login":"maintainer"},"body":"> Replying to comment #400\n\nThanks"});
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401");
        then.json_body(attached.clone());
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.header("X-Total-Count", "3").json_body(json!([
            {"id":399,"user":{"login":"reviewer"},"body":"Please check"},
            {"id":400,"user":{"login":"maintainer"},"body":"> Replying to comment #399\n\nDone"},
            attached
        ]));
    });
    let writes = server.mock(|when, then| {
        when.method(POST).path_includes("/reactions");
        then.status(204);
    });
    let posted = reply(&server, "maintainer");
    let forge = fixture(&server);
    let error = actions::run(&forge, actions::Verb::Ack, 401, "", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Error: Comment #401 is a reply, not a tracked item. Change the status of #399 instead."
    );
    writes.assert_calls(0);
    actions::run(&forge, actions::Verb::Reply, 401, "Noted", false)?;
    posted.assert();
    Ok(())
}

fn marker_comment(
    server: &MockServer,
    id: u64,
    comment: Value,
    comments: Value,
) -> httpmock::Mock<'_> {
    prepare(server, json!([]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.header(
            "X-Total-Count",
            comments.as_array().unwrap().len().to_string(),
        )
        .json_body(comments);
    });
    let path = format!("/api/v1/repos/owner/repo/issues/comments/{id}");
    server.mock(|when, then| {
        when.method(GET).path(&path);
        then.json_body(comment);
    });
    server.mock(|when, then| {
        when.method(GET).path(format!("{path}/reactions"));
        then.json_body(json!([]));
    });
    server.mock(|when, then| {
        when.method(POST)
            .path(format!("{path}/reactions"))
            .json_body(json!({"content":"rocket"}));
        then.status(204);
    })
}

#[test]
fn an_orphan_marker_keeps_independent_status() -> Result<()> {
    let server = MockServer::start();
    let standalone = json!({"id":401,"user":{"login":"maintainer"},"body":"> Replying to comment #99\n\nMissing","pull_request_url":"https://forge.test/owner/repo/pulls/7"});
    let marked = marker_comment(&server, 401, standalone.clone(), json!([standalone]));
    actions::run(&fixture(&server), actions::Verb::Ack, 401, "", false)?;
    marked.assert();
    Ok(())
}

#[test]
fn another_authors_marker_keeps_independent_status() -> Result<()> {
    let server = MockServer::start();
    let other = json!({"id":402,"user":{"login":"someone"},"body":"> Replying to comment #401\n\nCopied","pull_request_url":"https://forge.test/owner/repo/pulls/7"});
    let marked = marker_comment(
        &server,
        402,
        other.clone(),
        json!([{"id":401,"user":{"login":"maintainer"},"body":"Root"},other]),
    );
    actions::run(&fixture(&server), actions::Verb::Ack, 402, "", false)?;
    marked.assert();
    Ok(())
}

fn disappearing_inline_target(server: &MockServer, reactions: Value) {
    use std::sync::atomic::{AtomicBool, Ordering};
    prepare(server, json!([{"id":10,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401");
        then.status(204);
    });
    let first = AtomicBool::new(true);
    server.mock(|when,then|{
        when.method(GET).path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.respond_with(move |_|{
            let comments=if first.swap(false,Ordering::Relaxed) {
                json!([{"id":401,"path":"src/a","position":3,"pull_request_review_id":10,"resolver":{"login":"maintainer"}}])
            } else {json!([])};
            ureq::http::Response::new(comments.to_string()).into()
        });
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.json_body(reactions);
    });
}

#[test]
fn a_missing_target_on_the_reopen_read_stops_start_before_reactions() {
    let server = MockServer::start();
    disappearing_inline_target(
        &server,
        json!([{"content":"rocket","user":{"login":"maintainer"}}]),
    );
    let deletes = server.mock(|when, then| {
        when.method(DELETE);
        then.status(204);
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(&fixture(&server), actions::Verb::Start, 401, "", false).unwrap_err();
    assert_eq!(
        error.to_string(),
        "Reopen failed: could not find inline comment #401 while checking its resolution"
    );
    writes.assert_calls(0);
    deletes.assert_calls(0);
}

#[test]
fn a_missing_target_after_disagreement_reports_the_completed_writes() {
    let server = MockServer::start();
    disappearing_inline_target(&server, json!([]));
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/10/comments");
        then.status(201).json_body(
            json!({"id":501,"html_url":"https://forge.test/reply","user":{"login":"maintainer"}}),
        );
    });
    let marked = reaction(&server, POST, "-1", 204);
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Disagree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Warning: Reply posted and status set to disagreed, but the conversation state for this outcome is unconfirmed: could not find inline comment #401 while checking its resolution\nDo not repeat disagree. Check the conversation in 'pr-feedback snapshot --repo owner/repo --pr 7'. Reopen it only if you are still the resolver.\nReply URL: https://forge.test/reply"
    );
    posted.assert();
    marked.assert();
}

#[test]
fn a_review_comment_without_a_file_path_uses_a_pr_reply() -> Result<()> {
    let server = MockServer::start();
    prepare(&server, json!([{"id":7,"state":"COMMENT"}]));
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/202");
        then.status(204);
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/pulls/7/reviews/7/comments");
        then.json_body(
            json!([{"id":202,"body":"Please fix","position":5,"pull_request_review_id":7}]),
        );
    });
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .json_body(json!({"body":"> Replying to review comment #202\n\nUpdated"}));
        then.status(201)
            .json_body(json!({"id":501,"html_url":"https://forge.test/#501"}));
    });
    actions::run(
        &fixture(&server),
        actions::Verb::Reply,
        202,
        "Updated",
        false,
    )?;
    posted.assert();
    Ok(())
}

#[test]
fn a_reply_with_an_id_but_no_url_still_completes_the_status_change() -> Result<()> {
    let server = MockServer::start();
    issue(&server, json!([]));
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments")
            .json_body(json!({"body":"> Replying to comment #401\n\nNoted"}));
        then.status(201)
            .json_body(json!({"id":501,"html_url":"","user":{"login":"maintainer"}}));
    });
    let agreed = reaction(&server, POST, "+1", 204);
    actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )?;
    posted.assert();
    agreed.assert();
    Ok(())
}

#[test]
fn a_reply_without_an_id_stops_before_changing_reactions() {
    let server = MockServer::start();
    issue(&server, json!([]));
    let posted = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/7/comments");
        then.status(201)
            .json_body(json!({"html_url":"https://forge.test/#501"}));
    });
    let writes = server.mock(|when, then| {
        when.method(POST)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(204);
    });
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Forgejo POST repos/owner/repo/issues/7/comments: missing JSON reply response; the reply may already exist"
    );
    posted.assert();
    writes.assert_calls(0);
}

#[test]
fn a_missing_reaction_target_stops_agreement_before_posting_a_reply() {
    let server = MockServer::start();
    issue_record(&server);
    server.mock(|when, then| {
        when.method(GET)
            .path("/api/v1/repos/owner/repo/issues/comments/401/reactions");
        then.status(404).body("comment not found");
    });
    let writes = server.mock(|when, then| {
        when.method(POST);
        then.status(204);
    });
    let error = actions::run(
        &fixture(&server),
        actions::Verb::Respond(actions::Response::Agree),
        401,
        "Noted",
        false,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Forgejo GET repos/owner/repo/issues/comments/401/reactions failed (404): comment not found"
    );
    writes.assert_calls(0);
}
