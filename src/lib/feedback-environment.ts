import { git, exitWithMessage } from "./git-helpers.js";
import { detectOriginSlug } from "./detect-origin-slug.js";

export function verifyPrerequisites(): { originSlug: string } {
  try {
    git("--version");
  } catch (error) {
    return exitWithMessage(error instanceof Error ? error.message : String(error));
  }
  try {
    git("rev-parse", "--is-inside-work-tree");
  } catch {
    return exitWithMessage("Error: Not a Git repository.");
  }
  try {
    git("remote", "get-url", "origin");
  } catch {
    return exitWithMessage("Error: Remote 'origin' not configured.");
  }
  let originSlug: string;
  try {
    originSlug = detectOriginSlug();
  } catch (error) {
    return exitWithMessage(error instanceof Error ? error.message : String(error));
  }
  try {
    if (!git("config", "user.name") || !git("config", "user.email")) {
      throw new Error("Git user not configured");
    }
  } catch {
    return exitWithMessage("Error: Git user.name and user.email must be configured.");
  }
  return { originSlug };
}

export function isIgnoredAuthor(login: string): boolean {
  return login === "vercel";
}
