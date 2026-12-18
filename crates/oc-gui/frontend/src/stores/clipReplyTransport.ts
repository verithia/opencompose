import type { TextEdit } from "./editSubtree";
import { gzipSync, gunzipSync } from "fflate";
import type { ProjectSnapshot } from "../types/project";
import type { EditReply, PlainEditReply } from "./clipReply";

const THRESHOLD = 32 * 1024;
const MAX_RAW_BYTES = 32 * 1024 * 1024;
const MAX_PACKED_BYTES = 8 * 1024 * 1024;
const MAX_BASE64_BYTES = Math.ceil(MAX_PACKED_BYTES / 3) * 4;

type Gzip = { codec: "gzip"; raw_bytes: number; data: string };

/** Keep the document stamp outside the compressed source changes. */
export function packSourceEdits(edits: TextEdit[]): TextEdit[] | Gzip {
  // Bound JSON escaping and UTF-8 expansion before allocating scratch space.
  let units = 0;
  for (const [, , text] of edits) units += text.length;
  if (units + edits.length * 8 < THRESHOLD || units * 6 + edits.length * 40 + 2 > MAX_RAW_BYTES ||
      typeof btoa !== "function") return edits;
  const raw = new TextEncoder().encode(JSON.stringify(edits));
  if (raw.length < THRESHOLD || raw.length > MAX_RAW_BYTES) return edits;
  const bytes = gzipSync(raw, { level: 1, mtime: 0 });
  if (bytes.length > MAX_PACKED_BYTES || Math.ceil(bytes.length / 3) * 4 + 128 >= raw.length) return edits;
  let binary = "";
  for (let i = 0; i < bytes.length; i += 8192) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  }
  return { codec: "gzip", raw_bytes: raw.length, data: btoa(binary) };
}

export type PackedEditReply = Omit<ProjectSnapshot, "project" | "authored" | "dsl_source"> & {
  packed_edit: Gzip;
  project?: never;
  authored?: never;
  dsl_source?: never;
  edit_patch?: never;
};

export function isPackedEditReply(reply: EditReply): reply is PackedEditReply {
  return "packed_edit" in reply;
}

let crcTable: Uint32Array | undefined;

function crc32(bytes: Uint8Array) {
  const table = crcTable ??= Uint32Array.from({ length: 256 }, (_, byte) => {
    let entry = byte;
    for (let bit = 0; bit < 8; bit++) entry = (entry >>> 1) ^ (entry & 1 ? 0xedb88320 : 0);
    return entry;
  });
  let crc = 0xffffffff;
  for (let i = 0; i < bytes.length; i++) crc = (crc >>> 8) ^ table[(crc ^ bytes[i]) & 0xff];
  return (crc ^ 0xffffffff) >>> 0;
}

function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function validPayload(value: unknown): value is Pick<PlainEditReply, "project" | "authored" | "dsl_source" | "edit_patch" | "clip_solo_tracks"> {
  if (!object(value) || typeof value.dsl_source !== "string" || !object(value.project) ||
      !object(value.project.properties) || !object(value.edit_patch) ||
      !object(value.edit_patch.base) || !object(value.edit_patch.score)) return false;
  if (value.clip_solo_tracks !== undefined && (!Array.isArray(value.clip_solo_tracks) ||
      !value.clip_solo_tracks.every(id => Number.isSafeInteger(id) && id >= 0))) return false;
  return value.authored === undefined || object(value.authored) && object(value.authored.project);
}

/** Decode only the body. Admission stamps stay outside the compressed payload. */
export function unpackEditReply(reply: EditReply): PlainEditReply | undefined {
  if (!isPackedEditReply(reply)) return reply;
  const { packed_edit: packed, ...header } = reply;
  if (!object(packed) || packed.codec !== "gzip" || typeof packed.data !== "string" ||
      !Number.isSafeInteger(packed.raw_bytes) || packed.raw_bytes < THRESHOLD || packed.raw_bytes > MAX_RAW_BYTES ||
      packed.data.length > MAX_BASE64_BYTES || packed.data.length % 4 !== 0 ||
      /[^A-Za-z0-9+/=]/.test(packed.data) || typeof atob !== "function") return;
  try {
    const decoded = atob(packed.data);
    if (decoded.length < 18 || decoded.length > MAX_PACKED_BYTES) return;
    const bytes = new Uint8Array(decoded.length);
    for (let i = 0; i < decoded.length; i++) bytes[i] = decoded.charCodeAt(i);
    // The desktop encoder emits a single member with no optional gzip headers.
    if (bytes[0] !== 31 || bytes[1] !== 139 || bytes[2] !== 8 || bytes[3] !== 0) return;
    const trailer = new DataView(bytes.buffer, bytes.byteOffset + bytes.length - 8, 8);
    if (trailer.getUint32(4, true) !== packed.raw_bytes) return;
    // One extra byte distinguishes an exact result from an overflowing fixed buffer.
    const raw = gunzipSync(bytes, { out: new Uint8Array(packed.raw_bytes + 1) });
    if (raw.length !== packed.raw_bytes || crc32(raw) !== trailer.getUint32(0, true)) return;
    const payload: unknown = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(raw));
    if (!validPayload(payload)) return;
    const { project, authored, dsl_source, edit_patch } = payload;
    return { ...header, project, authored, dsl_source, edit_patch,
      ...(payload.clip_solo_tracks && { clip_solo_tracks: payload.clip_solo_tracks }) };
  } catch {
    return undefined;
  }
}
