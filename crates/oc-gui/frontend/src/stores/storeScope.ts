import { createRoot, getOwner, runWithOwner } from "solid-js";

/** Keep a singleton store independent of view mounts and dispose it on replacement. */
export function createStoreScope(hot: Pick<NonNullable<ImportMeta["hot"]>, "dispose"> | undefined) {
  const owner = createRoot(dispose => {
    hot?.dispose(dispose);
    return getOwner();
  }, null);
  return <T>(initialize: () => T): T => runWithOwner(owner, initialize)!;
}
