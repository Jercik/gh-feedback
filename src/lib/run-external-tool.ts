import { spawnSync } from "node:child_process";
import { resolveDependencyPath } from "./resolve-dependency-path.js";

const TIMEOUT_MS = 15_000;

export interface ExternalTool {
  name: string;
  pathEnvVar: string;
  remedies: string[];
}

type ToolRun = { ok: true; stdout: string; stderr: string } | { ok: false; message: string };

export function runExternalTool(
  tool: ExternalTool,
  args: string[],
  environment: Record<string, string> = {},
): ToolRun {
  const toolPath = resolveDependencyPath({
    defaultPath: tool.name,
    envOverride: process.env[tool.pathEnvVar],
  });
  const command = `${tool.name} ${args.join(" ")}`;
  const result = spawnSync(toolPath, args, {
    encoding: "utf8",
    env: { ...process.env, ...environment },
    timeout: TIMEOUT_MS,
  });

  if (result.error) {
    const error = result.error as NodeJS.ErrnoException;
    if (error.code === "ENOENT") {
      const remedies = [...tool.remedies, `Set ${tool.pathEnvVar}=/path/to/${tool.name}`]
        .map((remedy, index) => `  ${index + 1}. ${remedy}`)
        .join("\n");
      throw new Error(
        `Error: Required dependency '${tool.name}' not found.\nLooked for: ${toolPath}\nTo fix, either:\n${remedies}`,
      );
    }
    if (error.code === "ETIMEDOUT") {
      throw new Error(`${command} did not finish within ${TIMEOUT_MS / 1000} seconds`);
    }
    throw result.error;
  }

  if (result.status !== 0) {
    const output = result.stderr.trim() || result.stdout.trim();
    if (output) {
      return { ok: false, message: `${command} failed:\n${output}` };
    }
    return {
      ok: false,
      message: result.signal
        ? `${command} exited on signal ${result.signal}`
        : `${command} exited ${result.status}`,
    };
  }
  return { ok: true, stdout: result.stdout, stderr: result.stderr };
}
