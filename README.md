# pr-feedback

Source: https://code.j4k.dev/j4k-oss/pr-feedback. Open issues and pull requests on the Forge.

`pr-feedback` shows which review feedback on a Forgejo pull request still needs attention and lets you reply to, resolve or reject each item. It reads the current branch's pull request unless you name another with `--pr`, and talks to `code.j4k.dev` through `fgj` and REST.

## Installation

Download the [release](https://code.j4k.dev/j4k-oss/pr-feedback/releases) for Apple Silicon macOS 15 or later or GNU Linux (x86-64 or ARM64). The executable runs without Node.js.

To verify a Linux archive, save it beside the release's `sha256sums.txt`, run `sha256sum --check --ignore-missing sha256sums.txt` there and check that your archive is marked `OK`. For version 7.1.0 or earlier, that command reports `no file was verified`. Compare the hash that `sha256sum <archive>` prints with the one on the archive's line in `sha256sums.txt` instead.

Extract `pr-feedback` into a directory on your `PATH`.

On Apple Silicon Macs you can also use Homebrew. Uninstall any global npm or pnpm copy first so the shell finds the right executable.

```sh
brew tap j4k-oss/tools https://code.j4k.dev/j4k-oss/homebrew-tools.git
brew trust --formula j4k-oss/tools/pr-feedback
brew install j4k-oss/tools/pr-feedback
```

To build from source, install Rust 1.90.0 or later and run `cargo install --locked --path .` in the checkout.

### npm and pnpm

`@j4k-oss/pr-feedback` on the `code.j4k.dev` registry packages the same executables with a POSIX `sh` launcher. The registry allows anonymous reads.

Without a scope mapping, `npm` looks for `@j4k-oss` packages on npmjs.org and fails with a 404. The commands below pass the registry inline, so a one-time `npx` run or a global install needs no configuration change.

To run `npm update -g` or `npm outdated -g` on the global install, add this line to `~/.npmrc`. Those commands read the registry from your configuration, so without it they look the scoped name up on npmjs.org:

```ini
@j4k-oss:registry=https://code.j4k.dev/api/packages/j4k-oss/npm/
```

To install the command globally:

```bash
npm install -g --@j4k-oss:registry=https://code.j4k.dev/api/packages/j4k-oss/npm/ @j4k-oss/pr-feedback
```

To run it once without installing:

```bash
npx --yes --@j4k-oss:registry=https://code.j4k.dev/api/packages/j4k-oss/npm/ --package=@j4k-oss/pr-feedback@latest -- pr-feedback --help
```

To use it as a pnpm project dependency, map the scope to its registry and exempt it from `minimumReleaseAge` in `pnpm-workspace.yaml`, then add the package:

```yaml
registries:
  "@j4k-oss": https://code.j4k.dev/api/packages/j4k-oss/npm/
minimumReleaseAgeExclude:
  - "@j4k-oss/*"
```

```bash
pnpm add -D @j4k-oss/pr-feedback
```

All of these provide the same `pr-feedback` command.

## Prerequisites

- The Forgejo and review service HTTPS endpoints must use certificates trusted by the bundled public CA roots.
- For checkout detection: [`repoq`](https://code.j4k.dev/j4k-oss/repoq) on `PATH`, Git with `user.name` and `user.email` configured, and an `origin` remote. Pass both `--repo` and `--pr` to skip checkout detection.
- The j4k `fgj` build v0.6.1-j4k.4 or newer, logged in to the API host. `pr-feedback` takes the API token from `fgj auth token` and the viewer's login from `fgj auth user`, so a token limited to repository and issue scopes is enough. A reply or reaction that Forgejo reports as written by a different account fails, naming both logins.

### Custom Paths

To use a specific binary (or one not in `PATH`), set:

```bash
export PR_FEEDBACK_GIT_PATH=/path/to/git
export PR_FEEDBACK_FGJ_PATH=/path/to/fgj
export PR_FEEDBACK_REPOQ_PATH=/path/to/repoq
```

`PR_FEEDBACK_GIT_PATH` selects the Git executable for both `pr-feedback` and its call to `repoq forge --json`.

### API Host

`PR_FEEDBACK_FORGEJO_API_HOST` sets the API host for requests and `fgj` login lookup. The default is `code.j4k.dev`.

When you omit `--repo`, `repoq forge --json` must still detect the origin as the [Forge](https://code.j4k.dev/j4k-oss/pr-feedback/src/branch/main/CONTEXT.md#language). With `--repo` and `--pr`, `pr-feedback` skips origin detection and uses the configured host directly.

## Usage

Every command acts on one pull request. `--pr <number>` selects it and defaults to the open
PR whose head is the current branch. `--repo <owner/repo>` selects the repository and defaults
to `origin`. `--repo` requires `--pr`, because a branch's PR is looked up only in origin's
repository. With both given, no Git, `repoq`, or checkout is needed.

Run these examples independently. Choose one action for your item.

```bash
# Read another PR without a checkout
pr-feedback summary --repo owner/repo --pr 12 --json

# Act on another PR of the origin repository
pr-feedback ack 123456 --pr 12

# Get PR feedback with status
pr-feedback summary

# Get TSV output for scripting
pr-feedback summary --porcelain

# Get full content of a specific item
pr-feedback detail 123456

# Mark item as work-in-progress
pr-feedback start 123456

# Mark as agreed/fixed
pr-feedback agree 123456 -m 'Fixed in commit abc123'

# Same, but read the message from stdin; stdin is read only for -f - or --interactive
printf '%s\n' 'Fixed in commit abc123' | pr-feedback agree 123456 -f -

# Heredoc for messages with special characters (backticks, $, {})
pr-feedback agree 123456 -f - <<'EOF'
In destructuring, `const { foo: foo } = obj` is equivalent to `const { foo } = obj`.
Updated transform and added test coverage.
EOF

# Mark as disagreed/won't fix
pr-feedback disagree 123456 -m 'Intentional, see docs'

# Reject a review-service finding until it is reopened (see "Dismissing and reopening review-service findings")
pr-feedback dismiss 123456 -m 'Not a defect: the caller validates the input first'

# Reconsider a dismissal
pr-feedback reopen 123456 -m 'The validation was removed in abc123'

# Request clarification
pr-feedback ask 123456 -m 'Could you clarify the expected behavior?'

# Acknowledge noise
pr-feedback ack 123456

# Reply without changing status (no reaction or resolution change); prints the reply URL when available
pr-feedback reply 123456 -m 'Tracked in https://code.j4k.dev/owner/repo/pulls/12'

# Preview any action without executing
pr-feedback agree 123456 -m 'Fixed' --dry-run --verbose
```

## Commands

### Read-only commands

| Command                                    | Description                                                                                                                                                                                                                          |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `summary`                                  | Get PR feedback with semantic status                                                                                                                                                                                                 |
| [`snapshot`](#complete-feedback-snapshots) | Read a complete, versioned feedback snapshot                                                                                                                                                                                         |
| [`review`](#review-service-facts)          | Read the review service's facts for the PR's automated review                                                                                                                                                                        |
| [`detail <id>`](#detail-output)            | Fetch an item's full untruncated content and the PR comment replies attached to it                                                                                                                                                   |

If a read-only command, `--version` or `--help` cannot
write its result to stdout, the command exits with status 141 for a broken
pipe or 1 for other output errors.

### Actions

If you agreed, disagreed or acknowledged the item, run `start` before using
`ack`, `agree`, `disagree` or `ask` on it. If you dismissed the item, use
`reopen` instead of `start`. Either can reopen a conversation you resolved.

Setting a status reaction removes your other status reactions on that item and leaves unrelated reactions alone. Even on an ordinary PR comment, where 🎉 sets no status, `start` replaces your 🎉 with 👀.

| Command                                    | Description                                                                                                                                                                                                                          |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `start <id>`                               | Mark as work-in-progress (reopens the conversation if you resolved it, then adds 👀 `eyes`)                                                                                                                                               |
| `agree <id> -m "..."`                      | Fixed (reply + 👍 `+1`; tries to resolve its inline conversation, if any, when [ready](#conversation-resolution))                                                                                                                          |
| `disagree <id> -m "..."`                   | Won't fix (reply + 👎 `-1`; leaves its inline conversation, if any, for the reviewer to resolve, reopening it only if you resolved it)                                                                                           |
| `dismiss <id> -m "..."`                    | Reject a [review-service finding](#dismissing-and-reopening-review-service-findings) until reopened (reply + 🎉 `hooray`; tries to resolve its inline conversation, if any, when [ready](#conversation-resolution))                                                       |
| `reopen <id> -m "..."`                     | Reconsider a [dismissal](#dismissing-and-reopening-review-service-findings) (reply; records the reopening with the review service, then works like `start`)                                                                                                                               |
| `ask <id> -m "..."`                        | Need clarification (reply + 😕 `confused`; conversation resolution unchanged)                                                                                                                                                             |
| `ack <id>`                                 | Acknowledge noise (🚀 `rocket`; tries to resolve its inline conversation, if any, when [ready](#conversation-resolution))                                                                                                                         |
| `reply <id> -m "..."`                      | Reply only (status, reactions and conversation unchanged)                                                                                                                                                                            |

After all requested changes succeed, a command that posted or reused a reply
prints the reply URL to stdout.
If that write fails, the command still succeeds. Check stderr for a warning
with the URL. If Forgejo provides a comment ID but no URL, the command
reports the ID on stderr instead. Don't repost a reply just because
its confirmation is missing after a successful command.

### Conversation resolution

A finding is settled for you when your status on it is `agreed`, `acknowledged` or `dismissed`. If you disagree, the reviewer decides when to resolve the conversation.

Plain PR comments (Forgejo issue comments) have no conversation to resolve.
Their status depends on reactions.

Each finding in an inline conversation has its own reactions. Acting on a
finding from `vercel` never resolves the conversation. For any other finding,
the CLI tries to resolve the conversation once all findings except those from
`vercel` are settled. If Forgejo provides too little information
to group the findings, the CLI skips resolution and tells you on stderr.

If you appear to be the resolver but the CLI cannot verify the grouping
on its first check, `start`, `disagree` and `reopen` stop before changing
reactions. Neither `disagree` nor `reopen` posts a reply, and `reopen`
records no decision. Before retrying,
[check who resolved the conversation](#checking-who-resolved-a-conversation).

`start` and `reopen` check the inline conversation again just before
applying the status change. They reopen it only if you’re still the
resolver on that read and preserve another user’s resolution. If Forgejo
first identifies you as the resolver and then omits the resolver field,
the CLI stops. An explicit null means the conversation is now open.
If your status reactions changed during the check, the CLI stops before
reopening or changing reactions. By this second check, `reopen` has already
recorded a review-service decision or found a matching one. A reply may
already exist. Check the finding, decision and reactions before retrying.

Avoid simultaneous actions on the same finding: the server can still change
between the last read and the write.

The CLI checks the resolver and sends the update to the same comment: the
earliest in the conversation, with the lowest ID breaking ties. For
conversations with more than one comment, the resolution check fails if
any comment, including a reply, lacks a valid creation timestamp. The
command also fails if the target disappears, the CLI cannot read a sibling’s
reactions or Forgejo does not confirm the requested state on that comment. A 404 alone
cannot tell you whether the comment is missing or the server lacks support
for conversation resolution.

When upgrading from version 7, check that your server supports conversation
resolution and includes `resolver` in review comment listings before automating
inline actions. Older versions could report a
successful skip on a 404. Version 8 exits unsuccessfully instead. A reply or
reaction may already be visible. Follow the [recovery steps](#recovering-a-failed-action)
before making another change.

The CLI reopens a conversation only if you resolved it. Reopening leaves
sibling reactions unchanged. In a stable
[`snapshot`](#complete-feedback-snapshots), find the conversation in
`conversations`. First verify which comments belong together and which
one came first. If you can’t establish that from Forgejo, treat ownership
as unknown. Two identical snapshots can select the same wrong anchor
when a timestamp is missing. Once you verify the anchor, `resolver.login`
names the account that resolved the conversation. A null `resolver` means
the conversation is open only if the server reliably includes the field.
The snapshot also shows null if the server omits it.

If someone else resolved the conversation, `start` leaves it resolved and
updates your reactions.

### Recovering a failed action

If `reopen` or `disagree` stops before posting because the CLI cannot
verify who resolved the conversation or how the comments group together,
follow the [ownership checks](#checking-who-resolved-a-conversation).
If `dismiss` or `reopen` gave a warning, including on an earlier attempt,
follow the [disposition recovery steps](#recovering-a-disposition).

If `start` fails to reopen a conversation, it stops before changing reactions.
Follow the [ownership checks](#checking-who-resolved-a-conversation).

If `ack` fails after a reaction might have changed, it tries to restore your
previous reactions. It skips restoration if the first reaction write was never
sent or if Forgejo returned a 4xx response to that first write. A 4xx response
to a later reaction removal still triggers a restoration attempt.

If Forgejo names an unexpected account, `ack` skips restoration or stops
restoring if it has started. Inspect which reactions landed. Compare the token
account with the login stored by `fgj` and correct the login only if they differ.

Before retrying any failed `ack`, check your reactions from the intended account in a stable
[`snapshot`](#complete-feedback-snapshots) (exit 0). For an inline finding,
also follow the [resolution checks](#checking-an-unconfirmed-resolution).

If `agree`, `disagree` or `ask` posted a reply but the status update failed,
**do not repeat the command**. Inspect the item and follow the warning to
finish only the missing steps from the intended account.

If `agree` or `disagree` recorded the final reaction but failed to update the
conversation, **do not repeat the command**.
Use a stable `snapshot` (exit 0) instead. In Forgejo, verify that the target
is still the original finding, not a reply or a different review claim.
Check that your current status on that finding matches your posted reply.
If either check is inconclusive or fails, stop.

[Check conversation grouping and state](#checking-conversation-grouping-and-state) before retrying.
Use the snapshot’s `host`, `slug`, `pr` and `anchorId` in the commands below.

- After `agree`, if the conversation is open and meets the
  [conditions for resolution](#conversation-resolution), retry only
  `"${PR_FEEDBACK_FGJ_PATH:-fgj}" --hostname <host> pr review resolve <pr> <anchorId> -R <slug>`.
- After `disagree`, if `resolver.login` still names you, retry only
  `"${PR_FEEDBACK_FGJ_PATH:-fgj}" --hostname <host> pr review unresolve <pr> <anchorId> -R <slug>`.

#### Checking conversation grouping and state

Verify that the selected conversation groups exactly the same comments as Forgejo,
including replies, and that `anchorId` identifies the [first comment](#conversation-resolution).
Stop if you cannot verify the grouping or order. A stable snapshot can
still lack timestamps. Check the conversation’s `resolver`, not the
finding’s.

If the server may omit `resolver`, verify the conversation’s state in
Forgejo. Stop if you cannot confirm it.

#### Checking who resolved a conversation

If an earlier `reopen` gave a warning, first
[verify the disposition](#recovering-a-disposition). Do not change the
conversation until the CLI reports a matching decision. A later refusal
does not undo earlier writes.

Before retrying `start`, `reopen` or a refused `disagree`, [verify the first comment and resolver in Forgejo](#conversation-resolution).
Stop if you can’t establish whether the conversation is open or who resolved it.
If you resolved it but the CLI cannot verify that, restore the missing
grouping or resolver data, or reopen the conversation manually and confirm
it’s open. If the server omits you as the resolver, retrying without
restoring that information or reopening the conversation manually can
change your reactions while leaving the conversation resolved.

Proceed only when the conversation is open, someone else resolved it or
the CLI can verify that you resolved it. Correct any remaining error, then:

- Rerun `start` or a refused `disagree`.
- Rerun a refused `reopen` if no previous attempt gave a warning. A refusal
  makes no changes and needs no disposition ID.
- If you’re recovering from a `reopen` warning, repeat the dry run if
  ownership blocked it. Then continue with the disposition recovery steps.

#### Checking an unconfirmed resolution

Forgejo may have resolved an inline conversation even if `ack` or `dismiss`
never received confirmation. For `ack`, use the snapshot from the reaction check.
For `dismiss`, get a stable [`snapshot`](#complete-feedback-snapshots) (exit 0).
[Check conversation grouping and state](#checking-conversation-grouping-and-state) and verify
the resolver in Forgejo. Stop if you’re unsure. If Forgejo shows a resolution that the snapshot omits,
retrying can repeat the resolution request. Restore reliable resolver reporting
before retrying in that case.

### Hiding resolved items

`summary --hide-resolved` hides settled inline findings even while an unsettled
sibling keeps the conversation open. It hides every finding in a resolved
conversation. For a plain PR comment or review body, the flag hides the item
once its status is final (settled or `disagreed`).

### Complete feedback snapshots

`pr-feedback snapshot --repo owner/repo --pr 123` reads all review bodies, inline
comments, issue comments, viewer reactions, and native conversation resolution
metadata twice. It takes the same `--repo` and `--pr` as every command. The API
host comes from the environment, not a command-line option. The viewer is the
login `fgj auth user` stores for that host unless
[`--viewer`](#reading-as-another-account) names another account.

Stdout is one JSON document identified by `schema: "pr-feedback.snapshot"` and
`version: 1`, with actual `host`, `slug`, `pr`, `viewer`, API `limit`, `stable`,
`diagnostics`, `pull`, `reviews`, `issueComments`, `conversations`, and
`unpublishedInlineComments`. Exit 0 means two complete equal passes; exit 3
emits a valid but unstable document that must not be treated as settlement.
Fetch or schema failures exit nonzero without a snapshot. Requests and token
acquisition have a 15-second timeout; progress and errors use stderr.

Use `pr-feedback snapshot --with-summary` to get both views without fetching
feedback again. A stable snapshot includes a top-level `summary` object with
the same output as `summary --json` for that viewer. An unstable snapshot
omits `summary` and still exits 3.

Published review bodies use the native backing comment ID from their PR-scoped
`html_url`; the review entity ID is provenance, not an action target. Bodies with
no backing anchor and unpublished records remain visible in snapshots but cannot
be acted on.

Inline findings remain independent even when they share a native conversation;
only authenticated reply markers attach responses.

An `issueComments` record carries `kind` and `replyTo`. A PR comment is
`kind: "reply"` when the viewer wrote it and its `> Replying to` marker leads,
directly or through other such replies, to an item in the same document;
[`summary`](#summary-output) lists it among that item's responses. Its `replyTo`
is the ID the marker names, which can be another reply, an inline comment or a
review body's backing comment, and its `viewerReactions` and `status` are
`null`, because a reply is not tracked. Every other PR comment, including one
whose marker leads to no item, has `kind: "finding"`, `replyTo: null` and its
own status. Status commands reject a tracked item's PR replies and name the
item to update instead. You can still use `reply` on those comments.

An inline comment record differs: it is `kind: "reply"` whenever it
carries the viewer's marker, even when `replyTo` names a comment that is not in
the document. Status commands follow an inline reply to its finding. If they
cannot find it, they reject the status change. `reply` targets the finding when
it can follow the marker chain. Otherwise you can still reply to the inline comment.

Native inline replies retain the persisted `<!-- gh-feedback:reply-to:ID -->` marker so existing inline replies continue to attach to their original feedback items. The marker is a stored-data contract, not a command or package alias.

### Reading as another account

By default, item status and responses reflect the reactions and marked replies
of the account that `fgj auth user` names. Use `--viewer <login>` to choose another account.
The account need not have reacted or replied.

- The snapshot's `viewer` field is that login.
- Every item's status counts only the reactions that login added, and the replies
  attached to items are only the ones that login wrote. Another account's marked
  replies appear as comments in their own right.
- Unpublished drafts are still the token owner's, because Forgejo returns no one
  else's.

Commands that write do not take `--viewer` and always act as the token owner;
passing it to one fails as an unknown option. A value that is not a valid Forgejo
login is a usage error. `pr-feedback <command> --help` shows which commands take it.

```bash
pr-feedback summary --repo owner/repo --pr 12 --viewer reviewer-bot --json
```

### Review-service facts

`pr-feedback review --repo owner/repo --pr 123` reads the review service's account of the automated review that the PR's summary report names. It takes the same `--repo` and `--pr` as every command and changes nothing.

Stdout is one JSON document identified by `schema: "pr-feedback.review"` and `version: 1`, with `host`, `slug`, `pr`, `summary`, and `review`:

- `summary` is the PR's summary report comment (`commentId`, `updatedAt`, and its `stamp`), or `null` when the PR has none. When the wrapper has posted more than one, the earliest counts. `stamp` (`reviewId` and `head`) is `null` when the report names no commit, as in a skipped fork PR.
- `review` is `null` when `summary` or its `stamp` is `null`; the service is not contacted then. Otherwise it holds the review `id`, the newest dispatch `pass`, and the `claims` that post no thread on the PR (`unadjudicated`, `ungrounded`, `groundingPending`), each complete.
- `pass.state` is `none` (no pass was asked), `pending` (asked, not yet planned), or `sealed`. A pending or sealed pass carries its `id`. A sealed pass also has `sealedAt`, `complete`, and `slots`, an array whose entries have `lens`, `part`, `arm`, `unitStatus`, and `completedWithLoss`.

Each claim has an `id`, a `title`, and a `path` (or `null` for no path). The CLI omits `severity` even when the service supplies it.

Before upgrading to `pr-feedback` 7, remove severity filters and rating-based decisions from readers of `review.claims`. Process every claim, ignoring `severity` if present. The document stays at `version: 1`, so a filter such as `select(.severity == "high")` can silently skip every claim.

Exit 0 means a document was printed, including one with `summary: null`. A fetch, credential, or schema failure exits nonzero with no document. Progress and errors go to stderr, and the capability token is never printed.

#### Service credentials

The service address and capability token come from `REVIEW_SERVICE_URL` and `REVIEW_CAPABILITY_TOKEN`, which must be set together. Without them, the command reads `repos/<host>/<owner>/<repo>.json` under the `j4k-review` configuration directory: `~/Library/Preferences/j4k-review/` on macOS. On Linux it is `$XDG_CONFIG_HOME/j4k-review/` when `XDG_CONFIG_HOME` is set and nonempty, otherwise `~/.config/j4k-review/`. The file holds `{ "serviceUrl": "...", "capabilityToken": "..." }` and must be a regular file that only its owner can access (`chmod 600`). The service URL must be a credential-free `https:` origin. Requests have a 20-second timeout.

### Dismissing and reopening review-service findings

You can dismiss or reopen a review-service finding whether Actions posted it as a plain PR comment or an inline review comment. Copying a finding into your own comment does not make it dismissible.

`dismiss` replies to the finding and records a `dismissed` disposition with the review service. That keeps the finding closed in later reviews until `reopen` reconsiders it. After confirming the disposition, `dismiss` adds the hooray reaction (🎉) and tries to resolve its inline conversation, if any, when [ready](#conversation-resolution). On an item that is not a review-service finding, `dismiss` fails with `Error: #<id> is not a review-service finding; use 'disagree'.`

`reopen <id> -m "..."` reconsiders a dismissal. It replies, records a `reopened` disposition, reopens the conversation if you resolved it, and sets the eyes reaction.

Both commands need the same [service credentials](#service-credentials) as `review`. `--dry-run` makes no writes and cannot confirm that the conversation will resolve. For an open conversation, the CLI checks whether sibling findings allow resolution only after recording the dismissal and adding the reaction. Once your dismissal completes, only `reopen` changes your status on the finding because it also reverses the service decision. You can still use `reply` to comment.

#### Recovering a disposition

If a response names another account, stop and inspect which replies and reactions landed. After a redirect, the named account may be the author of another comment. The name alone doesn’t tell you which account made the change. Compare the token account with the login stored by `fgj` and correct the login only if they differ. Repeating the command can duplicate a reply. A dry run checks the decision, not the account that would post a reaction.

If a step fails after `dismiss` or `reopen` posts or reuses a reply, the command exits 1. A warning that says the reply exists gives its URL or, if Forgejo returned no URL, its comment ID. The Forgejo item and reply numbers identify comments, not the service decision.

If the warning gave no disposition ID, stop and review the finding again.

If the dismissal reaction failed, finish the dismissal before making another status change. Ordinary status commands check reactions, not the service decision, so they can still succeed while the reaction is missing. If you already set another final status, it blocks verification. `start` can reopen a conversation you resolved. If you accept that and want to clear your final status, run `start` on the same item and PR before verification.

Before retrying, repeat the original command **with `--dry-run --verbose`**. Keep the same message and any original `--repo` and `--pr` options. The CLI checks the review service without writing and reports the current disposition ID and whether the action and message match.

The decision matches only if the CLI reports the disposition ID from the
warning and confirms that the action and message match. If it reports no
decision, a different ID or a different action or message, stop and review
the finding again. Stop also if the CLI cannot read the decision. A new
decision can supersede yours even with identical text.

A dry run can report a matching decision and still refuse an inline `reopen`
because it cannot verify ownership. In that case, follow the
[ownership checks](#checking-who-resolved-a-conversation) and repeat the dry
run. Continue only when it exits 0 and still reports the same match. For any
other dry-run failure, stop and review the finding again.

After a successful dry run with a matching decision, check the inline conversation as follows:

- For an inline `dismiss`, if no response named an unexpected account, follow the [resolution checks](#checking-an-unconfirmed-resolution).
- For an inline `reopen`, follow the [ownership checks](#checking-who-resolved-a-conversation). A retry without those checks can clear your dismissal while leaving your conversation resolved.

If no response named an unexpected account, rerun the original command without `--dry-run` after these checks.

Another reviewer can still change the decision between commands.

If any response named an unexpected account, do not rerun `dismiss` or `reopen` without `--dry-run`, even after checking the login and verifying the decision. Only after the verification above succeeds, finish the missing steps by hand from the intended account on the same item:

- For a dismissal, add hooray (🎉). Remove your other status reactions. Before resolving an inline conversation, check a new stable snapshot from the intended account. Stop unless the finding’s `status` is `dismissed` and hooray is your only status reaction. Check [conversation grouping and state](#checking-conversation-grouping-and-state) on this new snapshot. Leave an existing resolution intact. Resolve the inline conversation only if Forgejo confirms it is open and it is [ready](#conversation-resolution).
- For a reopening, reopen the inline conversation only if you resolved it. Set eyes (👀). Remove your other status reactions, including hooray (🎉) and confused (😕) if present.

Leave unrelated reactions alone. In a stable snapshot for the intended account, verify the item’s `viewerReactions` and `status`. For an inline conversation, verify its current state and resolver in Forgejo. Stop if either is uncertain.

Both `dismiss` and `reopen` check that the comment still identifies the same finding before changing reactions. They skip recording a matching decision again. Otherwise they may post another reply. They can reuse your matching reply only if there is no current decision or the reply is newer than that decision. Timestamps in the same millisecond count as equal and prevent reuse.

### Summary Output

`summary` omits feedback from `vercel`, even without `--hide-resolved`. Use [`snapshot`](#complete-feedback-snapshots) to include it.

Status combines your reactions with resolution state:

| Status           | Meaning                                                                                                                |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `pending`        | None of your reactions sets a status and the item is outside a resolved conversation.                                                                 |
| `in-progress`    | Work started, or reactions and resolution disagree (e.g. conflicting final reactions, resolved with no final reaction) |
| `awaiting-reply` | Asked a question (😕) with no final reaction. A reply leaves 😕 in place. A resolved conversation shows `in-progress` instead.                                                              |
| `agreed`         | Fixed (👍; the conversation may stay open, see [Conversation resolution](#conversation-resolution))                    |
| `disagreed`      | Won't fix (👎; `disagree` never resolves the conversation)                                                             |
| `acknowledged`   | Noted, no action (🚀; the conversation may stay open)                                                                  |
| `dismissed`      | Your 🎉 counts as dismissal only on a review-service finding. The [conversation may stay open](#conversation-resolution).  |

`summary` projects the [complete feedback snapshot](#complete-feedback-snapshots), including review
bodies; a missing-anchor body has `id: null`, `actionable: false`, and `reviewId`
provenance in JSON. Pretty output labels these bodies as nonactionable reviews;
TSV retains them with an empty ID field and their pending status. An empty ID cannot
be passed to mutation commands; filter it out when extracting actionable IDs.

An item's location, the `LOCATION` column and `location` in JSON, is `path:line`
for an inline comment and the path alone for a comment on a whole file, which
has no line. A review body and a PR comment have no location.

#### Marked PR comments

When a command cannot thread a reply under its item, it posts a PR comment
that starts with `> Replying to comment #<id>` (or `review #<id>`,
`review comment #<id>`). The ID can name another such comment rather than an item.
When the viewer wrote it, `summary` follows the markers from comment to comment until it
reaches an item, and lists the comment among that item's responses, like a threaded reply.
It stays an item of its own when another account wrote it, or when its markers lead to no
item in the pull request. In a loop of such comments, the comment that closes the loop stays
an item and the others are listed under it.

### Summary output formats

- **TTY (default)**: Human-readable multi-line format
- **Non-TTY / `--porcelain`**: Tab-separated values (TSV) for scripting
- `--json`: Machine-readable JSON output

#### TSV columns

```
ID  TIMESTAMP  STATUS  AUTHOR  LOCATION  BODY  RESPONSES
```

### Detail output

`detail <id>` uses the account named by `fgj auth user` and takes no `--viewer`.
You can look up published comments even when `summary` omits their author.
For inline drafts, read `unpublishedInlineComments` in the
[complete feedback snapshot](#complete-feedback-snapshots) instead.

For a published inline finding, `detail --json` lists the finding in `comments`
followed by that account’s inline replies. A reply joins the thread only if
its reply markers lead back to the finding through published inline comments.
Selecting such a reply shows the same thread.
A marked inline reply by that account without a matching thread appears alone.
Other accounts’ inline comments count as separate findings.

`prCommentReplies` lists the account’s [marked PR comments](#marked-pr-comments)
that lead back to the selected item, ordered by ID. Each entry has `id`,
`author`, `createdAt` and the full `body` without its marker line. The array is
empty if there are no such comments or if you select a PR comment classified
as a reply. Replies to that comment belong to the original item.

## Unix Pipeline Examples

```bash
# Filter to only pending items
pr-feedback summary | awk -F'\t' '$3 == "pending"'

# Filter to items awaiting reply
pr-feedback summary | awk -F'\t' '$3 == "awaiting-reply"'

# Sort by timestamp (oldest first)
pr-feedback summary | tail -n +2 | sort -t$'\t' -k2

# Count items by status
pr-feedback summary | tail -n +2 | cut -f3 | sort | uniq -c

# Get just IDs of pending items
pr-feedback summary | awk -F'\t' '$3 == "pending" && $1 != "" {print $1}'

# Filter items in a specific file, whether or not the location has a line
pr-feedback summary | awk -F'\t' '{ split($5, location, ":") } location[1] == "src/auth/a.rs"'

# Read the first item; return a failed summary's exit status even if jq succeeds
set -o pipefail
pr-feedback summary --json | jq '.items[0]'
```

## Share the agent rule

Use the rule as written when `pr-feedback` is on the agent’s `PATH`. For a pnpm project dependency, replace `pr-feedback` with `pnpm exec pr-feedback` in the rule’s commands.

Add the rule below to `AGENTS.md` in the repository root. For Claude Code, put `@AGENTS.md` on its own line in `CLAUDE.md` in the same directory. This imports the rule without a second copy.

```markdown
# Rule: pr-feedback CLI Usage

Prefer `pr-feedback` over raw `fgj` commands for PR feedback operations: reading a PR's feedback, and replying to and settling each item. Every command operates on the current branch's PR unless you pass `--pr <number>` (and `--repo <owner/repo>` outside origin's repository).

Before first use in a session, run `pr-feedback --help` and subcommand help (e.g., `pr-feedback agree --help`) to learn available commands and options.
```

## Slash Command

A ready-made slash command is available in the repository at [`slash-command/process-feedback.md`](https://code.j4k.dev/j4k-oss/pr-feedback/src/branch/main/slash-command/process-feedback.md). The prompt works with Claude Code, Cursor, and other agents that support markdown-based commands.

To install for Claude Code, download the file to your project's `.claude/commands/` directory. Then invoke with `/process-feedback`. The command works through the items in [the summary](#summary-output). For an incorrect review-service finding, it runs `dismiss` instead of `disagree` so the review service records the dismissal.

## License

MIT
