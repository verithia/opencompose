import type { ClipRowPlacement } from "../utils/clipRows";

export type ClipKind = ClipRowPlacement["kind"] | "provider";

const paths: Record<ClipKind, string> = {
  notes: "M6 11.5V4l7-1.5V10M6 11.5a2 1.4 0 1 1-4 0 2 1.4 0 1 1 4 0m7-1.5a2 1.4 0 1 1-4 0 2 1.4 0 1 1 4 0",
  sample: "M2 7v2m3-4v6m3-9v12m3-10v8m3-5v2",
  automation: "m4.2 10.8 2.6-4m2.5-1.4 2.4-.9M4.5 12a1.5 1.5 0 1 1-3 0 1.5 1.5 0 1 1 3 0m5-6.5a1.5 1.5 0 1 1-3 0 1.5 1.5 0 1 1 3 0m5-2a1.5 1.5 0 1 1-3 0 1.5 1.5 0 1 1 3 0",
  provider: "M2.5 5.5 4 3h8l1.5 2.5V13H2.5ZM2.5 5.5h11M6 8a2 2 0 0 0 4 0",
};

export function ClipKindIcon(props: { kind: ClipKind; size?: number }) {
  return <svg width={props.size ?? 14} height={props.size ?? 14} viewBox="0 0 16 16" fill="none"
    stroke="currentColor" stroke-width="1.25" stroke-linejoin="round" stroke-linecap="round"
    aria-hidden="true" data-clip-kind={props.kind}>
    <path d={paths[props.kind]} />
  </svg>;
}
