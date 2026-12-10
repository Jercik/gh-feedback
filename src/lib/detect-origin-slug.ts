import { spawnSync } from "node:child_process";
import { z } from "zod";
import { FORGEJO_API_HOST } from "./forgejo-api-host.js";
import { getGitBinaryPath } from "./git-helpers.js";

const forgeResult = z.object({
  provider: z.string(),
  apiHost: z.string().nullable(),
  slug: z.string().nullable(),
});

const repositorySlug = /^(?!\.+\/)[\w.-]+\/(?!\.+$)[\w.-]+$/u;

export function detectOriginSlug(): string {
  const command = "repoq forge --json";
  const result = spawnSync("repoq", ["forge", "--json"], {
    encoding: "utf8",
    env: { ...process.env, REPOQ_GIT_PATH: getGitBinaryPath() },
    stdio: ["ignore", "pipe", "pipe"],
    timeout: 15_000,
  });
  if (result.error) {
    if ((result.error as NodeJS.ErrnoException).code === "ENOENT") {
      throw new Error("Install repoq on PATH, or pass both --repo and --pr.");
    }
    throw new Error(`${command}: ${result.error.message}`);
  }
  if (result.status !== 0) {
    throw new Error(
      `${command} failed: ${result.stderr.trim() || (result.signal ?? result.status)}`,
    );
  }
  let output: unknown;
  try {
    output = JSON.parse(result.stdout);
  } catch (error) {
    throw new Error(`${command} returned invalid JSON.`, { cause: error });
  }
  const parsed = forgeResult.safeParse(output);
  if (!parsed.success) {
    throw new Error(`${command} returned an invalid forge result.`);
  }
  const { provider, apiHost, slug } = parsed.data;
  if (provider !== "forgejo" || apiHost !== FORGEJO_API_HOST) {
    const detail = result.stderr.trim();
    throw new Error(
      `Unsupported git origin. Expected ${FORGEJO_API_HOST}.${detail ? `\n${detail}` : ""}`,
    );
  }
  if (!slug || !repositorySlug.test(slug)) {
    throw new Error(`${command} returned an invalid repository slug.`);
  }
  return slug;
}
