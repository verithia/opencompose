import { afterEach, expect, it } from "vitest";
import { cleanup, render } from "@solidjs/testing-library";
import { invokeMock, makeSnapshot } from "../setup";
import { store } from "../../stores/project";

afterEach(() => {
  cleanup();
  invokeMock.mockReset();
});

function load() {
  let resolve!: (value: ReturnType<typeof makeSnapshot>) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<ReturnType<typeof makeSnapshot>>((accept, refuse) => {
    resolve = accept;
    reject = refuse;
  });
  invokeMock.mockImplementation(async command => command === "get_project" ? promise : undefined);
  return { resolve, reject, finished: store.initProject() };
}

function mount() {
  const root = render(() => <button disabled={store.documentLoadPending}>Edit</button>);
  return root.getByRole("button");
}

it("enables controls mounted during document load without waiting for another selection", async () => {
  const job = load();
  const edit = mount();
  expect(edit).toBeDisabled();
  job.resolve(makeSnapshot());
  await job.finished;
  expect(edit).toBeEnabled();
});

it("disables mounted controls immediately and restores them when a load fails", async () => {
  const edit = mount();
  expect(edit).toBeEnabled();
  const job = load();
  const disabled = edit.hasAttribute("disabled");
  job.reject(new Error("Unavailable"));
  await job.finished;
  expect(disabled).toBe(true);
  expect(edit).toBeEnabled();
});
