import { invoke, type InvokeArgs } from "@tauri-apps/api/core";
import type { PreviewSnapshot, PreviewState } from "../types/preview";
import type { ProjectSnapshot } from "../types/project";
import type { TransportSnapshot } from "../types/transport";
import type { EditReply } from "./clipReply";
import { captureScoreEditReply, StaleScoreEditReply } from "./project";

export function scoreEdit(command: string, args?: InvokeArgs): Promise<ProjectSnapshot> {
  const expand = captureScoreEditReply();
  return invoke<EditReply>(command, args).then(expand);
}

export async function scoreEditEnvelope<T, Key extends keyof T>(
  key: Key, command: string, args?: InvokeArgs,
): Promise<T> {
  const expand = captureScoreEditReply();
  const reply = await invoke<Omit<T, Key> & Record<Key, EditReply>>(command, args);
  return { ...reply, [key]: await expand(reply[key]) } as T;
}

export async function scoreEditTuple<T>(command: string, args?: InvokeArgs): Promise<[ProjectSnapshot, T]> {
  const expand = captureScoreEditReply();
  const [reply, detail] = await invoke<[EditReply, T]>(command, args);
  return [await expand(reply), detail];
}

export async function scoreEditPreview(command: string, args: InvokeArgs): Promise<PreviewSnapshot> {
  const expand = captureScoreEditReply();
  const { preview, ...reply } = await invoke<EditReply & { preview: PreviewState }>(command, args);
  return Object.assign(await expand(reply), { preview });
}

export async function scoreEditTransport(command: string): Promise<TransportSnapshot> {
  const expand = captureScoreEditReply();
  const { project, ...transport } = await invoke<Omit<TransportSnapshot, "project"> & { project?: EditReply }>(command);
  if (!project) return transport;
  try {
    return { ...transport, project: await expand(project) };
  } catch (error) {
    if (!(error instanceof StaleScoreEditReply)) throw error;
    // The transport still reports the take's completion when its project is already newer.
    return transport;
  }
}
