import { Show, type JSX } from "solid-js";
import { store } from "../stores/project";
import { Brand } from "./Brand";
import { Toolbar } from "./Toolbar";
import { ClipTimeline } from "./ClipTimeline";
import { Timeline } from "./Timeline";

/** Both the editor and a movie mount the actual ruler, toolbar and track rows. */
export function ArrangementHeader(props: { layer: (element: HTMLDivElement) => void; children?: JSX.Element }) {
  return <>
    <Brand />
    <div class="clip-cursor-layer" ref={props.layer} />
    {props.children}
    <Toolbar />
  </>;
}

export function Arrangement(props: { cursorLayer: HTMLElement; recordingSeconds?: number }) {
  return <Show when={store.authored()} fallback={<Timeline recordingSeconds={props.recordingSeconds} />}>
    <ClipTimeline cursorLayer={props.cursorLayer} recordingSeconds={props.recordingSeconds} />
  </Show>;
}
