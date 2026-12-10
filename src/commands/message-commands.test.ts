import { execFileSync, spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import path from "node:path";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

const repoRoot = path.resolve(import.meta.dirname, "../..");
let checkout: string;
let fgj: string;
beforeAll(() => {
  checkout = fs.mkdtempSync(path.join(os.tmpdir(), "message-commands-"));
  fgj = path.join(checkout, "fgj");
  fs.writeFileSync(
    fgj,
    [
      "#!/bin/sh",
      'case "$1 $2" in',
      String.raw`  "auth token") printf '%s\n' fixture-token;;`,
      String.raw`  "auth user") printf '%s\n' maintainer;;`,
      "  *) exit 1;;",
      "esac",
      "",
    ].join("\n"),
    { mode: 0o755 },
  );
  execFileSync("git", ["init", "--quiet", "--initial-branch=fixture"], { cwd: checkout });
  execFileSync("git", ["config", "user.name", "Fixture"], { cwd: checkout });
  execFileSync("git", ["config", "user.email", "fixture@example.com"], { cwd: checkout });
  execFileSync(
    "git",
    ["-c", "commit.gpgsign=false", "commit", "--allow-empty", "--quiet", "-m", "test: fixture"],
    { cwd: checkout },
  );
  execFileSync("git", ["remote", "add", "origin", "https://code.j4k.dev/owner/repo.git"], {
    cwd: checkout,
  });
});
afterAll(() => {
  fs.rmSync(checkout, { recursive: true, force: true });
});

function run(args: string[], fixtureEnv: Record<string, string> = {}) {
  const mutationLog = path.join(checkout, `mutations-${args.join("-")}.jsonl`);
  const result = spawnSync(process.execPath, [path.join(repoRoot, "dist/cli.js"), ...args], {
    cwd: checkout,
    encoding: "utf8",
    timeout: 15_000,
    env: {
      ...process.env,
      PATH: [path.join(import.meta.dirname, "fixtures/bin"), process.env.PATH].join(path.delimiter),
      FIXTURE_MUTATION_LOG: mutationLog,
      PR_FEEDBACK_FGJ_PATH: fgj,
      PR_FEEDBACK_FORGEJO_API_HOST: "code.j4k.dev",
      NODE_OPTIONS: `--import=${new URL("fixtures/message-commands-api.test.fixture.ts", import.meta.url).href}`,
      ...fixtureEnv,
    },
  });
  const mutations = fs.existsSync(mutationLog)
    ? fs
        .readFileSync(mutationLog, "utf8")
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line))
    : [];
  return { ...result, mutations };
}

const replyPost = {
  method: "POST",
  route: "repos/owner/repo/issues/7/comments",
  body: { body: "> Replying to comment #401\n\nNoted" },
};

describe("message commands on a pending issue comment", () => {
  it.each([
    [
      "agree",
      [
        replyPost,
        {
          method: "POST",
          route: "repos/owner/repo/issues/comments/401/reactions",
          body: { content: "+1" },
        },
      ],
    ],
    [
      "disagree",
      [
        replyPost,
        {
          method: "POST",
          route: "repos/owner/repo/issues/comments/401/reactions",
          body: { content: "-1" },
        },
      ],
    ],
    [
      "ask",
      [
        replyPost,
        {
          method: "POST",
          route: "repos/owner/repo/issues/comments/401/reactions",
          body: { content: "confused" },
        },
      ],
    ],
    ["reply", [replyPost]],
  ])("%s posts its reply and status reaction and prints the reply URL", (command, expected) => {
    const result = run([command, "401", "-m", "Noted"]);

    expect(result.stderr).toBe("");
    expect(result.status).toBe(0);
    expect(result.stdout).toBe("https://code.j4k.dev/owner/repo/pulls/7#issuecomment-501\n");
    expect(result.mutations).toStrictEqual(expected);
  });

  it.each(["agree", "disagree", "ask", "reply"])("%s --dry-run changes nothing", (command) => {
    const result = run([command, "401", "-m", "Noted", "--dry-run"]);

    expect(result.status).toBe(0);
    expect(result.stdout).toBe("");
    expect(result.stderr).toBe("Dry run: no changes made.\n");
    expect(result.mutations).toStrictEqual([]);
  });
});

describe("message commands on an agreed issue comment", () => {
  it.each([
    ["agree", ["agree", "402", "-m", "Noted"]],
    ["disagree", ["disagree", "402", "-m", "Noted"]],
    ["ask", ["ask", "402", "-m", "Noted"]],
    ["ack", ["ack", "402"]],
  ])("%s refuses the item and changes nothing", (_command, argv) => {
    const result = run(argv);

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(`Error: Item #402 is already "agreed".`);
    expect(result.mutations).toStrictEqual([]);
  });

  it("reply posts the reply without touching reactions", () => {
    const result = run(["reply", "402", "-m", "Noted"]);

    expect(result.status).toBe(0);
    expect(result.stdout).toBe("https://code.j4k.dev/owner/repo/pulls/7#issuecomment-501\n");
    expect(result.mutations).toStrictEqual([
      {
        method: "POST",
        route: "repos/owner/repo/issues/7/comments",
        body: { body: "> Replying to comment #402\n\nNoted" },
      },
    ]);
  });
});

describe("a write that lands as another account", () => {
  it("fails naming the acting login and the fgj login", () => {
    const result = run(["reply", "401", "-m", "Noted"], { FIXTURE_ACTING_LOGIN: "other-account" });

    expect(result.status).toBe(1);
    expect(result.stdout).toBe("");
    expect(result.stderr).toContain(
      "Error: Forgejo POST repos/owner/repo/issues/7/comments landed as 'other-account', but fgj auth user names 'maintainer'; make fgj store the token's own login before acting again",
    );
  });

  it("removes no reaction when the new status reaction lands as another account", () => {
    const result = run(["start", "402"], { FIXTURE_ACTING_LOGIN: "other-account" });

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(
      "Error: Forgejo POST repos/owner/repo/issues/comments/402/reactions landed as 'other-account', but fgj auth user names 'maintainer'",
    );
    expect(result.mutations).toStrictEqual([
      {
        method: "POST",
        route: "repos/owner/repo/issues/comments/402/reactions",
        body: { content: "eyes" },
      },
    ]);
  });
});

describe("message commands whose status reaction fails", () => {
  it.each([
    ["agree", "Warning: Reply posted, but status update failed: "],
    ["disagree", "Warning: Reply posted, but status update failed: "],
    ["ask", "Warning: Question posted, but status update failed: "],
  ])("%s exits 1 and reports the posted reply on stderr", (command, warning) => {
    const result = run([command, "403", "-m", "Noted"]);

    expect(result.status).toBe(1);
    expect(result.stdout).toBe("");
    expect(result.stderr).toContain(warning);
    expect(result.stderr).toContain(
      "Reply URL: https://code.j4k.dev/owner/repo/pulls/7#issuecomment-501\n",
    );
  });
});

describe("a message typed at a terminal", () => {
  const terminalImports = [
    `--import=${new URL("fixtures/message-commands-api.test.fixture.ts", import.meta.url).href}`,
    `--import=${new URL("fixtures/terminal-stdin.test.fixture.ts", import.meta.url).href}`,
  ].join(" ");

  it("is edited with the arrow, Home, End and Delete keys before it is posted", () => {
    const result = run(["reply", "401", "--interactive"], {
      NODE_OPTIONS: terminalImports,
      FIXTURE_TERMINAL_KEYS: "noed\u001B[D\u001B[Dt\u001B[H\u001B[3~N\u001B[F!\r\u0004",
    });

    expect(result.status).toBe(0);
    expect(result.mutations).toStrictEqual([
      {
        method: "POST",
        route: "repos/owner/repo/issues/7/comments",
        body: { body: "> Replying to comment #401\n\nNoted!" },
      },
    ]);
  });

  it("is discarded when Ctrl+C interrupts the command", () => {
    const result = run(["agree", "401", "--interactive"], {
      NODE_OPTIONS: terminalImports,
      FIXTURE_TERMINAL_KEYS: "Noted\r\u0003",
    });

    expect(result.status).toBe(130);
    expect(result.stderr).toContain("Interrupted");
    expect(result.mutations).toStrictEqual([]);
  });
});

describe("an item ID that is not a positive decimal integer", () => {
  it.each([
    ["401.9", 'Error: Invalid ID "401.9".'],
    ["0x191", 'Error: Invalid ID "0x191".'],
    ["4.01e2", 'Error: Invalid ID "4.01e2".'],
    [" 401", 'Error: Invalid ID " 401".'],
    ["Infinity", 'Error: Invalid ID "Infinity".'],
    ["9007199254740993", 'Error: Invalid ID "9007199254740993".'],
  ])("ack %j is rejected and changes nothing", (id, error) => {
    const result = run(["ack", id]);

    expect(result.status).toBe(1);
    expect(result.stderr).toContain(error);
    expect(result.mutations).toStrictEqual([]);
  });
});
