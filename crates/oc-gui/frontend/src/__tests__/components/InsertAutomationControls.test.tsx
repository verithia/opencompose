import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { expect, it } from "vitest";
import { InsertAutomationControls } from "../../components/InsertAutomationControls";
import { invokeMock, makeSnapshot } from "../setup";
import { store } from "../../stores/project";

it("creates a scoped clip from the insert parameter list and closes the session on unmount", async () => {
  const snap = makeSnapshot({ buses: [{ name: "Duck", routes: ["master"], effects: [] }] });
  invokeMock.mockImplementation(async (command, args) => {
    switch (command) {
      case "open_insert_automation_controls":
        expect(args).toMatchObject({ owner: "bus:Duck", index: 2, editor: false });
        return { session: 42, controls: [{ id: 7, title: "Threshold" }], editor_open: false };
      case "create_insert_automation_clip":
        expect(args).toMatchObject({ request: { session: 42, parameter: 7,
          range: { start: { bar: 1, beat: 1, subdivision: 0 }, end: { bar: 2, beat: 1, subdivision: 0 } } } });
        return { ...snap, revision: 1 };
      case "close_insert_automation_editor": return null;
      default: return snap;
    }
  });
  await store.initProject();
  const view = render(() => <InsertAutomationControls owner="bus:Duck" index={2} plugin="vst3.fixture" />);
  fireEvent.click(screen.getByRole("button", { name: "List automation parameters" }));
  fireEvent.change(await screen.findByRole("combobox", { name: "Automation parameter" }), { target: { value: "7" } });
  fireEvent.click(screen.getByRole("button", { name: "Create automation clip" }));
  await waitFor(() => expect(store.projectRevision).toBe(1));
  view.unmount();
  await waitFor(() => expect(invokeMock).toHaveBeenCalledWith("close_insert_automation_editor", { session: 42 }));
});

it("discards a touched insert control when its native editor closes", async () => {
  const snap = makeSnapshot({ buses: [{ name: "Duck", routes: ["master"], effects: [] }] });
  let status: { editor_open: boolean; touch?: { generation: number; parameter_id: number } } =
    { editor_open: true, touch: { generation: 1, parameter_id: 7 } };
  invokeMock.mockImplementation(async command => {
    if (command === "open_insert_automation_controls")
      return { session: 43, controls: [{ id: 7, title: "Threshold" }], editor_open: true, has_editor: true };
    if (command === "poll_insert_automation_editor") return status;
    if (command === "close_insert_automation_editor") return;
    return snap;
  });
  await store.initProject();
  const view = render(() => <InsertAutomationControls owner="bus:Duck" index={2} plugin="vst3.fixture" />);
  fireEvent.click(screen.getByRole("button", { name: "Open plug-in editor" }));
  fireEvent.click(await screen.findByRole("button", { name: "Pick parameter" }));
  await screen.findByRole("button", { name: "Cancel selection" });
  expect(screen.queryByRole("button", { name: "Create automation clip" })).toBeNull();
  status = { editor_open: true, touch: { generation: 2, parameter_id: 7 } };
  expect(await screen.findByRole("button", { name: "Create automation clip" })).toBeEnabled();
  status = { editor_open: false };
  await waitFor(() => expect(screen.queryByRole("button", { name: "Create automation clip" })).toBeNull());
  view.unmount();
  expect(invokeMock).toHaveBeenCalledWith("close_insert_automation_editor", { session: 43 });
});
