import { listen } from "@tauri-apps/api/event";

/** Native installs clear earlier cancellation requests when they start. Cancel
 * locally while subscribing, even if the listener will not answer for a while. */
export function installWithProgress<T>(
  event: string,
  update: (payload: T) => void,
  install: () => Promise<unknown>,
) {
  let started = false;
  let cancelled = false;
  let wake!: () => void;
  const interrupted = new Promise<void>(resolve => { wake = resolve; });
  const subscription = listen<T>(event, event => {
    if (!cancelled) update(event.payload);
  }).catch(() => undefined); // Without events, show indeterminate progress.

  const finished = Promise.race([subscription, interrupted]).then(async () => {
    if (cancelled) return false;
    started = true;
    await install();
    return true;
  }).finally(() => {
    void subscription.then(stop => stop?.());
  });

  const cancelPending = () => {
    if (started) return false;
    cancelled = true;
    wake();
    return true;
  };
  return { finished, cancelPending };
}
