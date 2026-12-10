import { normalizeForgejoApiHost } from "./normalize-forgejo-api-host.js";

export const FORGEJO_API_HOST = "code.j4k.dev";
export const FORGEJO_API_HOST_ENV_VAR = "PR_FEEDBACK_FORGEJO_API_HOST";

export function forgejoApiHost(): string {
  const override = process.env[FORGEJO_API_HOST_ENV_VAR]?.trim();
  if (!override) {
    return FORGEJO_API_HOST;
  }
  return normalizeForgejoApiHost(override);
}
