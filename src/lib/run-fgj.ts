import { runExternalTool, type ExternalTool } from "./run-external-tool.js";

export const FGJ_PATH_ENV_VAR = "PR_FEEDBACK_FGJ_PATH";
export const FGJ_MINIMUM_BUILD = "v0.6.1-j4k.4";

const fgj: ExternalTool = {
  name: "fgj",
  pathEnvVar: FGJ_PATH_ENV_VAR,
  remedies: [`Install the j4k fgj build ${FGJ_MINIMUM_BUILD} or newer`],
};

export function runFgj(args: string[]): ReturnType<typeof runExternalTool> {
  return runExternalTool(fgj, args);
}
