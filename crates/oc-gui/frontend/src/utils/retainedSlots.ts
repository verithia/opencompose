/** A validated fixed-layout replacement names the affected indices. An opaque
 * key ties it to the precise base without retaining earlier snapshots. */
const keys = new WeakMap<readonly unknown[], object>();
const receipts = new WeakMap<readonly unknown[], { base: object; slots: readonly number[] }>();

export function slotKey(values: readonly unknown[]): object {
  let key = keys.get(values);
  if (!key) {
    key = {};
    keys.set(values, key);
  }
  return key;
}

export function rememberRetainedSlots(before: readonly unknown[], after: readonly unknown[], slots: readonly number[]) {
  receipts.set(after, { base: slotKey(before), slots });
}

export function slotReceipt(after: readonly unknown[]) {
  return receipts.get(after);
}

export function changedSlots(before: readonly unknown[], after: readonly unknown[]): readonly number[] | undefined {
  if (before === after) return [];
  const receipt = slotReceipt(after);
  if (receipt && receipt.base === keys.get(before)) return receipt.slots;
}
