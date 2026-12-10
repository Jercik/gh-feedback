import * as fs from "node:fs";
import * as os from "node:os";
import path from "node:path";
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { changeForgejoConversationResolution } from "./change-forgejo-conversation-resolution.js";

let fixtureDirectory: string;
beforeAll(() => {
  fixtureDirectory = fs.mkdtempSync(path.join(os.tmpdir(), "fgj-resolution-"));
});
afterEach(() => {
  vi.unstubAllEnvs();
});
afterAll(() => {
  fs.rmSync(fixtureDirectory, { recursive: true, force: true });
});

function useFakeFgj(name: string, script: string): void {
  const fgj = path.join(fixtureDirectory, name);
  fs.writeFileSync(fgj, `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  vi.stubEnv("PR_FEEDBACK_FGJ_PATH", fgj);
  vi.stubEnv("PR_FEEDBACK_FORGEJO_API_HOST", "code.j4k.dev");
}

describe("changeForgejoConversationResolution", () => {
  it("fails naming the transition when fgj does not exit", () => {
    useFakeFgj("hanging-fgj", "exec sleep 60");

    expect(() => changeForgejoConversationResolution("owner/repo", 7, 301, "resolve")).toThrow(
      new Error(
        "fgj --hostname code.j4k.dev pr review resolve 7 301 -R owner/repo --json did not finish within 15 seconds",
      ),
    );
  });

  it("reports an fgj too old to resolve conversations as unsupported", () => {
    useFakeFgj("old-fgj", "echo 'Error: unknown flag: --json' >&2\nexit 1");

    expect(changeForgejoConversationResolution("owner/repo", 7, 301, "resolve")).toStrictEqual({
      supported: false,
      reason:
        "installed fgj does not support conversation resolution; install the j4k build v0.5.0-j4k.4 or newer",
    });
  });

  it("fails with the command and fgj's own error when the transition is refused", () => {
    useFakeFgj("refusing-fgj", "echo 'Error: 403 Forbidden' >&2\nexit 1");

    expect(() => changeForgejoConversationResolution("owner/repo", 7, 301, "resolve")).toThrow(
      new Error(
        "fgj --hostname code.j4k.dev pr review resolve 7 301 -R owner/repo --json failed:\nError: 403 Forbidden",
      ),
    );
  });
});
