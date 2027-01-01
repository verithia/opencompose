import { changedSpan, type TextEdit } from "../stores/editSubtree";
import { installedSourceEdits } from "../utils/sourcePublication";

/**
 * Simple syntax highlighter for OCP DSL.
 * Returns HTML with <span> tags for colored tokens.
 *
 * Uses the same token classes as the TextMate grammar so CSS is shared
 * between this inline highlighter and a future CodeMirror/VS Code integration.
 */

interface Rule {
  pattern: RegExp;
  className: string;
}

const RULES: Rule[] = [
  // Comments (must be first)
  { pattern: /\/\/.*$/gm, className: "syn-comment" },
  // Strings
  { pattern: /"[^"\r\n\u2028\u2029]*"/g, className: "syn-string" },
  // Keywords (@project, @track, etc.)
  { pattern: /^@clip\b/gm, className: "syn-keyword" },
  { pattern: /@(?:ocp|project|preset|track|phrase|pattern|bus|master|section)\b/g, className: "syn-keyword" },
  // Properties (tempo:, instrument:, etc.)
  { pattern: /\b(?:tempo|time_signature|key|swing|instrument|engine|mix|effects|routes|automation|loudness|repeat|label|engine_params|source|plugin|params|preset|clip|length|offset|loop):/g, className: "syn-property" },
  // Automation attributes (curve=stairs, smoothing=25ms, tension=0.4)
  { pattern: /\b(?:curve|tension|smoothing)=/g, className: "syn-property" },
  // Pitches (C4, Bb3, F#5)
  { pattern: /\b[A-G](?:##?|bb?)?[0-9]\b/g, className: "syn-pitch" },
  // Durations (q, h., 8th, 16th~q)
  { pattern: /\b(?:w|h|q|8th|16th|32nd|64th)(?:\.{1,2})?(?:t)?(?:~(?:w|h|q|8th|16th|32nd|64th))?\b/g, className: "syn-duration" },
  // Dynamics
  { pattern: /\b(?:ppp|pp|mp|mf|fff|ff|p(?!a)|f(?!l))\b/g, className: "syn-dynamics" },
  // Articulations
  { pattern: /\b(?:legato|staccato|staccatissimo|tenuto|marcato|accent|pizzicato|arco|tremolo|trill|col_legno|harmonics|sul_tasto|sul_ponticello|muted|open|flutter_tongue|sforzando|palm_mute|hammer_on|pull_off|slide|bend|ghost_note|flam|roll|rim_shot|sustained|detached)\b/g, className: "syn-articulation" },
  // Drums
  { pattern: /\b(?:kick|snare|hihat|crash|ride|splash|china|tom_high|tom_mid|tom_low|cowbell|clap|rim|shaker|tambourine)\b/g, className: "syn-drum" },
  // Numbers with units
  { pattern: /[+-]?\d+(?:\.\d+)?(?:dB|%|Hz|ms|s|ct)\b/g, className: "syn-number-unit" },
  // Modifiers
  { pattern: /\b(?:vibrato|expression|articulation|send|vol|pan|mute|solo)\b/g, className: "syn-modifier" },
  // Bar line
  { pattern: /^[^\S\r\n\u2028\u2029]*\|[^\S\r\n\u2028\u2029]*$/gm, className: "syn-barline" },
  // Rest
  { pattern: /\brest\b/g, className: "syn-rest" },
];

/**
 * Highlight OCP source code and return HTML string.
 */
export function highlightOcp(source: string): string {
  // Tokenize: collect all matches with positions, sort by position,
  // then build HTML by interleaving plain text and highlighted spans.
  interface Token {
    start: number;
    end: number;
    className: string;
    text: string;
  }

  const tokens: Token[] = [];

  for (const rule of RULES) {
    // Reset regex state
    rule.pattern.lastIndex = 0;
    let match;
    while ((match = rule.pattern.exec(source)) !== null) {
      tokens.push({
        start: match.index,
        end: match.index + match[0].length,
        className: rule.className,
        text: match[0],
      });
    }
  }

  // Sort by start position, longer matches first for ties
  tokens.sort((a, b) => a.start - b.start || b.end - a.end);

  // Interleave the first non-overlapping matches with escaped text.
  const parts: string[] = [];
  let pos = 0;
  for (const token of tokens) {
    if (token.start < pos) continue;
    if (token.start > pos) parts.push(escapeHtml(source.slice(pos, token.start)));
    parts.push(`<span class="${token.className}">${escapeHtml(token.text)}</span>`);
    pos = token.end;
  }
  if (pos < source.length) {
    parts.push(escapeHtml(source.slice(pos)));
  }

  return parts.join("");
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

type Line = { length: number; node: HTMLElement };
type Block = { lines: Line[]; length: number };
type IndexedBlock = { block: Block; end: number };
type Position = { block: number; line: number };
type Region = { start: number; oldEnd: number; newStart: number; newEnd: number };
const BLOCK_LINES = 128;

function locate(blocks: IndexedBlock[], offset: number) {
  let lo = 0, hi = blocks.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (blocks[mid].end <= offset) lo = mid + 1;
    else hi = mid;
  }
  let line = 0;
  let from = lo ? blocks[lo - 1].end : 0;
  for (const current of blocks[lo]?.block.lines ?? []) {
    if (from + current.length > offset) break;
    from += current.length;
    line++;
  }
  return { block: lo, line, from };
}

function lineRegions(blocks: IndexedBlock[], before: string, after: string, edits: readonly Readonly<TextEdit>[]): Region[] {
  const regions: Region[] = [];
  let oldCursor = 0, newCursor = 0;
  for (const [retain, remove, insert] of edits) {
    if (!remove && !insert.length) {
      oldCursor += retain;
      newCursor += retain;
      continue;
    }
    const oldStart = oldCursor + retain;
    const newStart = newCursor + retain;
    oldCursor = oldStart + remove;
    newCursor = newStart + insert.length;
    const atEof = oldStart === before.length && before.length > 0;
    const extendsLastLine = atEof && before[oldStart - 1] !== "\n";
    const start = locate(blocks, extendsLastLine ? oldStart - 1 : oldStart).from;
    const end = locate(blocks, oldCursor);
    const startsLine = end.from === oldCursor && (newCursor === 0 || after[newCursor - 1] === "\n");
    const oldEnd = startsLine ? oldCursor : end.from + (blocks[end.block]?.block.lines[end.line].length ?? 0);
    const newEnd = newCursor + oldEnd - oldCursor;

    const last = regions[regions.length - 1];
    if (last && start <= last.oldEnd) {
      last.oldEnd = oldEnd;
      last.newEnd = newEnd;
    } else {
      regions.push({ start, oldEnd, newStart: newStart - (oldStart - start), newEnd });
    }
  }
  return regions;
}

/** Edit only the affected line nodes. A sparse index jumps to retained DOM
 * ranges and reuses whole blocks without remapping each unchanged line. */
export function createOcpHighlighter(pre: HTMLPreElement) {
  const tail = pre.ownerDocument.createTextNode("\n");
  pre.replaceChildren(tail);
  let previous = "";
  let blocks: IndexedBlock[] = [];
  return (source: string, committed = false) => {
    if (source === previous) return;
    let edits = committed ? installedSourceEdits(previous, source) : undefined;
    if (!edits) {
      const [start, oldEnd, newEnd] = changedSpan(previous, source, true);
      edits = [[start, oldEnd - start, source.slice(start, newEnd)]];
    }

    const next: IndexedBlock[] = [];
    let pending: Block = { lines: [], length: 0 };
    let cursor: Position = { block: 0, line: 0 };
    function appendBlock(block: Block) {
      next.push({ block, end: (next[next.length - 1]?.end ?? 0) + block.length });
    }
    function flush() {
      if (pending.lines.length) appendBlock(pending);
      pending = { lines: [], length: 0 };
    }
    function appendLine(line: Line) {
      pending.lines.push(line);
      pending.length += line.length;
      if (pending.lines.length === BLOCK_LINES) flush();
    }
    function copyThrough(end: Position) {
      while (cursor.block < end.block) {
        const { block } = blocks[cursor.block++];
        if (!cursor.line && block.lines.length === BLOCK_LINES) {
          flush();
          appendBlock(block);
        } else {
          while (cursor.line < block.lines.length) appendLine(block.lines[cursor.line++]);
        }
        cursor.line = 0;
      }
      while (cursor.line < end.line) appendLine(blocks[cursor.block].block.lines[cursor.line++]);
    }
    const nodeAt = ({ block, line }: Position) => blocks[block]?.block.lines[line].node ?? tail;

    for (const region of lineRegions(blocks, previous, source, edits)) {
      const first = locate(blocks, region.start);
      const after = locate(blocks, region.oldEnd);
      copyThrough(first);
      const fragment = pre.ownerDocument.createDocumentFragment();
      for (let offset = region.newStart; offset < region.newEnd;) {
        const lf = source.indexOf("\n", offset);
        const end = lf === -1 ? region.newEnd : Math.min(lf + 1, region.newEnd);
        const node = pre.ownerDocument.createElement("span");
        // A long embedded data line must not allocate an unbounded token tree.
        const text = source.slice(offset, end);
        if (text.length > 8192) node.textContent = text;
        else node.innerHTML = highlightOcp(text);
        appendLine({ node, length: end - offset });
        fragment.append(node);
        offset = end;
      }
      const endNode = nodeAt(after);
      for (let node: Node = nodeAt(first); node !== endNode;) {
        const following = node.nextSibling!;
        pre.removeChild(node);
        node = following;
      }
      pre.insertBefore(fragment, endNode);
      cursor = after;
    }
    copyThrough({ block: blocks.length, line: 0 });
    flush();
    blocks = next;
    previous = source;
  };
}
