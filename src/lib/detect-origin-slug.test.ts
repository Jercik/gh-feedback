import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { detectOriginSlug } from "./detect-origin-slug.js";

const supportedForge = {
  provider: "forgejo",
  apiHost: "code.j4k.dev",
  host: "code.j4k.dev",
  slug: "example/tools.git-mirror",
  owner: "example",
  repo: "tools.git-mirror",
};

beforeEach(() => {
  vi.stubEnv("PATH", path.resolve(import.meta.dirname, "../commands/fixtures/bin"));
});

afterEach(() => {
  vi.unstubAllEnvs();
});

describe("checkout detection with repoq", () => {
  it("uses the selected Git executable and returns the slug reported by repoq", () => {
    vi.stubEnv("PR_FEEDBACK_GIT_PATH", "/fixture tools/git");
    vi.stubEnv("REPOQ_GIT_PATH", "/another/git");
    vi.stubEnv("FIXTURE_REPOQ_OUTPUT", JSON.stringify(supportedForge));

    expect(detectOriginSlug()).toBe("example/tools.git-mirror");
  });

  it.each([
    {
      message:
        "Unsupported git origin: repoq detected forgejo at forge.example.test. Expected forgejo at code.j4k.dev.",
      result: {
        provider: "forgejo",
        apiHost: "forge.example.test",
        host: "forge.example.test",
        slug: "owner/repo",
        owner: "owner",
        repo: "repo",
      },
    },
    {
      message:
        "Unsupported git origin: repoq detected github at api.github.com. Expected forgejo at code.j4k.dev.",
      result: {
        provider: "github",
        apiHost: "api.github.com",
        host: "github.com",
        slug: "owner/repo",
        owner: "owner",
        repo: "repo",
      },
    },
    {
      message: "Unsupported git origin: repoq detected unknown. Expected forgejo at code.j4k.dev.",
      result: {
        provider: "unknown",
        apiHost: null,
        host: null,
        slug: null,
        owner: null,
        repo: null,
      },
    },
  ])(
    "rejects $result.provider on $result.apiHost even with an API override",
    ({ message, result }) => {
      vi.stubEnv("PR_FEEDBACK_FORGEJO_API_HOST", result.apiHost ?? "code.j4k.dev");
      vi.stubEnv("FIXTURE_REPOQ_OUTPUT", JSON.stringify(result));

      expect(detectOriginSlug).toThrow(new Error(message));
    },
  );

  it("surfaces repoq's diagnostic when the command fails", () => {
    vi.stubEnv("FIXTURE_REPOQ_ERROR", "cannot read fixture configuration");

    expect(detectOriginSlug).toThrow(
      new Error("repoq forge --json failed:\ncannot read fixture configuration"),
    );
  });

  it.each(["not JSON", '{"provider":"forgejo","apiHost":"code.j4k.dev"}'])(
    "reports invalid repoq output: %s",
    (output) => {
      vi.stubEnv("FIXTURE_REPOQ_OUTPUT", output);

      expect(detectOriginSlug).toThrow(/invalid|JSON/iu);
    },
  );

  it.each(["owner", "owner/repo/nested", "../repo", "owner/.", "owner/%2e%2e"])(
    "rejects an invalid repository slug from a supported forge: %s",
    (slug) => {
      vi.stubEnv("FIXTURE_REPOQ_OUTPUT", JSON.stringify({ ...supportedForge, slug }));

      expect(detectOriginSlug).toThrow(/invalid|slug|JSON/iu);
    },
  );

  it("says how to proceed when repoq is not installed", () => {
    vi.stubEnv("PATH", "/no-fixture-tools");

    expect(detectOriginSlug).toThrow(
      new Error(
        "Error: Required dependency 'repoq' not found.\nLooked for: repoq\nTo fix, either:\n  1. Install repoq (https://code.j4k.dev/j4k-oss/repoq)\n  2. Pass both --repo and --pr to skip checkout detection\n  3. Set PR_FEEDBACK_REPOQ_PATH=/path/to/repoq",
      ),
    );
  });

  it("runs the repoq executable named by PR_FEEDBACK_REPOQ_PATH", () => {
    vi.stubEnv("PATH", "/no-fixture-tools");
    vi.stubEnv(
      "PR_FEEDBACK_REPOQ_PATH",
      path.resolve(import.meta.dirname, "../commands/fixtures/bin/repoq"),
    );
    vi.stubEnv("FIXTURE_REPOQ_OUTPUT", JSON.stringify(supportedForge));

    expect(detectOriginSlug()).toBe("example/tools.git-mirror");
  });
});
