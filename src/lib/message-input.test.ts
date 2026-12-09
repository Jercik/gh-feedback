import { PassThrough } from "node:stream";
import { afterEach, describe, expect, it, vi } from "vitest";
import { readMessage } from "./message-input.js";

afterEach(() => {
  vi.restoreAllMocks();
});

function useTerminalStderr(): void {
  const stderr = Object.assign(new PassThrough(), { isTTY: true, columns: 80 });
  stderr.resume();
  vi.spyOn(process, "stderr", "get").mockReturnValue(stderr as unknown as typeof process.stderr);
}

function useStdin(stdin: PassThrough): void {
  vi.spyOn(process, "stdin", "get").mockReturnValue(stdin as unknown as typeof process.stdin);
}

describe("reading the message from stdin while stderr is a terminal", () => {
  it("returns piped escape sequences and backspaces unchanged", async () => {
    useTerminalStderr();
    const stdin = new PassThrough();
    useStdin(stdin);

    const message = readMessage({ kind: "stdin" }, "reply");
    stdin.end("second \u001B[31mred\u001B[0m word\nthird line\n\u001B[Afourth line\nab\bc\n");

    await expect(message).resolves.toBe(
      "second \u001B[31mred\u001B[0m word\nthird line\n\u001B[Afourth line\nab\bc",
    );
  });

  it("leaves a terminal stdin in cooked mode, where Ctrl+C interrupts the command", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    useTerminalStderr();
    const terminal = Object.assign(new PassThrough(), {
      isTTY: true,
      enteredRawMode: false,
      setRawMode(raw: boolean) {
        if (raw) {
          terminal.enteredRawMode = true;
        }
        return terminal;
      },
    });
    useStdin(terminal);

    const message = readMessage({ kind: "stdin" }, "reply");
    terminal.end("Fixed in abc123\n");

    await expect(message).resolves.toBe("Fixed in abc123");
    expect(terminal.enteredRawMode).toBe(false);
  });
});
