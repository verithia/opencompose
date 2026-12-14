import { afterEach, expect, it, vi } from "vitest";
import { folderErrorText, useFolderEditing } from "../components/LocalFolders";
import { i18n } from "../stores/i18n";
import { localScan } from "../stores/localScan";
import { openDialogMock } from "./setup";

const refusal = { code: "access_denied", message: "raw diagnostic for /synthetic/chosen" };

afterEach(() => {
  vi.restoreAllMocks();
  openDialogMock.mockReset();
  i18n.setLocale("en");
});

it("uses translated folder access guidance in every locale", () => {
  for (const locale of i18n.locales) {
    i18n.setLocale(locale);
    expect(i18n.has(locale, "folders.error.accessDenied")).toBe(true);
    expect(folderErrorText(refusal)).toBe(i18n.t("folders.error.accessDenied"));
    expect(folderErrorText(refusal)).not.toContain(refusal.message);
  }
});

for (const kind of ["plugins", "sounds"] as const) {
  it(`offers an explicit retry after a refused ${kind} folder`, async () => {
    i18n.setLocale("en");
    const path = "/synthetic/chosen";
    openDialogMock.mockResolvedValue(path);
    const add = vi.spyOn(localScan, "addFolder").mockRejectedValueOnce(refusal).mockResolvedValueOnce(undefined);
    let busy = false;
    const editing = useFolderEditing({ busy: () => busy, onBusy: (value) => { busy = value; } });

    await editing.add(kind);
    expect(editing.message()).toContain("Check the folder permissions, then add the folder again.");
    expect(editing.message()).not.toContain(refusal.message);
    expect(busy).toBe(false);
    expect(add).toHaveBeenCalledTimes(1);
    expect(openDialogMock).toHaveBeenCalledTimes(1);

    await editing.add(kind);
    expect(add).toHaveBeenNthCalledWith(2, kind, path);
    expect(openDialogMock).toHaveBeenCalledTimes(2);
    expect(editing.message()).toBeNull();
    expect(busy).toBe(false);
  });
}
