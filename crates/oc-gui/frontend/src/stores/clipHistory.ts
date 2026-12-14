import { outputs, portKey, type Score } from "../utils/clipMusic";
import type { ClipRow } from "../utils/clipRows";
import type { ProjectSnapshot } from "../types/project";
import type { ClipBase } from "./projectApi";

export type ClipPartPick = {
  clip: number; placement: number; part: number; name: string; output?: string;
};

// A placement ID can survive isolation while the definition, instrument and
// output IDs change. History must never select a similarly named replacement.
export function sameClipPick(before: ClipRow[], after: ClipRow[], id: number, pick?: ClipPartPick) {
  const resolve = (rows: ClipRow[]) => {
    for (const row of rows) {
      const item = row.placements.find(p => p.id === id);
      if (item) return { row, item };
    }
  };
  const a = resolve(before), b = resolve(after);
  if (!a || !b || ![id, a.row.id, a.item.clipId].every(Number.isSafeInteger) ||
      a.row.id !== b.row.id || a.item.clipId !== b.item.clipId ||
      a.item.shared !== b.item.shared || a.item.kind !== b.item.kind) return false;
  if (!pick) return true;
  if (pick.placement !== id || pick.clip !== a.item.clipId || a.item.kind !== "notes") return false;
  const port = (score: Score) => {
    const part = score.instruments.find(p => p.id === pick.part && p.name === pick.name);
    if (!part || !Number.isSafeInteger(part.id)) return;
    const out = outputs(score, part).find(o => portKey(o.selector) === pick.output);
    if (out && (out.id == null || Number.isSafeInteger(out.id))) return { id: out.id, preset: part.preset };
  };
  const left = port(a.item.data as Score), right = port(b.item.data as Score);
  return !!left && !!right && left.id === right.id && left.preset === right.preset;
}

export type ClipStep = "undid" | "redid" | { terminal: ClipBase };
export type ClipHistory = { undo: number; redo: number; content: number; save: number };

// Only the consecutive, proven entries on each side of the cursor can
// preserve a selection. An older source rewrite can reuse every numeric ID.
export function advanceClipHistory(prior: ClipHistory | undefined, step: ClipStep, base: ClipBase,
  snap: ProjectSnapshot): ClipHistory | undefined {
  const content = snap.content_epoch;
  if (!snap.authored || snap.transaction_id != null || snap.document_start !== base.document_start ||
      snap.save_epoch !== base.save_epoch || snap.revision !== base.revision + 1 || content === undefined ||
      ![base.document_start, base.save_epoch, base.content_epoch, snap.revision, content]
        .every(n => Number.isSafeInteger(n) && n >= 0)) return;

  const known = prior?.save === base.save_epoch && prior.content === base.content_epoch ? prior : undefined;
  const stamp = { save: base.save_epoch, content };
  if (typeof step === "object") {
    // A single committed terminal batch may advance the content epoch
    // several times, but always contributes exactly one history entry.
    const origin = step.terminal;
    if (!snap.file_path || origin.document_start !== base.document_start || origin.revision !== base.revision ||
        origin.save_epoch !== base.save_epoch || origin.content_epoch !== base.content_epoch ||
        content <= base.content_epoch) return;
    return { ...stamp, undo: (known?.undo ?? 0) + 1, redo: 0 };
  }
  if (content !== base.content_epoch + 1) return;
  if (step === "undid" && known?.undo) return { ...stamp, undo: known.undo - 1, redo: known.redo + 1 };
  if (step === "redid" && known?.redo) return { ...stamp, undo: known.undo + 1, redo: known.redo - 1 };
}
