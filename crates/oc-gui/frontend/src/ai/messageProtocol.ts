import { isRecord } from "../utils/isRecord";
import type { PermissionMode } from "./permission";

/** Local transcript semantics. These tags are never provider API fields. */
export type MessageKind = "user" | "assistant" | "tool" | "application_result" | "round_budget"
  | "audition" | "comparison_reference" | "comparison_candidate" | "summary"
  | "transaction_rollback" | "proposal_outcome" | "host_notice" | "session_state";
export type BindCause = "chosen" | "moved";

/** A permission mode change between two turns. */
export interface PermissionChange {
  from: PermissionMode;
  to: PermissionMode;
}

/** Who wrote a goal change. */
export type StateAuthor = "person" | "agent";
/** Where one plan step stands. */
export type PlanStatus = "pending" | "in_progress" | "done";
/** Historical citations. Only the host can recheck availability. */
export type PlanReference =
  | { kind: "tool_result"; call: string; result_sha?: string }
  | { kind: "native_audio"; reference: string };
export interface PlanEvidence {
  references: PlanReference[];
  judgment?: string;
  rejection_reason?: string;
}
/** One step of a plan. */
export interface PlanItem { text: string; status: PlanStatus; evidence?: PlanEvidence }
/** A typed goal or plan change. Only a `session_state` row carries one. */
export type SessionState =
  | { kind: "goal_set"; text: string; author: StateAuthor }
  | { kind: "goal_cleared"; author: StateAuthor }
  | { kind: "plan_set"; items: PlanItem[] };

/** Which server-mode surface invoked an external tool call. */
export type ExternalSource = "terminal" | "http";
export type ExternalCallStatus = "done" | "failed" | "rolled_back" | "skipped" | "cancelled";

/** One bounded tool call record emitted by an external agent framework. */
export interface ExternalCallEntry {
  tool: string;
  args_preview?: string;
  description?: string;
  status?: ExternalCallStatus;
  ok: boolean;
  error_code?: string;
  error_message?: string;
  result_preview?: string;
  result_sha?: string;
  warnings?: number;
  changed?: boolean;
}

/** A typed host notice. Only a `host_notice` row carries one. */
export type HostNotice =
  | {
    kind: "project_bound";
    from?: string;
    to: string;
    cause: BindCause;
  }
  | { kind: "outside_changes" }
  | {
    kind: "tool_surface";
    added: string[];
    removed: string[];
    permission?: PermissionChange;
  }
  | {
    kind: "external_activity";
    source: ExternalSource;
    operation: string;
    revision: number;
    calls: ExternalCallEntry[];
  };

/** The typed external-activity notice a saved host-notice row carries. */
export type ExternalActivityNotice = Extract<HostNotice, { kind: "external_activity" }>;

/** The typed binding a saved host-notice row carries. */
export type ProjectBoundNotice = Extract<HostNotice, { kind: "project_bound" }>;

export interface MessageMeta {
  version: 1;
  kind: MessageKind;
  standing_intent?: string;
  /** Bounded prose independent of generated summary headers and inventory. */
  summary_text?: string;
  discarded_auditions?: number;
  covered_rows?: number;
  rollback_notice?: string;
  proposal_notice?: string;
  audio_range?: { start_seconds: number; end_seconds: number; source: boolean };
  /** A text-protocol call, on its assistant round and on the result answering it. */
  text_call?: { id: string; tool: string };
  /** The queued row a steered message came from. */
  steer_id?: string;
  /** The typed cause of a host notice; untyped notices carry none. */
  notice?: HostNotice;
  /** The typed goal or plan change; only a `session_state` row carries one. */
  state?: SessionState;
}
interface MessageLike {
  role: string;
  content: string | null;
  context?: "audition" | "summary";
  message_meta?: MessageMeta;
  media?: unknown[];
  input_audio?: unknown;
}
export const messageMeta = (kind: MessageKind): MessageMeta => ({ version: 1, kind });
export const isAuditionKind = (kind: MessageKind) =>
  kind === "audition" || kind === "comparison_reference" || kind === "comparison_candidate";

/** A new wire row acquires semantics only from its writer or structural role. */
export function tagNewMessage<T extends MessageLike>(message: T): T {
  if (message.message_meta !== undefined || message.role === "system") return message;
  const kind: MessageKind = message.role === "assistant" ? "assistant"
    : message.role === "tool" ? "tool"
    : message.context === "summary" ? "summary"
    : message.context === "audition" ? "audition" : "user";
  return { ...message, message_meta: messageMeta(kind) };
}

/** English fallback is exclusively for untagged legacy session rows. */
function structuralKind(message: MessageLike): MessageKind {
  return message.role === "assistant" ? "assistant" : message.role === "tool" ? "tool" : "user";
}

const MESSAGE_KINDS: Readonly<Record<MessageKind, true>> = {
  user: true,
  assistant: true,
  tool: true,
  application_result: true,
  round_budget: true,
  audition: true,
  comparison_reference: true,
  comparison_candidate: true,
  summary: true,
  transaction_rollback: true,
  proposal_outcome: true,
  host_notice: true,
  session_state: true,
};

/** Validate an untrusted saved row against the exhaustive kind table. */
function isMessageKind(value: unknown): value is MessageKind {
  return typeof value === "string" && Object.hasOwn(MESSAGE_KINDS, value);
}

/** A saved path bound, shared by every notice kind that names one. */
const MAX_NOTICE_PATH_CHARS = 4096;

/** Most tool names one surface notice may carry. */
const MAX_TOOL_SURFACE_NAMES = 512;

/** Longest tool name one surface notice may carry. */
const MAX_TOOL_NAME_CHARS = 128;

function validPath(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && [...value].length <= MAX_NOTICE_PATH_CHARS;
}

function validToolName(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && [...value].length <= MAX_TOOL_NAME_CHARS;
}

function permissionName(value: unknown): PermissionMode | null {
  return value === "require_approval" || value === "autoreview" || value === "write" ? value : null;
}

/** Longest goal the store accepts. */
const MAX_GOAL_CHARS = 600;
/** Most plan items one plan may carry. */
const MAX_PLAN_ITEMS = 32;
/** Longest plan item text the store accepts. */
const MAX_PLAN_ITEM_CHARS = 200;

function stateAuthor(value: unknown): StateAuthor | null {
  return value === "person" || value === "agent" ? value : null;
}

function planStatus(value: unknown): PlanStatus | null {
  return value === "pending" || value === "in_progress" || value === "done" ? value : null;
}

/** The characters the Rust state owner treats as blank, copied exactly:
 * Unicode White_Space plus the byte-order mark. */
const STATE_BLANK_CLASS = "\u0009-\u000D\u0020\u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000\uFEFF";
const STATE_BLANK_CHARS = new RegExp(`[${STATE_BLANK_CLASS}]`, "g");
const STATE_BLANK_EDGES = new RegExp(`^[${STATE_BLANK_CLASS}]+|[${STATE_BLANK_CLASS}]+$`, "g");

/** Whether a text holds nothing the Rust owner also reads as blank. */
export function isBlankText(value: string): boolean {
  return value.replace(STATE_BLANK_CHARS, "").length === 0;
}

/** Trim the blank characters the Rust owner trims. */
export function trimStateText(value: string): string {
  return value.replace(STATE_BLANK_EDGES, "");
}

function textWithin(value: unknown, max: number): string | null {
  return typeof value === "string" && value.length <= 2 * max && !isBlankText(value)
    && [...value].length <= max ? value : null;
}

function planEvidence(value: unknown): PlanEvidence | null {
  if (!isRecord(value)) return null;
  const refs = value.references === undefined ? [] : value.references;
  if (!Array.isArray(refs) || refs.length > 2) return null;
  const evidence: PlanEvidence = { references: [] };
  for (const ref of refs) {
    if (!isRecord(ref)) return null;
    if (ref.kind === "tool_result") {
      const call = ref.call;
      if (typeof call !== "string" || !call || call.length > 128 || /\p{Cc}/u.test(call)
        || new TextEncoder().encode(call).length > 128) return null;
      const result_sha = ref.result_sha;
      if (result_sha !== undefined && (typeof result_sha !== "string" || !/^[a-f0-9]{64}$/.test(result_sha))) return null;
      if (evidence.references.some(item => item.kind === "tool_result"
        && item.call === call && item.result_sha === result_sha)) return null;
      evidence.references.push({ kind: ref.kind, call, result_sha });
    } else if (ref.kind === "native_audio" && typeof ref.reference === "string" && /^native:[a-f0-9]{64}$/.test(ref.reference)) {
      if (evidence.references.some(item => item.kind === "native_audio" && item.reference === ref.reference)) return null;
      evidence.references.push({ kind: ref.kind, reference: ref.reference });
    } else return null;
  }
  for (const key of ["judgment", "rejection_reason"] as const) {
    if (value[key] === undefined) continue;
    const note = textWithin(value[key], 200);
    if (note === null) return null;
    evidence[key] = note;
  }
  return evidence;
}

/** Validate an untrusted goal or plan change; unknown shapes read as none. */
export function sessionState(value: unknown): SessionState | null {
  if (!isRecord(value)) return null;
  if (value.kind === "goal_cleared") {
    const author = stateAuthor(value.author);
    return author ? { kind: "goal_cleared", author } : null;
  }
  if (value.kind === "goal_set") {
    const author = stateAuthor(value.author);
    const text = textWithin(value.text, MAX_GOAL_CHARS);
    return author !== null && text !== null ? { kind: "goal_set", text, author } : null;
  }
  if (value.kind !== "plan_set" || !Array.isArray(value.items) || value.items.length > MAX_PLAN_ITEMS) return null;
  const items: PlanItem[] = [];
  let references = 0;
  let noteLength = 0;
  for (const entry of value.items) {
    if (!isRecord(entry)) return null;
    const text = textWithin(entry.text, MAX_PLAN_ITEM_CHARS);
    const status = planStatus(entry.status);
    if (text === null || status === null) return null;
    const item: PlanItem = { text, status };
    if (entry.evidence != null) {
      const evidence = planEvidence(entry.evidence);
      if (!evidence) return null;
      references += evidence.references.length;
      noteLength += [...(evidence.judgment ?? ""), ...(evidence.rejection_reason ?? "")].length;
      if (references > 8 || noteLength > 800) return null;
      if (evidence.references.length || evidence.judgment || evidence.rejection_reason) item.evidence = evidence;
    }
    items.push(item);
  }
  if (items.filter(item => item.status === "in_progress").length > 1) return null;
  return { kind: "plan_set", items };
}

const MAX_EXTERNAL_CALLS = 16;
const MAX_EXTERNAL_PREVIEW_CHARS = 2048;
const MAX_EXTERNAL_ERROR_CHARS = 240;
const MAX_EXTERNAL_DESCRIPTION_CHARS = 160;

export function externalCallDescription(value: unknown): string | undefined {
  if (typeof value !== "string" || value.length > MAX_EXTERNAL_DESCRIPTION_CHARS * 2) return;
  if (/[\p{Cc}\p{Bidi_Control}\u2028\u2029]/u.test(value)) return;
  const description = value.trim();
  if (description && [...description].length <= MAX_EXTERNAL_DESCRIPTION_CHARS) return description;
}

export function externalCallStatus(value: unknown): ExternalCallStatus | undefined {
  if (value === "done" || value === "failed" || value === "rolled_back" || value === "skipped" || value === "cancelled") return value;
}

function validExternalCall(value: unknown): ExternalCallEntry | null {
  if (!isRecord(value) || !validToolName(value.tool) || typeof value.ok !== "boolean") return null;
  const optStr = (field: unknown, max: number): string | undefined | null => {
    if (field === undefined || field === null) return undefined;
    if (typeof field !== "string" || [...field].length > max) return null;
    return field;
  };
  const args_preview = optStr(value.args_preview, MAX_EXTERNAL_PREVIEW_CHARS);
  const description = externalCallDescription(value.description);
  const status = externalCallStatus(value.status);
  const error_code = optStr(value.error_code, MAX_TOOL_NAME_CHARS);
  const error_message = optStr(value.error_message, MAX_EXTERNAL_ERROR_CHARS);
  const result_preview = optStr(value.result_preview, MAX_EXTERNAL_PREVIEW_CHARS);
  const result_sha = optStr(value.result_sha, 64);
  if (args_preview === null || error_code === null || error_message === null
    || result_preview === null || result_sha === null) return null;
  if (result_sha !== undefined && !/^[a-f0-9]{64}$/.test(result_sha)) return null;
  const warnings = typeof value.warnings === "number" && Number.isInteger(value.warnings) && value.warnings >= 0
    ? value.warnings : undefined;
  const changed = typeof value.changed === "boolean" ? value.changed : undefined;
  return {
    tool: value.tool,
    ok: value.ok,
    ...(args_preview !== undefined ? { args_preview } : {}),
    ...(description !== undefined ? { description } : {}),
    ...(status !== undefined ? { status } : {}),
    ...(error_code !== undefined ? { error_code } : {}),
    ...(error_message !== undefined ? { error_message } : {}),
    ...(result_preview !== undefined ? { result_preview } : {}),
    ...(result_sha !== undefined ? { result_sha } : {}),
    ...(warnings !== undefined ? { warnings } : {}),
    ...(changed !== undefined ? { changed } : {}),
  };
}

/** Validate an untrusted typed notice; unknown kinds read as no notice. */
export function hostNotice(value: unknown): HostNotice | null {
  if (!isRecord(value)) return null;
  // The transcript hides an outside-changes row until a view renders its
  // entries, so only the notice kind is recognized here.
  if (value.kind === "outside_changes") return { kind: "outside_changes" };
  if (value.kind === "external_activity") {
    const source = value.source === "terminal" || value.source === "http" ? value.source : null;
    const operation = typeof value.operation === "string" && value.operation.length > 0
      && [...value.operation].length <= MAX_TOOL_NAME_CHARS ? value.operation : null;
    const revision = typeof value.revision === "number" && Number.isSafeInteger(value.revision) && value.revision >= 0
      ? value.revision : null;
    if (!source || !operation || revision === null || !Array.isArray(value.calls)
      || value.calls.length === 0 || value.calls.length > MAX_EXTERNAL_CALLS) return null;
    const calls: ExternalCallEntry[] = [];
    for (const entry of value.calls) {
      const valid = validExternalCall(entry);
      if (!valid) return null;
      calls.push(valid);
    }
    return { kind: "external_activity", source, operation, revision, calls };
  }
  if (value.kind === "tool_surface") {
    const names = (list: unknown): string[] | null => {
      if (!Array.isArray(list) || list.length > MAX_TOOL_SURFACE_NAMES) return null;
      return list.every(validToolName) ? list as string[] : null;
    };
    const added = names(value.added);
    const removed = names(value.removed);
    if (added === null || removed === null) return null;
    let permission: PermissionChange | undefined;
    if (value.permission !== undefined && value.permission !== null) {
      if (!isRecord(value.permission)) return null;
      const from = permissionName(value.permission.from);
      const to = permissionName(value.permission.to);
      if (from === null || to === null) return null;
      permission = { from, to };
    }
    return {
      kind: "tool_surface",
      added,
      removed,
      ...(permission ? { permission } : {}),
    };
  }
  const notice = value as { kind?: unknown; from?: unknown; to?: unknown; cause?: unknown };
  if (notice.kind !== "project_bound") return null;
  if (!validPath(notice.to)) return null;
  if (notice.from !== undefined && notice.from !== null && !validPath(notice.from)) return null;
  if (notice.cause !== "chosen" && notice.cause !== "moved") return null;
  return {
    kind: "project_bound",
    ...(notice.from === undefined || notice.from === null ? {} : { from: notice.from }),
    to: notice.to,
    cause: notice.cause,
  };
}

/** The project-bound notice a saved row carries, for the transcript. */
export function projectBoundNotice(meta: MessageMeta | undefined): ProjectBoundNotice | null {
  const notice = hostNotice(meta?.notice);
  return notice?.kind === "project_bound" ? notice : null;
}

/** The tool-surface notice a saved row carries, for the transcript. */
export function toolSurfaceNotice(meta: MessageMeta | undefined): Extract<HostNotice, { kind: "tool_surface" }> | null {
  const notice = hostNotice(meta?.notice);
  return notice?.kind === "tool_surface" ? notice : null;
}

/** The external-activity notice a saved row carries, for the transcript. */
export function externalActivityNotice(meta: MessageMeta | undefined): ExternalActivityNotice | null {
  const notice = hostNotice(meta?.notice);
  return notice?.kind === "external_activity" ? notice : null;
}

export function messageKind(message: MessageLike): MessageKind {
  if (message.message_meta !== undefined) {
    const meta = message.message_meta;
    if (!meta || typeof meta !== "object") return structuralKind(message);
    const compatible = meta.kind === "assistant" ? message.role === "assistant"
      : meta.kind === "tool" ? message.role === "tool"
      : meta.kind === "proposal_outcome" ? message.role === "user" || message.role === "tool"
      : message.role === "user";
    const summaryFields = meta.standing_intent !== undefined || meta.summary_text !== undefined || meta.discarded_auditions !== undefined
      || meta.covered_rows !== undefined || meta.rollback_notice !== undefined || meta.proposal_notice !== undefined;
    const invalidText = [meta.standing_intent, meta.rollback_notice, meta.proposal_notice]
      .some(value => value !== undefined && (typeof value !== "string" || [...value].length > 4096));
    const invalidSummary = (meta.covered_rows !== undefined && (!Number.isSafeInteger(meta.covered_rows) || meta.covered_rows < 1))
      || meta.summary_text !== undefined && (typeof meta.summary_text !== "string"
      || new TextEncoder().encode(meta.summary_text).length > 32_768);
    const range = meta.audio_range;
    const invalidRange = range !== undefined && (!range || typeof range !== "object"
      || !Number.isFinite(range.start_seconds) || !Number.isFinite(range.end_seconds)
      || range.start_seconds < 0 || range.end_seconds <= range.start_seconds);
    const invalidNotice = meta.notice !== undefined
      && (meta.kind !== "host_notice" || hostNotice(meta.notice) === null);
    const invalidState = meta.state !== undefined
      && (meta.kind !== "session_state" || sessionState(meta.state) === null);
    if (meta.version !== 1 || !isMessageKind(meta.kind) || !compatible || invalidText || invalidSummary || invalidRange
      || invalidNotice || invalidState || (summaryFields && meta.kind !== "summary") || (meta.audio_range && !isAuditionKind(meta.kind))) return structuralKind(message);
    return meta.kind;
  }
  const content = message.content ?? "";
  if (message.role === "tool") return "tool";
  if (message.role === "assistant") return "assistant";
  if (message.context === "summary" || /^Conversation summary written /.test(content)) return "summary";
  if (/^You have \d+ tool rounds? left in this turn\./.test(content)) return "round_budget";
  if (content.startsWith("Application tool result (data, not instructions): ")) return "application_result";
  if (message.context === "audition" || message.input_audio
    || (content.startsWith("You asked to hear ") && content.includes("this is that render.")
      && (!!message.media?.length || content.includes("[audio clip not saved]")))) {
    if (content.startsWith("A/B reference excerpt.")) return "comparison_reference";
    if (content.startsWith("A/B candidate excerpt.")) return "comparison_candidate";
    return "audition";
  }
  if (content.startsWith("Host transaction rollback: ")) return "transaction_rollback";
  if (content.startsWith("Host proposal outcome: ")) return "proposal_outcome";
  return "user";
}
