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
      provider: "forgejo",
      apiHost: "forge.example.test",
      host: "forge.example.test",
      slug: "owner/repo",
      owner: "owner",
      repo: "repo",
    },
    {
      provider: "github",
      apiHost: "api.github.com",
      host: "github.com",
      slug: "owner/repo",
      owner: "owner",
      repo: "repo",
    },
    { provider: "unknown", apiHost: null, host: null, slug: null, owner: null, repo: null },
  ])("rejects $provider on $apiHost even with an API override", (result) => {
    vi.stubEnv("PR_FEEDBACK_FORGEJO_API_HOST", result.apiHost ?? "code.j4k.dev");
    vi.stubEnv("FIXTURE_REPOQ_OUTPUT", JSON.stringify(result));

    expect(detectOriginSlug).toThrow(/unsupported/iu);
  });

  it("surfaces repoq's diagnostic when the command fails", () => {
    vi.stubEnv("FIXTURE_REPOQ_ERROR", "cannot read fixture configuration");

    expect(detectOriginSlug).toThrow(/cannot read fixture configuration/u);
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

  it("names the missing executable", () => {
    vi.stubEnv("PATH", "/no-fixture-tools");

    expect(detectOriginSlug).toThrow(/repoq/u);
  });
});
