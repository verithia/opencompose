import { For, Show } from "solid-js";
import type { SamplerCoverageDiagnostic, SamplerCoverageReport } from "../stores/pluginApi";
import { i18n } from "../stores/i18n";
import { midiNoteName } from "../utils/keyswitches";

export function SamplerCoverageWarnings(props: {
  report: SamplerCoverageReport;
  onLocate?: (item: SamplerCoverageDiagnostic) => void;
  onPage?: (offset?: number) => void;
  busy?: boolean;
}) {
  const t = i18n.t;
  const page = () => props.report.page;
  const next = () => (page()?.offset ?? 0) + (page()?.occurrences.length ?? 0);
  const reason = (item: SamplerCoverageDiagnostic) => {
    const found = item.reason;
    const ranges = item.available_ranges.map(({ min, max }) => min === max ? String(min) : `${min}–${max}`).join(", ");
    if (found.kind === "partial_sequence") {
      return t("samplerCoverage.partial", { covered: found.covered_positions, length: found.cycle_length });
    }
    const key = found.kind === "missing_key" ? "samplerCoverage.key" : "samplerCoverage.velocity";
    return t(key) + (ranges ? ` (${ranges})` : "");
  };
  return <details open={props.onPage !== undefined}>
    <summary class="midi-warn-text">{t("samplerCoverage.summary", {
      unmapped: props.report.unmapped_notes, conditional: props.report.partial_sequence_notes,
    })}</summary>
    <For each={page()?.occurrences ?? props.report.diagnostics}>{item =>
      <div class="compatibility-issue">
        <strong>{t("samplerCoverage.note", {
          instrument: item.instrument, preset: item.preset, pitch: midiNoteName(item.note),
          note: item.note, velocity: item.velocity, count: item.count,
        })}</strong>{" "}
        {reason(item)}{" "}
        <Show when={item.entirely_unmapped}>{t("samplerCoverage.all")}</Show>
        <div>
          {item.placement_name && `${item.placement_name} · `}
          {t("samplerCoverage.location", {
            seconds: (item.first.time_samples / props.report.sample_rate).toFixed(3),
            pass: item.first.pass + 1,
          })}
        </div>
        <Show when={props.onLocate}>
          <button class="toolbar-btn text-btn" type="button"
            aria-label={`${t("samplerCoverage.locate")} · ${item.instrument} · ${midiNoteName(item.note)}`}
            onClick={() => props.onLocate?.(item)}>{t("samplerCoverage.locate")}</button>
        </Show>
      </div>}
    </For>
    <Show when={props.onPage}>
      <Show when={page()} fallback={<button class="toolbar-btn text-btn" type="button" disabled={props.busy}
        onClick={() => props.onPage?.(0)}>{t("samplerCoverage.details")}</button>}>
        <button class="toolbar-btn text-btn" type="button" disabled={props.busy}
          onClick={() => props.onPage?.()}>{t("samplerCoverage.overview")}</button>
        <Show when={next() < (page()?.total ?? 0)}>
          <button class="toolbar-btn text-btn" type="button" disabled={props.busy}
            onClick={() => props.onPage?.(next())}>{t("samplerCoverage.next")}</button>
        </Show>
      </Show>
    </Show>
  </details>;
}
