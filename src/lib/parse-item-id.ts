import { exitWithMessage } from "./git-helpers.js";

export function parseItemId(value: string): number {
  const id = Number(value);
  if (!/^[1-9]\d*$/u.test(value) || !Number.isSafeInteger(id)) {
    exitWithMessage(`Error: Invalid ID "${value}".`);
  }
  return id;
}
