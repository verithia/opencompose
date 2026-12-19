import type { TextEdit } from "../stores/editSubtree";

type SourceEdit = {
  before: string;
  after: string;
  edits: readonly Readonly<TextEdit>[];
};

const pending = new WeakMap<object, SourceEdit>();
let installed: SourceEdit | undefined;

export function prepareSourceEdit(reply: object, before: string, after: string, edits: TextEdit[]) {
  pending.set(reply, { before, after, edits: edits.map(([retain, remove, insert]) => [retain, remove, insert]) });
}

export function installSourceEdit(reply: object, before: string, after: string, replacing: boolean) {
  const next = pending.get(reply);
  pending.delete(reply);
  installed = !replacing && next?.before === before && next.after === after ? next : undefined;
}

export function installedSourceEdits(before: string, after: string) {
  return installed?.before === before && installed.after === after ? installed.edits : undefined;
}
