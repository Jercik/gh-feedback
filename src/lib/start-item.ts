import type { FeedbackBackend, FeedbackItemRef, ItemStatus } from "./feedback-backend.js";
import { setStatus } from "./set-status.js";

export async function startItem(
  backend: FeedbackBackend,
  item: FeedbackItemRef,
  status: ItemStatus,
): Promise<void> {
  if (status.viewerMayReopen) {
    const result = await backend.unresolve(item);
    if (!result.supported) {
      throw new Error(`Reopen skipped: ${result.reason}`);
    }
    if (!result.applied) {
      throw new Error(`Reopen failed: ${result.reason}`);
    }
  }

  await setStatus(backend, item, status.viewerReactions, "in-progress");
}
