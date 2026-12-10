import { PassThrough } from "node:stream";

const keys = process.env.FIXTURE_TERMINAL_KEYS;
if (keys === undefined) {
  throw new Error("FIXTURE_TERMINAL_KEYS must hold the keys typed at the terminal");
}

const terminal = Object.assign(new PassThrough(), {
  isTTY: true,
  setRawMode(): typeof terminal {
    return terminal;
  },
});
terminal.end(keys);
Object.defineProperty(process, "stdin", { value: terminal });
Object.defineProperty(process.stderr, "isTTY", { value: true });
