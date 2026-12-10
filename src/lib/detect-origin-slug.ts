import { z } from "zod";
import { FORGEJO_API_HOST } from "./forgejo-api-host.js";
import { getGitBinaryPath } from "./git-helpers.js";
import { isRepositorySlug } from "./repository-slug.js";
import { runExternalTool, type ExternalTool } from "./run-external-tool.js";

export const REPOQ_PATH_ENV_VAR = "PR_FEEDBACK_REPOQ_PATH";

const repoq: ExternalTool = {
  name: "repoq",
  pathEnvVar: REPOQ_PATH_ENV_VAR,
  remedies: [
    "Install repoq (https://code.j4k.dev/j4k-oss/repoq)",
    "Pass both --repo and --pr to skip checkout detection",
  ],
};

const forgeResult = z.object({
  provider: z.string(),
  apiHost: z.string().nullable(),
  slug: z.string().nullable(),
});

export function detectOriginSlug(): string {
  const command = "repoq forge --json";
  const run = runExternalTool(repoq, ["forge", "--json"], { REPOQ_GIT_PATH: getGitBinaryPath() });
  if (!run.ok) {
    throw new Error(run.message);
  }
  let output: unknown;
  try {
    output = JSON.parse(run.stdout);
  } catch (error) {
    throw new Error(`${command} returned invalid JSON.`, { cause: error });
  }
  const parsed = forgeResult.safeParse(output);
  if (!parsed.success) {
    throw new Error(`${command} returned an invalid forge result.`);
  }
  const { provider, apiHost, slug } = parsed.data;
  if (provider !== "forgejo" || apiHost !== FORGEJO_API_HOST) {
    const detected = apiHost === null ? provider : `${provider} at ${apiHost}`;
    const detail = run.stderr.trim();
    throw new Error(
      `Unsupported git origin: repoq detected ${detected}. Expected forgejo at ${FORGEJO_API_HOST}.${detail ? `\n${detail}` : ""}`,
    );
  }
  if (!slug || !isRepositorySlug(slug)) {
    throw new Error(`${command} returned an invalid repository slug.`);
  }
  return slug;
}
