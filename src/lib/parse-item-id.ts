import { exitWithMessage } from "./git-helpers.js";
import { parsePositiveSafeInteger } from "./parse-positive-safe-integer.js";

export function parseItemId(value: string): number {
  return parsePositiveSafeInteger(value) ?? exitWithMessage(`Error: Invalid ID "${value}".`);
}
