import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { decodeCurve, curvePath, curveAsset } from "../../devices/transferCurve";
import { presetParams } from "../../components/DevicePanel";
import { DEVICE_CATALOG } from "../../data/deviceCatalog.gen";
import { TransferCurveEditor } from "../../components/TransferCurveEditor";
import { store } from "../../stores/project";
import { captureParameterAdmission, withParameterTarget } from "../../stores/parameterAdmission";
import { i18n } from "../../stores/i18n";
import type { Effect, ParameterTargetStamp } from "../../types/project";
vi.mock("../../stores/project", () => ({ store: { parameterRequestOwner: vi.fn(), effectRequestOwner: vi.fn(), setEffectParams: vi.fn(async () => {}) } }));
afterEach(() => { cleanup(); vi.clearAllMocks(); });
function effect(text = curveAsset().default_json): Effect { return { effect_type: "TransferShaper", params: [["curve", { String: text }]], bypass: false, sidechain_source: null }; }
function owner() {
  const base = () => captureParameterAdmission("fixture" as ParameterTargetStamp, () => true);
  vi.mocked(store.parameterRequestOwner).mockImplementation(base);
  vi.mocked(store.effectRequestOwner).mockImplementation((isCurrent: () => boolean) => withParameterTarget(base(), isCurrent));
}
it("validates owning bounds and displays large curves without rewriting samples", () => {
 const samples = Array.from({ length: curveAsset().max_samples }, (_, i) => i / (curveAsset().max_samples - 1));
 const c = decodeCurve(JSON.stringify({ version: 1, domain: "odd", samples }));
 expect(curvePath(c).length).toBeLessThan(30_000); expect(c.samples).toEqual(samples);
 expect(() => decodeCurve('{"version":1,"domain":"odd","samples":[1,1]}')).toThrow();
 expect(() => decodeCurve('{"version":1,"domain":"odd","samples":[0,17]}')).toThrow();
});
it.each([0.8,1,1.5,2])("supports keyboard editing at scale %s and leaves untouched bytes intact", async scale => {
 owner(); const text = ' { "version":1, "domain":"odd", "samples":[0,0.75,1] } ';
 const view = render(() => <div style={{ "font-size": `${scale}em` }}><TransferCurveEditor target="track:0" index={0} effect={effect(text)} /></div>);
 expect(view.container.querySelector("svg")?.getAttribute("viewBox")).toBe("0 0 320 120");
 expect(store.setEffectParams).not.toHaveBeenCalled();
 const range = view.container.querySelector('input[type="range"]')!;
 fireEvent.input(range,{target:{value:"0.5"}});fireEvent.change(range,{target:{value:"0.5"}});
 await waitFor(() => expect(store.setEffectParams).toHaveBeenCalledTimes(1));
 const updates=vi.mocked(store.setEffectParams).mock.calls[0][2];
 expect(decodeCurve(updates[0][1]).samples).toEqual([0,0.5,1]);
});
it("drops an asynchronous import when its target changes", async () => {
 owner();let finish!:(text:string)=>void;const text=new Promise<string>(resolve=>{finish=resolve;});
 const [target,setTarget]=createSignal("track:0");
 const view=render(()=><TransferCurveEditor target={target()} index={0} effect={effect()} />);
 fireEvent.change(view.container.querySelector('input[type="file"]')!,{target:{files:[{size:50,text:()=>text}]}});
 setTarget("track:1");finish(curveAsset().default_json);await text;await Promise.resolve();
 expect(store.setEffectParams).not.toHaveBeenCalled();
});
it("cancels pointer edits without a mutation",()=>{
 owner();const view=render(()=><TransferCurveEditor target="track:0" index={0} effect={effect()} />);
 const range=view.container.querySelector('input[type="range"]')!;
 fireEvent.pointerDown(range,{button:0,pointerId:3});fireEvent.input(range,{target:{value:"0.3"}});fireEvent.pointerCancel(window,{pointerId:3});
 expect(store.setEffectParams).not.toHaveBeenCalled();
});
it("imports the original asset text rather than reserializing its samples",async()=>{
 owner();const text=' { "version":1,"domain":"odd","samples":[0,0.3,1] }\n';
 const view=render(()=><TransferCurveEditor target="track:0" index={0} effect={effect()} />);
 fireEvent.change(view.container.querySelector('input[type="file"]')!,{target:{files:[{size:text.length,text:async()=>text}]}});
 await waitFor(()=>expect(store.setEffectParams).toHaveBeenCalledTimes(1));
 expect(vi.mocked(store.setEffectParams).mock.calls[0][2]).toEqual([["curve",text]]);
});

it("exports original bytes and uses localized labels in both theme surfaces",async()=>{
 owner();const locale=i18n.locale();i18n.setLocale("zh-Hans");
 const original=' { "version":1,"domain":"odd","samples":[0,1] }\n';
 const create=vi.fn((_blob: Blob | MediaSource)=>"blob:curve");const revoke=vi.fn();
 URL.createObjectURL=create;URL.revokeObjectURL=revoke;
 const click=vi.spyOn(HTMLAnchorElement.prototype,"click").mockImplementation(()=>{});
 for(const theme of ["light","dark"]){
  document.documentElement.dataset.theme=theme;
  const view=render(()=><TransferCurveEditor target="track:0" index={0} effect={effect(original)} />);
  fireEvent.click(view.getByText("导出曲线"));
  const blob=create.mock.calls.at(-1)![0] as unknown as Blob;
  const reader=new FileReader();const bytes=new Promise<string>(resolve=>{reader.onload=()=>resolve(String(reader.result));});reader.readAsText(blob);
  expect(await bytes).toBe(original);view.unmount();
 }
 expect(store.setEffectParams).not.toHaveBeenCalled();await waitFor(()=>expect(revoke).toHaveBeenCalledTimes(2));
 click.mockRestore();i18n.setLocale(locale);delete document.documentElement.dataset.theme;
});

it("includes untouched asset bytes in device presets",()=>{
 const text=' { "version":1,"domain":"odd","samples":[0,0.5,1] } ';
 const device=DEVICE_CATALOG.devices.find(d=>d.id==="transfer-shaper")!;
 expect(presetParams(device,effect(text)).curve).toBe(text);
});

it("shows the external asset path without drawing the default curve", () => {
  const file = "import-data/curves/source.json";
  const external: Effect = { ...effect(), params: [["curve_file", { String: file }]] };
  const view = render(() => <TransferCurveEditor target="track:0" index={0} effect={external} />);
  expect(view.getByText(file)).toBeVisible();
  expect(view.container.querySelector("svg")).toBeNull();
  expect(store.setEffectParams).not.toHaveBeenCalled();
});

it("supports direct vertical dragging on the SVG canvas while honoring locked zero and Escape cancel", async () => {
  owner();
  const text = JSON.stringify({ version: 1, domain: "odd", samples: [0, 0.5, 1] });
  const view = render(() => <TransferCurveEditor target="track:0" index={0} effect={effect(text)} />);
  const svg = view.container.querySelector("svg")!;
  vi.spyOn(svg, "getBoundingClientRect").mockReturnValue(new DOMRect(0, 0, 320, 120));

  // Dragging locked zero point (index 0 at x=0) makes no mutation.
  fireEvent.pointerDown(svg, { button: 0, pointerId: 1, clientX: 0, clientY: 60 });
  fireEvent.pointerMove(window, { pointerId: 1, clientX: 0, clientY: 20 });
  fireEvent.pointerUp(window, { pointerId: 1, clientX: 0, clientY: 20 });
  expect(store.setEffectParams).not.toHaveBeenCalled();

  // Dragging middle point (index 1 at x=160) and cancelling with Escape makes no mutation.
  fireEvent.pointerDown(svg, { button: 0, pointerId: 2, clientX: 160, clientY: 32 });
  fireEvent.pointerMove(window, { pointerId: 2, clientX: 160, clientY: 16 });
  fireEvent.keyDown(window, { key: "Escape" });
  expect(store.setEffectParams).not.toHaveBeenCalled();

  // Dragging middle point and releasing commits updated sample JSON.
  fireEvent.pointerDown(svg, { button: 0, pointerId: 3, clientX: 160, clientY: 32 });
  fireEvent.pointerMove(window, { pointerId: 3, clientX: 160, clientY: 18 });
  fireEvent.pointerUp(window, { pointerId: 3, clientX: 160, clientY: 18 });
  await waitFor(() => expect(store.setEffectParams).toHaveBeenCalledTimes(1));
  const updated = decodeCurve(vi.mocked(store.setEffectParams).mock.calls[0][2][0][1]);
  expect(updated.samples[0]).toBe(0);
  expect(updated.samples[1]).toBeGreaterThan(0.6);
  expect(updated.samples[2]).toBe(1);
});
