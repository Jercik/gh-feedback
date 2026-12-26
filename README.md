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

To build from source, install Rust and run `cargo install --locked --path .` in the checkout.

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

`PR_FEEDBACK_FORGEJO_API_HOST` sets the API host for requests and `fgj` login lookup. The default is `code.j4k.dev`:

```bash
export PR_FEEDBACK_FORGEJO_API_HOST=code.j4k.dev
```

When you omit `--repo`, `repoq forge --json` must still detect the origin as the [Forge](https://code.j4k.dev/j4k-oss/pr-feedback/src/branch/main/CONTEXT.md#language). With `--repo` and `--pr`, `pr-feedback` skips origin detection and uses the configured host directly.

## Usage

Every command acts on one pull request. `--pr <number>` selects it and defaults to the open
PR whose head is the current branch. `--repo <owner/repo>` selects the repository and defaults
to `origin`. `--repo` requires `--pr`, because a branch's PR is looked up only in origin's
repository. With both given, no Git, `repoq`, or checkout is needed.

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

# Reject a review-service finding until it is reopened (see "Dismissing review-service findings")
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

| Command                                    | Description                                                                                                                                                                                                                          |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `summary`                                  | Get PR feedback with semantic status                                                                                                                                                                                                 |
| [`snapshot`](#complete-feedback-snapshots) | Read a complete, versioned feedback snapshot                                                                                                                                                                                         |
| [`review`](#review-service-facts)          | Read the review service's facts for the PR's automated review                                                                                                                                                                        |
| `detail <id>`                              | Fetch an item's full untruncated content and the PR comment replies attached to it                                                                                                                                                   |
| `start <id>`                               | Mark as work-in-progress (reopens the conversation if you resolved it, then adds 👀 `eyes`)                                                                                                                                               |
| `agree <id> -m "..."`                      | Fixed (reply + 👍 `+1`; resolves its inline conversation, if any, when [ready](#conversation-resolution))                                                                                                                          |
| `disagree <id> -m "..."`                   | Won't fix (reply + 👎 `-1`; leaves its inline conversation, if any, for the reviewer to resolve, reopening it only if you resolved it)                                                                                           |
| `dismiss <id> -m "..."`                    | Reject a [review-service finding](#dismissing-review-service-findings) until reopened (reply + 🎉 `hooray`; resolves its inline conversation, if any, when [ready](#conversation-resolution))                                                       |
| `reopen <id> -m "..."`                     | Reconsider a dismissal (reply; records the reopening with the review service, then works like `start`)                                                                                                                               |
| `ask <id> -m "..."`                        | Need clarification (reply + 😕 `confused`; conversation resolution unchanged)                                                                                                                                                             |
| `ack <id>`                                 | Acknowledge noise (🚀 `rocket`; resolves its inline conversation, if any, when [ready](#conversation-resolution))                                                                                                                         |
| `reply <id> -m "..."`                      | Reply only (status, reactions and conversation unchanged)                                                                                                                                                                            |

If `summary`, `snapshot`, `detail`, `review`, `--version` or `--help` cannot
write its result to stdout, the command exits with status 141 for a broken
pipe or 1 for other output errors.

After all requested changes succeed, a command that posted or reused a reply
prints the reply URL to stdout.
If that write fails, the command still succeeds. Check stderr for a warning
with the URL. If Forgejo provides a comment ID but no URL, the command
reports the ID on stderr instead. Don't repost a reply just because
its confirmation is missing after a successful command.

An item is settled once it is agreed, acknowledged or dismissed; a disagreed item leaves its conversation for the reviewer.

### Conversation resolution

Plain PR comments (Forgejo issue comments) have no conversation to resolve.
Their status depends on reactions.

Each finding in an inline conversation has its own reactions. Acting on a
finding from `vercel` never resolves the conversation. For any other finding,
the CLI resolves the conversation once all findings except those from
`vercel` are [settled](#commands). If Forgejo provides too little information
to group the findings, the CLI leaves the conversation open.

The CLI reopens a conversation only if you resolved it. Reopening leaves
sibling reactions unchanged. Check the conversation’s `resolver` in [`snapshot`](#complete-feedback-snapshots) to see who resolved it.

If someone else resolved the conversation, `start` leaves it resolved and
updates your reactions. If an attempted reopen fails, `start` stops before
changing reactions.
Correct the error and rerun `start`. It checks the current state, so it can
recover even if the server reopened the conversation before the error surfaced.

If `ack` fails while updating the item, it tries to restore your previous
reactions. Forgejo may have resolved the conversation even if `ack` never
received confirmation. Check your reactions and the conversation’s `resolver`
in `snapshot` before retrying.

If `agree` or `disagree` recorded the final reaction but failed to update the
conversation, **do not repeat the command**.
Check the conversation’s `resolver` in `snapshot` instead:

- After `agree`, if `resolver` is `null` and the conversation meets the
  conditions above for resolving it, retry only `fgj pr review resolve`.
- After `disagree`, if `resolver` still names you, retry only
  `fgj pr review unresolve`.

`summary --hide-resolved` hides settled inline findings even while an unsettled
sibling keeps the conversation open. It hides every finding in a resolved
conversation. For a plain PR comment, the flag hides the item once its status
is final, even if you disagreed.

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
cannot find it, they reject the status change. You can still use `reply`.

Native inline replies retain the persisted `<!-- gh-feedback:reply-to:ID -->` marker so existing inline replies continue to attach to their original feedback items. The marker is a stored-data contract, not a command or package alias.

### Reading as another account

`--viewer <login>` reports the pull request as that account settled it, rather than
as the account `fgj auth user` names:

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

The service address and capability token come from `REVIEW_SERVICE_URL` and `REVIEW_CAPABILITY_TOKEN`, which must be set together. Without them, the command reads `repos/<host>/<owner>/<repo>.json` under the `j4k-review` configuration directory: `~/Library/Preferences/j4k-review/` on macOS. On Linux it is `$XDG_CONFIG_HOME/j4k-review/` when `XDG_CONFIG_HOME` is set and nonempty, otherwise `~/.config/j4k-review/`. The file holds `{ "serviceUrl": "...", "capabilityToken": "..." }` and must be a regular file that only its owner can access (`chmod 600`). The service URL must be a credential-free `https:` origin. Requests have a 20-second timeout.

### Dismissing review-service findings

You can dismiss or reopen a review-service finding whether Actions posted it as a plain PR comment or an inline review comment. Copying a finding into your own comment does not make it dismissible.

`dismiss` replies to the finding and records a `dismissed` disposition with the review service. That keeps the finding closed in later reviews until `reopen` reconsiders it. After confirming the disposition, `dismiss` adds the hooray reaction (🎉) and resolves its inline conversation, if any, when [ready](#conversation-resolution). On an item that is not a review-service finding, `dismiss` fails with `Error: #<id> is not a review-service finding; use 'disagree'.`

The command needs the same [service credentials](#review-service-facts) as `review`. `--dry-run` makes no writes and cannot confirm that the conversation will resolve. For an open conversation, the CLI checks whether sibling findings allow resolution only after recording the dismissal and adding the reaction. Once your dismissal completes, only `reopen` changes your status on the finding because it also reverses the service decision. You can still use `reply` to comment.

If a later step fails after the reply landed, the command exits 1 and says what landed. Unless it reports that a later or different decision is recorded on the claim, rerun it with the same message. The command skips a matching recorded decision. Otherwise it may post another reply. It can reuse your matching reply only if there is no current decision or the reply is newer than that decision. Equal timestamps do not count. The warning identifies a posted reply by URL or, if Forgejo returned no URL, by comment ID.

If the service records your dismissal but Forgejo rejects the 🎉 reaction, rerun `dismiss` with the same message before making another status change. Ordinary status commands check your reactions, not the service decision, so they can still succeed while your reaction is missing.

`reopen <id> -m "..."` reconsiders a dismissal. It replies, records a `reopened` disposition, reopens the conversation if you resolved it, and sets the eyes reaction. A later `dismiss` can reuse a matching reply posted after the reopening.

### Summary Output

`summary` omits feedback from `vercel`, even without `--hide-resolved`. Use [`snapshot`](#complete-feedback-snapshots) to include it.

Status combines your reactions with resolution state:

| Status           | Meaning                                                                                                                |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `pending`        | Needs attention (none of your reactions sets a status)                                                                 |
| `in-progress`    | Work started, or reactions and resolution disagree (e.g. conflicting final reactions, resolved with no final reaction) |
| `awaiting-reply` | Asked a question (😕); a reply does not clear the reaction                                                              |
| `agreed`         | Fixed (👍; the conversation may stay open, see [Conversation resolution](#conversation-resolution))                    |
| `disagreed`      | Won't fix (👎; `disagree` never resolves the conversation)                                                             |
| `acknowledged`   | Noted, no action (🚀; the conversation may stay open)                                                                  |
| `dismissed`      | Review-service finding rejected until reopened (🎉; resolves its inline conversation, if any, when [ready](#conversation-resolution))  |

When a reply cannot thread under its item, `reply` and the outcome commands post a PR
comment that starts with `> Replying to comment #<id>` (or `review #<id>`,
`review comment #<id>`). The ID can name another such comment rather than an item.
When the viewer wrote it, `summary` follows the markers from comment to comment until it
reaches an item, and lists the comment among that item's responses, like a threaded reply.
It stays an item of its own when another account wrote it, or when its markers lead to no
item in the pull request. In a loop of such comments, the comment that closes the loop stays
an item and the others are listed under it.

`detail <id>` reads as the account `fgj auth user` names and takes no
`--viewer`. It prints an item together with every such comment that account
wrote, each in full and under its own ID; they are the ones `summary` without
`--viewer` lists among the item's responses. `detail --json` carries
them in `prCommentReplies`, ordered by ID, each with `id`, `author`, `createdAt`
and the `body` without its marker line. The array is empty for an item with no
such reply, and for a comment that is itself one: a reply to a reply belongs to
the item the first reply answers.

`summary` projects the [complete feedback snapshot](#complete-feedback-snapshots), including review
bodies; a missing-anchor body has `id: null`, `actionable: false`, and `reviewId`
provenance in JSON. Pretty output labels these bodies as nonactionable reviews;
TSV retains them with an empty ID field and their pending status. An empty ID cannot
be passed to mutation commands; filter it out when extracting actionable IDs.

An item's location, the `LOCATION` column and `location` in JSON, is `path:line`
for an inline comment and the path alone for a comment on a whole file, which
has no line. A review body and a PR comment have no location.

### Summary output formats

- **TTY (default)**: Human-readable multi-line format
- **Non-TTY / `--porcelain`**: Tab-separated values (TSV) for scripting
- `--json`: Machine-readable JSON output

### Summary TSV columns

```
ID  TIMESTAMP  STATUS  AUTHOR  LOCATION  BODY  RESPONSES
```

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

Add the rule below to `AGENTS.md` in the repository root. For Claude Code, put `@AGENTS.md` on its own line in `CLAUDE.md` in the same directory. This imports the rule without a second copy.

```markdown
# Rule: pr-feedback CLI Usage

`pr-feedback` is a globally available CLI. Prefer it over raw `fgj` commands for PR feedback operations: reading a PR's feedback, and replying to and settling each item. Every command operates on the current branch's PR unless you pass `--pr <number>` (and `--repo <owner/repo>` outside origin's repository).

Before first use in a session, run `pr-feedback --help` and subcommand help (e.g., `pr-feedback agree --help`) to learn available commands and options.
```

## Slash Command

A ready-made slash command is available in the repository at [`slash-command/process-feedback.md`](https://code.j4k.dev/j4k-oss/pr-feedback/src/branch/main/slash-command/process-feedback.md). The prompt works with Claude Code, Cursor, and other agents that support markdown-based commands.

To install for Claude Code, download the file to your project's `.claude/commands/` directory. Then invoke with `/process-feedback`. The command works through the items in [the summary](#summary-output). For an incorrect review-service finding, it runs `dismiss` instead of `disagree` so the review service records the dismissal.

## License

MIT
