import { beforeEach, describe, expect, it } from "vitest";
import { invokeMock, makeSnapshot } from "../setup";
import { DEFAULT_NOTICE_BYTES, historyStorage } from "../../stores/historyStorage";
import { briefText } from "../../stores/historyText";
import { bytesText } from "../../utils/bytesText";
import { rememberSessionTitles } from "../../stores/sessionTitles";
import { store } from "../../stores/project";

const info = (bytes: number, journaled = true) => ({ total: 3, applied: 3, journaled, bytes });

beforeEach(() => {
  invokeMock.mockReset();
  store.applyExternalSnapshot({ ...makeSnapshot(), revision: store.documentRevision() + 1 });
  historyStorage.setNoticeBytes(DEFAULT_NOTICE_BYTES);
});

describe("the history size notice", () => {
  it("offers clearing only past the chosen size, and never for an unsaved document", async () => {
    invokeMock.mockResolvedValue(info(DEFAULT_NOTICE_BYTES + 1));
    await historyStorage.refresh(true);
    expect(historyStorage.overNotice()).toBe(true);
    historyStorage.setNoticeBytes(4 * 1024 ** 3);
    expect(historyStorage.overNotice()).toBe(false);
    historyStorage.setNoticeBytes(1);
    invokeMock.mockResolvedValue(info(10, false));
    await historyStorage.refresh(true);
    expect(historyStorage.overNotice()).toBe(false);
  });

  it("ignores a size that is not a positive number", () => {
    historyStorage.setNoticeBytes(-5);
    historyStorage.setNoticeBytes(Number.NaN);
    expect(historyStorage.noticeBytes()).toBe(DEFAULT_NOTICE_BYTES);
  });
});

describe("history text", () => {
  it("names the typed changes and who made them", () => {
    rememberSessionTitles([{ id: "s1", title: "Drum ideas" }]);
    expect(briefText({
      changes: { changes: [{ kind: "project_renamed", from: null, to: "Song" }], more: 0 },
      cause: "edit",
      author: { kind: "person" },
    })).toBe("Name the project “Song” (You)");
    expect(briefText({
      changes: { changes: [{ kind: "track_added", track: "groove" }], more: 0 },
      cause: "edit",
      author: { kind: "agent", session: "s1" },
    })).toBe("Add track “groove” (Agent - Drum ideas)");
    expect(briefText({
      changes: { changes: [{ kind: "tempo", from: 120, to: 132 }], more: 0 },
      cause: "edit",
      author: { kind: "agent", session: "gone" },
    })).toBe("Change tempo from 120 to 132 BPM (Agent)");
    expect(briefText({
      changes: { changes: [], more: 0 },
      cause: "edit",
      author: { kind: "outside" },
    })).toBe("Edit (Outside OpenCompose)");
  });

  it("sizes bytes in the largest unit that keeps a whole number", () => {
    expect(bytesText(512)).toBe("512 B");
    expect(bytesText(2048)).toBe("2.0 KiB");
    expect(bytesText(5 * 1024 ** 2)).toBe("5.0 MiB");
    expect(bytesText(1.5 * 1024 ** 3)).toBe("1.5 GiB");
  });
});
