import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { expect, it } from "vitest";
import { AuthoredMixerInserts } from "../../components/AuthoredMixerInserts";
import { store } from "../../stores/project";
import { invokeMock, makeSnapshot } from "../setup";

it.each([
  { channel: "master", owner: { kind: "master", effect_id: 10 } },
  { channel: "3", owner: { kind: "bus", bus_id: 3, effect_id: 11 } },
])("uses the shared capture command on authored channel $channel", async ({ channel, owner }) => {
  const plugin = { Plugin: "clap:org.opencompose.fixture" };
  const authored = {
    project: {
      tracks: [],
      master: { effects: [{ id: 10, label: "Master room", device: plugin }] },
      buses: [{ id: 3, name: "Duck", effects: [{ id: 11, label: "Bus ducker", device: plugin }] }],
    },
    playback_gap: null,
  };
  const snap = { ...makeSnapshot(), document_start: 4, content_epoch: 1, revision: 1, authored };
  invokeMock.mockImplementation(async (command, args) => {
    switch (command) {
      case "get_project": return snap;
      case "get_undo_state": return { can_undo: true, can_redo: false };
      case "open_insert_automation_controls":
        expect(args).toMatchObject({ authored: { ...owner, base: { document_start: 4, revision: 1 } }, editor: false });
        return { session: 42, controls: [{ id: 7, title: "Threshold" }], editor_open: false };
      case "create_insert_automation_clip":
        expect(args).toMatchObject({ request: { session: 42, parameter: 7 } });
        return { ...snap, content_epoch: 2, revision: 2 };
      case "close_insert_automation_editor": return null;
      default: throw new Error("Unexpected command " + command);
    }
  });

  await store.initProject();
  render(() => <AuthoredMixerInserts />);
  const selector = screen.getByRole("combobox", { name: "Channel" });
  fireEvent.change(selector, { target: { value: channel } });
  expect(selector).toHaveValue(channel);
  screen.getByText(channel === "master" ? "Master room · 1" : "Bus ducker · 1").closest("details")!.open = true;
  fireEvent.click(screen.getByRole("button", { name: "List automation parameters" }));
  fireEvent.change(await screen.findByRole("combobox", { name: "Automation parameter" }), { target: { value: "7" } });
  fireEvent.click(screen.getByRole("button", { name: "Create automation clip" }));
  await waitFor(() => expect(store.documentRevision()).toBe(2));
});
