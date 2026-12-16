import type { SourceApp } from "./api";

/**
 * Same rule as the Rust side (`apps::same_id`): Windows exe names compare
 * case-insensitively with ".exe" optional; macOS bundle ids as written.
 */
export function sameAppId(a: string, b: string, windowsRules: boolean): boolean {
  if (!windowsRules) return a === b;
  const strip = (s: string) => s.toLowerCase().replace(/\.exe$/, "");
  return strip(a) === strip(b);
}

/** Recent source apps that are not on the list yet, in MRU order. */
export function availablePicks(recent: SourceApp[], excluded: SourceApp[], windowsRules: boolean): SourceApp[] {
  return recent.filter((r) => !excluded.some((e) => sameAppId(e.id, r.id, windowsRules)));
}
