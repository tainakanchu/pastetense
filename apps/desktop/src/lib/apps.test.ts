import { describe, expect, it } from "vitest";
import { availablePicks, sameAppId } from "./apps";

describe("excluded apps", () => {
  it("matches ids like the backend", () => {
    expect(sameAppId("com.apple.Terminal", "com.apple.Terminal", false)).toBe(true);
    expect(sameAppId("com.apple.Terminal", "com.apple.terminal", false)).toBe(false);
    expect(sameAppId("KeePass.exe", "keepass.EXE", true)).toBe(true);
    expect(sameAppId("keepass", "KeePass.exe", true)).toBe(true);
    expect(sameAppId("KeePassXC.exe", "KeePass.exe", true)).toBe(false);
  });
  it("offers only recent apps that are not excluded yet", () => {
    const recent = [
      { id: "Code.exe", name: "Visual Studio Code" },
      { id: "KeePass.exe", name: "KeePass" },
      { id: "WindowsTerminal.exe", name: "Terminal" },
    ];
    expect(availablePicks(recent, [{ id: "keepass.exe", name: "KeePass" }], true).map((a) => a.id)).toEqual([
      "Code.exe",
      "WindowsTerminal.exe",
    ]);
    expect(availablePicks(recent, [{ id: "keepass.exe", name: "KeePass" }], false)).toHaveLength(3);
    expect(availablePicks([], [], true)).toEqual([]);
  });
});
