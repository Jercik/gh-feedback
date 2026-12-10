/**
 * Parsing the reply message's source is separate from reading it, so a command can reject
 * invalid options before it reads a file or stdin.
 * Stdin is never read implicitly: an agent's stdin can stay open without sending EOF.
 */

import * as fs from "node:fs/promises";
import * as readline from "node:readline/promises";
import { exitInterrupted } from "./exit-interrupted.js";
import { exitWithMessage } from "./git-helpers.js";

async function readMessageFromFile(filePath: string): Promise<string> {
  try {
    const content = await fs.readFile(filePath, "utf8");
    const message = content.trim();
    if (!message) {
      return exitWithMessage("Error: File is empty.");
    }
    return message;
  } catch (error) {
    return exitWithMessage(
      `Error reading file: ${error instanceof Error ? error.message : String(error)}`,
    );
  }
}

async function readMessageFromStdin(prompt: string): Promise<string> {
  // Line editing reads key presses and redraws the line, so it needs a terminal at both ends;
  // piped bytes are not key presses and must reach the message unchanged.
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stderr,
    // isTTY is undefined on a stream that is not a terminal, despite its type, and readline reads
    // an undefined `terminal` as "whenever the output is a terminal".
    // oxlint-disable-next-line typescript/no-unnecessary-type-conversion
    terminal: Boolean(process.stdin.isTTY && process.stderr.isTTY),
  });
  // Raw mode turns Ctrl+C into a key press, which would otherwise end the message and post it.
  // A re-raised signal is handled only after input already read can end the message, so exit here.
  rl.on("SIGINT", () => {
    rl.close();
    exitInterrupted();
  });

  const isCI = Boolean(process.env.CI);
  if (process.stdin.isTTY && !isCI) {
    console.error(`Enter your ${prompt} (press Enter, then Ctrl+D when done):`);
    console.error("---");
  }

  const lines: string[] = [];

  try {
    for await (const line of rl) {
      lines.push(line);
    }
  } finally {
    rl.close();
  }

  const message = lines.join("\n").trim();

  if (!message) {
    exitWithMessage(`Error: Empty ${prompt} message.`);
  }

  return message;
}

export type MessageSource =
  | { kind: "text"; text: string }
  | { kind: "file"; path: string }
  | { kind: "stdin" };

export function parseMessageSource(
  options: { message?: string; bodyFile?: string; interactive?: boolean },
  prompt: string,
): MessageSource {
  if (options.bodyFile !== undefined) {
    return options.bodyFile === "-" ? { kind: "stdin" } : { kind: "file", path: options.bodyFile };
  }
  if (options.message !== undefined) {
    const text = options.message.trim();
    return text ? { kind: "text", text } : exitWithMessage(`Error: Empty ${prompt} message.`);
  }
  if (options.interactive) {
    return { kind: "stdin" };
  }
  return exitWithMessage(
    `Error: Missing ${prompt} message. Provide -m/--message or -f/--body-file (use "-f -" to read stdin), or pass --interactive to type it.`,
  );
}

export async function readMessage(source: MessageSource, prompt: string): Promise<string> {
  if (source.kind === "text") {
    return source.text;
  }
  return source.kind === "file" ? readMessageFromFile(source.path) : readMessageFromStdin(prompt);
}
