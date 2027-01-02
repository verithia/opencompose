import { Show, createEffect, createMemo, createSignal, onCleanup } from "solid-js";
import type { Effect } from "../types/project";
import { store } from "../stores/project";
import { i18n } from "../stores/i18n";
import { curveAsset, curvePath, decodeCurve, type TransferCurve } from "../devices/transferCurve";
import { isSecondaryClick } from "../stores/gesture";
import { createParameterGesture } from "../utils/parameterGesture";
import { beginPointerDrag } from "../utils/pointerDrag";
import "../styles/transfer-curve.css";

interface TransferCurveProps { target: string; index: number; effect: Effect }

export function TransferCurveEditor(props: TransferCurveProps) {
  const file = () => {
    const value = props.effect.params.find(([name]) => name === "curve_file")?.[1];
    return value && "String" in value ? value.String : undefined;
  };
  return <Show when={file()} fallback={<InlineTransferCurveEditor {...props} />}>
    {path => <section class="transfer-curve" aria-label={i18n.t("curve.title")}>
      <code class="transfer-curve-file">{path()}</code>
    </section>}
  </Show>;
}

function InlineTransferCurveEditor(props: TransferCurveProps) {
  const raw = () => {
    const value = props.effect.params.find(([name]) => name === "curve")?.[1];
    return value && "String" in value ? value.String : curveAsset().default_json;
  };
  const [draft, setDraft] = createSignal<TransferCurve | null>(null);
  const [point, setPoint] = createSignal(1);
  const [error, setError] = createSignal(false);
  let disposed = false;
  let operation = 0;
  let stopCanvasDrag: (() => void) | undefined;
  let suppressClick = false;
  const parsed = createMemo(() => decodeCurve(raw()));
  const curve = () => draft() ?? parsed();
  function capture() {
    const target = props.target, index = props.index, original = raw(), identity = ++operation;
    const owner = store.effectRequestOwner(() => !disposed && operation === identity && props.target === target && props.index === index
      && props.effect.effect_type === "TransferShaper" && raw() === original);
    return { target, index, owner, identity };
  }
  async function commit(text: string, captured = capture()) {
    try {
      decodeCurve(text);
      if (!captured.owner()) return;
      setError(false);
      await store.setEffectParams(captured.target, captured.index, [["curve", text]], captured.owner);
    } catch { if (captured.owner()) setError(true); }
    finally { if (operation === captured.identity) setDraft(null); }
  }
  const gesture = createParameterGesture({
    value: () => curve().samples[point()],
    draft: value => { const c = curve(); const samples = c.samples.slice(); samples[point()] = value; setDraft({ ...c, samples }); },
    clearDraft: () => setDraft(null),
    commit: () => {},
    captureCommit: () => {
      const captured = capture(), selected = point(), base = curve();
      return value => { const samples = base.samples.slice(); samples[selected] = value; void commit(JSON.stringify({ ...base, samples }), captured); };
    },
    surface: () => null, quarter: () => 0,
  });
  onCleanup(() => { disposed = true; stopCanvasDrag?.(); gesture.dispose(); });
  createEffect(() => { raw(); props.target; props.index; stopCanvasDrag?.(); gesture.interrupt(); setPoint(p => Math.min(p, decodeCurve(raw()).samples.length - 1)); });
  const isLockedIndex = (c: TransferCurve, idx: number) =>
    (c.domain === "odd" && idx === 0) || (c.domain === "bipolar" && idx === (c.samples.length - 1) / 2);
  const lockedZero = () => isLockedIndex(curve(), point());
  const selectedMarker = createMemo(() => {
    const c = curve();
    const idx = Math.min(point(), c.samples.length - 1);
    const level = c.samples.reduce((max, value) => Math.max(max, Math.abs(value)), 1);
    return {
      cx: (320 * idx) / Math.max(1, c.samples.length - 1),
      cy: 60 - (c.samples[idx] / level) * 56,
    };
  });
  function canvasPointerDown(event: PointerEvent & { currentTarget: SVGSVGElement }) {
    if (isSecondaryClick(event) || event.button !== 0) return;
    const svg = event.currentTarget;
    const box = svg.getBoundingClientRect();
    if (!box.width || !box.height) return;
    const base = curve();
    const idx = Math.max(0, Math.min(base.samples.length - 1, Math.round(((event.clientX - box.left) / box.width) * (base.samples.length - 1))));
    gesture.interrupt();
    setPoint(idx);
    suppressClick = true;
    if (isLockedIndex(base, idx)) return;
    const captured = capture();
    const maxLevel = curveAsset().max_level;
    const dragScale = base.samples.reduce((max, value) => Math.max(max, Math.abs(value)), 1);
    const startY = event.clientY;
    let moved = false;
    let latestValue = base.samples[idx];
    const valueFromY = (clientY: number) => {
      const svgY = ((clientY - box.top) / box.height) * 120;
      const rawValue = ((60 - svgY) / 56) * dragScale;
      return Math.round(Math.max(-maxLevel, Math.min(maxLevel, rawValue)) * 1000) / 1000;
    };
    stopCanvasDrag = beginPointerDrag({
      element: svg,
      pointerId: event.pointerId,
      cursor: "ns-resize",
      onMove: (_x, clientY) => {
        if (!moved && Math.abs(clientY - startY) < 2) return;
        moved = true;
        latestValue = valueFromY(clientY);
        const samples = base.samples.slice();
        samples[idx] = latestValue;
        setDraft({ ...base, samples });
      },
      onEnd: (committed) => {
        stopCanvasDrag = undefined;
        if (committed && moved) {
          const samples = base.samples.slice();
          samples[idx] = latestValue;
          void commit(JSON.stringify({ ...base, samples }), captured);
        } else {
          setDraft(null);
        }
      },
    });
  }
  async function importFile(file: File | undefined) {
    if (!file) return;
    const captured = capture();
    if (file.size > curveAsset().max_bytes) { setError(true); return; }
    try { const text = await file.text(); if (captured.owner()) await commit(text, captured); }
    catch { if (captured.owner()) setError(true); }
  }
  function exportFile() {
    const url = URL.createObjectURL(new Blob([raw()], { type: "application/json" }));
    const link = document.createElement("a"); link.href = url; link.download = "transfer-curve.json"; link.click();
    setTimeout(() => URL.revokeObjectURL(url), 0);
  }
  return <section class="transfer-curve" aria-label={i18n.t("curve.title")}>
    <div class="transfer-curve-toolbar">
      <span>{i18n.t("curve.title")}</span>
      <label class="transfer-curve-import">{i18n.t("curve.import")}<input type="file" accept=".json,application/json" aria-label={i18n.t("curve.import")}
        onChange={event => { void importFile(event.currentTarget.files?.[0]); event.currentTarget.value = ""; }} /></label>
      <button onClick={exportFile}>{i18n.t("curve.export")}</button>
      <button onClick={() => void commit(curveAsset().default_json)}>{i18n.t("curve.reset")}</button>
    </div>
    <svg viewBox="0 0 320 120" role="img" aria-label={i18n.t("curve.title")}
      onPointerDown={canvasPointerDown}
      onClick={event => {
        if (suppressClick) { suppressClick = false; return; }
        const box = event.currentTarget.getBoundingClientRect();
        if (!box.width) return;
        setPoint(Math.max(0, Math.min(curve().samples.length - 1, Math.round((event.clientX - box.left) / box.width * (curve().samples.length - 1)))));
      }}>
      <path class="transfer-curve-axis" d={curve().domain === "odd" ? "M0 60 H320 M0 0 V120" : "M0 60 H320 M160 0 V120"} />
      <path class="transfer-curve-line" d={curvePath(curve())} />
      <circle class="transfer-curve-selected" cx={selectedMarker().cx} cy={selectedMarker().cy} r="3.5" />
    </svg>
    <div class="transfer-curve-controls">
      <span>{i18n.t(curve().domain === "odd" ? "curve.odd" : "curve.bipolar")}</span>
      <label>{i18n.t("curve.samples")}<input type="number" min="2" max={curveAsset().max_samples} value={curve().samples.length} onChange={event => {
        const count = Number(event.currentTarget.value), c = curve();
        if (!Number.isInteger(count) || count < 2 || count > curveAsset().max_samples) return;
        const samples = Array.from({ length: count }, (_, index) => {
          const at = index / (count - 1) * (c.samples.length - 1), low = Math.floor(at), high = Math.ceil(at);
          return c.samples[low] + (c.samples[high] - c.samples[low]) * (at - low);
        });
        void commit(JSON.stringify({ ...c, samples }));
      }} /></label>
      <label>{i18n.t("curve.point")}<input type="number" min="0" max={curve().samples.length - 1} value={point()}
        onChange={e => { gesture.interrupt(); const value = Number(e.currentTarget.value); if (Number.isInteger(value)) setPoint(Math.max(0, Math.min(curve().samples.length - 1, value))); }} /></label>
      <label>{i18n.t("curve.value")}<input type="range" min={-curveAsset().max_level} max={curveAsset().max_level} step="0.001"
        disabled={lockedZero()} value={curve().samples[point()]} onKeyDown={event => { if (event.key === "Escape") { gesture.interrupt(); event.preventDefault(); event.stopPropagation(); } }} onPointerDown={e => gesture.pointerDown(e)} onPointerCancel={e => gesture.pointerCancel(e)}
        onInput={e => gesture.input(Number(e.currentTarget.value))} onChange={e => gesture.change(Number(e.currentTarget.value))} /></label>
      <output>{curve().samples[point()].toFixed(3)}</output>
    </div>
    {error() && <p role="alert">{i18n.t("curve.invalid")}</p>}
  </section>;
}
