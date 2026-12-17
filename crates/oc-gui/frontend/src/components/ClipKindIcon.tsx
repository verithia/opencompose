import type { ClipRowPlacement } from "../utils/clipRows";

export type ClipKind = ClipRowPlacement["kind"] | "provider";

const paths: Record<ClipKind, string> = {
  notes: "M5 3.8 16.5 1.5v12.1c0 3.3-6.5 4.1-6.5.8 0-1.9 2.7-3.2 4.6-2.5V6L7 7.5v8c0 3.3-6.5 4.1-6.5.8 0-1.9 2.7-3.2 4.5-2.5Z",
  sample: "M1 10h2l1.5-4 2 12 2.5-16 2.5 12 2-7 2 5 1.5-2h2",
  automation: "M5 15C11 15 9 5 15 5M5 15a2 2 0 1 1-4 0 2 2 0 1 1 4 0M19 5a2 2 0 1 1-4 0 2 2 0 1 1 4 0",
  provider: "M2 7 5 4h10l3 3v10H2ZM2 7h16M7 10a3 3 0 0 0 6 0",
};

export function ClipKindIcon(props: { kind: ClipKind; size?: number }) {
  const solid = () => props.kind === "notes";
  return <svg width={props.size ?? 14} height={props.size ?? 14} viewBox="0 0 20 20"
    fill={solid() ? "currentColor" : "none"} stroke={solid() ? "none" : "currentColor"}
    stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round"
    aria-hidden="true" data-clip-kind={props.kind}>
    <path d={paths[props.kind]} />
  </svg>;
}
