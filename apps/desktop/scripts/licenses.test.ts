import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  CargoMissingError,
  assemble,
  classifyText,
  licenseFiles,
  licensesModule,
  mitText,
  normalDependencies,
  parseSpdx,
  selectFiles,
  type SourcePackage,
} from "./licenses";

const APACHE = "Apache License\nVersion 2.0, January 2004\n\nTERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION";
const MIT = mitText("2024 Someone");
const MPL = "Mozilla Public License Version 2.0\n==================================";
const file = (name: string, text: string) => ({ name, text });

function pkg(name: string, license: string, extra: Partial<SourcePackage> = {}): SourcePackage {
  return { name, version: "1.0.0", license, url: "", repository: null, authors: [], files: [], ...extra };
}

const textsOf = (report: ReturnType<typeof assemble>, name: string) =>
  report.data.packages.find((p) => p.name === name)!.texts.map((i) => report.data.texts[i]!);

describe("parseSpdx", () => {
  it("reads the old slash form as OR and keeps precedence", () => {
    expect(parseSpdx("MIT/Apache-2.0")).toEqual({ op: "OR", args: ["MIT", "Apache-2.0"] });
    expect(parseSpdx("(MIT OR Apache-2.0) AND Unicode-3.0")).toEqual({
      op: "AND",
      args: [{ op: "OR", args: ["MIT", "Apache-2.0"] }, "Unicode-3.0"],
    });
    expect(parseSpdx("Apache-2.0 WITH LLVM-exception OR MIT")).toEqual({
      op: "OR",
      args: ["Apache-2.0 WITH LLVM-exception", "MIT"],
    });
  });
});

describe("selectFiles", () => {
  const files = [file("LICENSE-APACHE", APACHE), file("LICENSE-MIT", MIT), file("COPYRIGHT", "Copyright x")];
  const names = (license: string, list = files) => selectFiles(license, list).map((f) => f.name);

  it("keeps MIT and unrecognised files of a pure OR", () => {
    expect(names("MIT OR Apache-2.0")).toEqual(["LICENSE-MIT", "COPYRIGHT"]);
    expect(names("Apache-2.0/MIT")).toEqual(["LICENSE-MIT", "COPYRIGHT"]);
  });

  it("keeps everything for AND, or without a recognised MIT text", () => {
    expect(names("MIT AND Apache-2.0")).toHaveLength(3);
    expect(names("(MIT OR Apache-2.0) AND Unicode-3.0")).toHaveLength(3);
    expect(names("MIT OR Apache-2.0", [file("LICENSE", APACHE)])).toEqual(["LICENSE"]);
  });

  it("keeps a text that is not one of the alternatives, or holds several", () => {
    const bsd = "Redistribution and use in source and binary forms, with or without modification";
    expect(names("MIT OR Apache-2.0", [...files, file("LICENSE-LIBM", bsd)])).toContain("LICENSE-LIBM");
    expect(names("MIT OR Apache-2.0", [...files, file("LICENSE", `${APACHE}\n${bsd}`)])).toContain("LICENSE");
    expect(classifyText(`${APACHE}\n${bsd}`)).toBeNull();
  });
});

describe("code vendored inside a package", () => {
  it("is found in subdirectories, but not in tests", () => {
    const dir = mkdtempSync(join(tmpdir(), "licenses-"));
    try {
      for (const path of ["LICENSE-MIT", "src/spin/LICENSE", "src/license.rs", "tests/COPYRIGHT", "docs/terms.txt"]) {
        mkdirSync(dirname(join(dir, path)), { recursive: true });
        writeFileSync(join(dir, path), path);
      }
      expect(licenseFiles(dir).map((f) => f.name)).toEqual(["LICENSE-MIT", "src/spin/LICENSE"]);
      expect(licenseFiles(dir, ["docs/terms.txt", "LICENSE-MIT"]).map((f) => f.name)).toEqual([
        "LICENSE-MIT",
        "docs/terms.txt",
        "src/spin/LICENSE",
      ]);
    } finally {
      rmSync(dir, { recursive: true });
    }
  });

  it("keeps its licence whatever the package itself offers", () => {
    const files = [file("LICENSE-MIT", MIT), file("LICENSE-APACHE", APACHE), file("src/vendored/LICENSE", APACHE)];
    expect(selectFiles("MIT OR Apache-2.0", files).map((f) => f.name)).toEqual(["LICENSE-MIT", "src/vendored/LICENSE"]);
  });
});

describe("assemble", () => {
  it("sorts by name and stores texts that differ only in whitespace once", () => {
    const report = assemble([
      pkg("b", "MIT", { files: [file("LICENSE", `\n${MIT.replace(/\n/g, "\n  ")}\n`)] }),
      pkg("a", "MIT", { files: [file("LICENSE", MIT)] }),
    ]);
    expect(report.data.packages.map((p) => [p.name, p.texts])).toEqual([
      ["a", [0]],
      ["b", [0]],
    ]);
    expect(report.data.texts).toEqual([MIT]);
  });

  it("borrows from the same repository before writing a standard text", () => {
    const report = assemble([
      pkg("core", "BSD-3-Clause", { repository: "r", files: [file("LICENSE", "Copyright (c) 2016 R")] }),
      pkg("helper", "BSD-3-Clause", { repository: "r" }),
      pkg("objc", "Zlib OR MIT", { authors: ["Ann <ann@example.com>"] }),
      pkg("anon", "MIT"),
    ]);
    expect(report.problems).toEqual([]);
    expect(textsOf(report, "helper")).toEqual(["Copyright (c) 2016 R"]);
    expect(textsOf(report, "objc")[0]).toContain("Copyright (c) Ann\n");
    expect(textsOf(report, "anon")[0]).toContain("Copyright (c) The anon contributors\n");
    expect(report.fallbacks).toHaveLength(3);
  });

  it("borrows a text without a copyright line from any package", () => {
    const report = assemble([pkg("has", "MPL-2.0", { files: [file("LICENSE", MPL)] }), pkg("lacks", "MPL-2.0")]);
    expect(textsOf(report, "lacks")).toEqual([MPL]);
  });

  it("reports a dependency whose licence cannot be resolved", () => {
    const report = assemble([
      pkg("has", "MIT", { files: [file("LICENSE", MIT)] }),
      pkg("newcomer", "BSD-3-Clause"),
      pkg("both", "MIT AND BSD-3-Clause"),
      pkg("silent", ""),
    ]);
    expect(report.problems.map((p) => p.split(" ")[0])).toEqual(["both", "newcomer", "silent"]);
  });
});

describe("licensesModule", () => {
  const warn = () => undefined;
  const failing = (error: Error) => () => Promise.reject(error);

  it("fails on an unresolved package", async () => {
    const collect = () => Promise.resolve(assemble([pkg("newcomer", "BSD-3-Clause")]));
    await expect(licensesModule({ appBuild: false, warn, collect })).rejects.toThrow("newcomer");
  });

  it("is empty only for a plain frontend build without cargo", async () => {
    const collect = failing(new CargoMissingError());
    await expect(licensesModule({ appBuild: false, warn, collect })).resolves.toContain('"packages":[]');
    await expect(licensesModule({ appBuild: true, warn, collect })).rejects.toThrow("cargo");
    await expect(licensesModule({ appBuild: false, warn, collect: failing(new Error("boom")) })).rejects.toThrow("boom");
  });
});

describe("normalDependencies", () => {
  it("follows normal dependencies only", () => {
    const dep = (id: string, kind: string | null) => ({ pkg: id, dep_kinds: [{ kind }] });
    const found = normalDependencies({
      packages: [],
      resolve: {
        root: "app",
        nodes: [
          { id: "app", deps: [dep("a", null), dep("builder", "build"), dep("test", "dev")] },
          { id: "a", deps: [dep("b", null)] },
          { id: "builder", deps: [dep("c", null)] },
        ],
      },
    });
    expect([...found].sort()).toEqual(["a", "b"]);
  });
});
