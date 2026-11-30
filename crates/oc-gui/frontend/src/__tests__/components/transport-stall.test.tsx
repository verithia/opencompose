/**
 * While a plug-in start holds the app's main thread, transport requests wait
 * unanswered. The status time keeps following the playhead, and the poll
 * keeps one request outstanding instead of a queue answered all at once.
 */
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, render, waitFor } from "@solidjs/testing-library";
import { invokeMock, makeSnapshot, TRANSPORT_PLAYING } from "../setup";
import App from "../../App";
import { store } from "../../stores/project";

let held = false;
let transportRequests = 0;

beforeEach(() => {
  held = false;
  transportRequests = 0;
  invokeMock.mockReset();
  invokeMock.mockImplementation(async (cmd: string) => {
    if (cmd === "take_startup_project") return null;
    if (cmd === "scan_plugins") return [];
    if (cmd === "project_build_progress") return null;
    if (cmd === "transport_play") return TRANSPORT_PLAYING();
    if (cmd === "get_transport_state") {
      transportRequests += 1;
      // The main thread is busy: the request is never answered.
      if (held) return new Promise(() => {});
      return TRANSPORT_PLAYING();
    }
    return makeSnapshot();
  });
});

afterEach(async () => {
  await store.stop().catch(() => {});
  cleanup();
});

const seconds = (text: string) => {
  const [minutes, rest] = text.split(":");
  return Number(minutes) * 60 + Number(rest);
};

describe("transport during a main-thread hold", () => {
  it("keeps the time moving and one request outstanding", async () => {
    const view = render(() => <App />);
    await store.play();
    const time = () => view.container.querySelector(".status-transport-time")!.textContent!.split(" / ")[0];
    await waitFor(() => expect(transportRequests).toBeGreaterThan(0));
    held = true;
    const before = transportRequests;
    await new Promise((resolve) => setTimeout(resolve, 600));
    // 2.1 s at the last answer, and the playhead ran on for about 0.6 s.
    expect(seconds(time())).toBeGreaterThan(2.4);
    expect(transportRequests - before).toBeLessThanOrEqual(1);
  });
});
