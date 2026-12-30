/**
 * Collects the licence notices of everything linked into the app, from the
 * lockfiles. Served to the UI as `virtual:licenses` (see vite.config.ts);
 * `node scripts/licenses.ts` prints a summary. Nothing generated is committed.
 */
import { execFile } from "node:child_process";
import { existsSync, readFileSync, readdirSync, realpathSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";

export interface LicensePackage {
  name: string;
  version: string;
  license: string;
  url: string;
  /** Indexes into `LicenseData.texts`. */
  texts: number[];
}

export interface LicenseData {
  packages: LicensePackage[];
  texts: string[];
}

export interface LicenseFile {
  /** Path in the package, with "/". */
  name: string;
  text: string;
}

/** A package as read from disk, before files are picked or filled in. */
export interface SourcePackage {
  name: string;
  version: string;
  license: string;
  url: string;
  repository: string | null;
  authors: string[];
  files: LicenseFile[];
}

export interface Report {
  data: LicenseData;
  /** "name version: where its text came from" for packages that ship none. */
  fallbacks: string[];
  problems: string[];
}

// ── SPDX expressions ───────────────────────────────────────────────────────

export type Spdx = string | { op: "AND" | "OR"; args: Spdx[] };

/** `WITH` stays part of its id; the old "MIT/Apache-2.0" form means OR. */
export function parseSpdx(expression: string): Spdx {
  const tokens = expression.replace(/\//g, " OR ").match(/\(|\)|[^\s()]+/g) ?? [];
  let pos = 0;
  const chain = (op: "AND" | "OR", next: () => Spdx): Spdx => {
    const args = [next()];
    while (tokens[pos]?.toUpperCase() === op) {
      pos++;
      args.push(next());
    }
    return args.length === 1 ? args[0]! : { op, args };
  };
  const atom = (): Spdx => {
    let token = tokens[pos++] ?? "";
    if (token === "(") {
      const inner = or();
      pos++;
      return inner;
    }
    if (tokens[pos]?.toUpperCase() === "WITH") {
      token += ` WITH ${tokens[pos + 1] ?? ""}`;
      pos += 2;
    }
    return token;
  };
  const and = () => chain("AND", atom);
  const or = () => chain("OR", and);
  return or();
}

const satisfiedBy = (node: Spdx, id: string): boolean =>
  typeof node === "string"
    ? node === id
    : node.op === "OR"
      ? node.args.some((a) => satisfiedBy(a, id))
      : node.args.every((a) => satisfiedBy(a, id));

const canonical = (node: Spdx): string =>
  typeof node === "string" ? node : `(${node.args.map(canonical).sort().join(` ${node.op} `)})`;

/** The ids of an expression made of ORs only, else null. */
function orIds(node: Spdx): string[] | null {
  if (typeof node === "string") return [node];
  if (node.op !== "OR") return null;
  const parts = node.args.map(orIds);
  return parts.every((p) => p !== null) ? parts.flat() : null;
}

// ── Licence texts ──────────────────────────────────────────────────────────

const collapse = (text: string) => text.replace(/\s+/g, " ").trim();

/** The licence a text is, or null when unknown or when it holds several. */
export function classifyText(text: string): string | null {
  const t = collapse(text).toLowerCase().replace(/[‘’`"]/g, "'");
  const found: string[] = [];
  if (t.includes("permission is hereby granted, free of charge") && t.includes("above copyright notice")) found.push("MIT");
  if (t.includes("mit no attribution")) found.push("MIT-0");
  if (t.includes("apache license") && t.includes("terms and conditions for use, reproduction")) found.push("Apache-2.0");
  if (t.includes("free and unencumbered software released into the public domain")) found.push("Unlicense");
  if (t.includes("'as-is', without any express or implied warranty")) found.push("Zlib");
  if (t.includes("boost software license")) found.push("BSL-1.0");
  if (t.includes("permission to use, copy, modify, and/or distribute this software for any purpose")) {
    found.push(t.includes("provided that the above copyright notice") ? "ISC" : "0BSD");
  }
  if (t.includes("redistribution and use in source and binary forms")) {
    found.push(t.includes("neither the name") ? "BSD-3-Clause" : "BSD-2-Clause");
  }
  if (t.includes("cc0 1.0 universal")) found.push("CC0-1.0");
  if (t.startsWith("mozilla public license")) found.push("MPL-2.0");
  return found.length === 1 ? found[0]! : null;
}

/**
 * For "X OR MIT …" packages that ship the MIT text, leaves out the texts of the
 * other alternatives. Anything unrecognised, notice files, and those of code
 * vendored in a subdirectory (which the package's own choice is not about) stay.
 */
export function selectFiles(license: string, files: LicenseFile[]): LicenseFile[] {
  const ids = orIds(parseSpdx(license));
  if (!ids?.includes("MIT") || !files.some((f) => classifyText(f.text) === "MIT")) return files;
  return files.filter((f) => {
    if (f.name.includes("/") || /notice|copyright|third/i.test(f.name)) return true;
    const kind = classifyText(f.text);
    return kind === null || kind === "MIT" || !ids.some((id) => id === kind || id.startsWith(`${kind} WITH `));
  });
}

export function mitText(holder: string): string {
  return `MIT License

Copyright (c) ${holder}

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.`;
}

/** Licences whose text names no copyright holder, so another package's copy will do. */
const HOLDERLESS = ["MPL-2.0", "BSL-1.0", "Apache-2.0"];
const HOLDER_LINE = /^\s*copyright\s+(\(c\)|©|\d{4})/im;

/** A text for a package that ships no licence file, or null. */
function fallback(pkg: SourcePackage, donors: SourcePackage[]): { texts: string[]; from: string } | null {
  if (!pkg.license) return null;
  const expr = parseSpdx(pkg.license);
  const sibling = donors.find(
    (d) => pkg.repository && d.repository === pkg.repository && canonical(parseSpdx(d.license)) === canonical(expr),
  );
  if (sibling) {
    const files = selectFiles(sibling.license, sibling.files);
    return { texts: files.map((f) => f.text), from: `files of ${sibling.name}` };
  }
  if (satisfiedBy(expr, "MIT")) {
    const names = pkg.authors.map((a) => a.replace(/\s*<[^>]*>/, "").trim()).filter(Boolean);
    return { texts: [mitText(names.join(", ") || `The ${pkg.name} contributors`)], from: "standard MIT text" };
  }
  for (const id of HOLDERLESS.filter((id) => satisfiedBy(expr, id))) {
    for (const d of donors) {
      const file = d.files.find((f) => classifyText(f.text) === id && !HOLDER_LINE.test(f.text));
      if (file) return { texts: [file.text], from: `${id} text of ${d.name}` };
    }
  }
  return null;
}

/**
 * Picks or fills in each package's texts, adds `extras` as they are, sorts by
 * name and stores every distinct text once.
 */
export function assemble(packages: SourcePackage[], extras: SourcePackage[] = []): Report {
  const order = (a: SourcePackage, b: SourcePackage) =>
    a.name.localeCompare(b.name, "en") || a.version.localeCompare(b.version, "en", { numeric: true });
  const donors = packages.filter((p) => p.files.length > 0).sort(order);
  const fallbacks: string[] = [];
  const problems: string[] = [];
  const texts: string[] = [];
  const seen = new Map<string, number>();
  const intern = (text: string) => {
    const key = collapse(text);
    let index = seen.get(key);
    if (index === undefined) {
      // Not the first line's indentation: Apache's heading is centred.
      index = texts.push(text.replace(/^\s*\n/, "").trimEnd()) - 1;
      seen.set(key, index);
    }
    return index;
  };
  const extra = new Set(extras);

  const out = [...packages, ...extras].sort(order).map((pkg): LicensePackage => {
    let own = (extra.has(pkg) ? pkg.files : selectFiles(pkg.license, pkg.files)).map((f) => f.text);
    if (own.length === 0 && !extra.has(pkg)) {
      const found = fallback(pkg, donors);
      if (found) {
        own = found.texts;
        fallbacks.push(`${pkg.name} ${pkg.version}: ${found.from}`);
      }
    }
    own = own.filter((t) => t.trim() !== "");
    if (own.length === 0) {
      problems.push(`${pkg.name} ${pkg.version}: no licence text (license: ${pkg.license || "none declared"})`);
    }
    return {
      name: pkg.name,
      version: pkg.version,
      license: pkg.license || "see licence text",
      url: pkg.url,
      texts: [...new Set(own.map(intern))],
    };
  });
  return { data: { packages: out, texts }, fallbacks, problems };
}

// ── Cargo ──────────────────────────────────────────────────────────────────

export interface CargoPackage {
  id: string;
  name: string;
  version: string;
  license: string | null;
  license_file: string | null;
  repository: string | null;
  homepage: string | null;
  authors: string[];
  manifest_path: string;
}

export interface CargoMetadata {
  packages: CargoPackage[];
  resolve: {
    root: string;
    nodes: { id: string; deps: { pkg: string; dep_kinds: { kind: string | null }[] }[] }[];
  };
}

/** Ids reached from the root through normal dependencies (no dev, no build), without the root. */
export function normalDependencies({ resolve }: CargoMetadata): Set<string> {
  const nodes = new Map(resolve.nodes.map((n) => [n.id, n]));
  const found = new Set<string>([resolve.root]);
  // A Set iterates over entries added while iterating.
  for (const id of found) {
    for (const dep of nodes.get(id)?.deps ?? []) {
      if (dep.dep_kinds.some((k) => k.kind === null)) found.add(dep.pkg);
    }
  }
  found.delete(resolve.root);
  return found;
}

export class CargoMissingError extends Error {
  constructor() {
    super("cargo is not installed");
    this.name = "CargoMissingError";
  }
}

const desktopDir = fileURLToPath(new URL("..", import.meta.url));
const TARGETS = ["aarch64-apple-darwin", "x86_64-pc-windows-msvc"];
const run = promisify(execFile);

async function rustTool(tool: string, args: string[]): Promise<string> {
  try {
    const { stdout } = await run(tool, args, { cwd: join(desktopDir, "src-tauri"), maxBuffer: 256 * 1024 * 1024 });
    return stdout;
  } catch (e) {
    if ((e as NodeJS.ErrnoException).code === "ENOENT") throw new CargoMissingError();
    throw e;
  }
}

const readText = (path: string) => readFileSync(path, "utf8").replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n");

/** Not built into the app. */
const SKIPPED = /^(tests?|testdata|bench(es)?|examples?|fuzz|node_modules|target|\..*)$/i;
const LICENSE_FILE = /^(licen[sc]e|copying|copyright|notice|unlicen[sc]e|third.?party)/i;

/** Licence files anywhere in `dir` (packages vendor code, too), plus `more` (paths relative to it). */
export function licenseFiles(dir: string, more: string[] = []): LicenseFile[] {
  const found = readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((f) => f.isFile() && LICENSE_FILE.test(f.name) && !/\.(rs|[cm]?[jt]sx?|map)$/.test(f.name))
    .map((f) => relative(dir, join(f.parentPath, f.name)))
    .filter((path) => !dirname(path).split(sep).some((part) => part !== "." && SKIPPED.test(part)));
  const depth = (path: string) => path.split(sep).length;
  const paths = [...new Set([...found, ...more.map((m) => relative(dir, resolve(dir, m)))])];
  return paths
    .sort((x, y) => depth(x) - depth(y) || x.localeCompare(y, "en"))
    .map((path) => ({ name: path.split(sep).join("/"), text: readText(join(dir, path)) }));
}

function crateSource(p: CargoPackage): SourcePackage {
  return {
    name: p.name,
    version: p.version,
    license: p.license ?? "",
    url: p.repository || p.homepage || `https://crates.io/crates/${p.name}`,
    repository: p.repository,
    authors: p.authors,
    files: licenseFiles(dirname(p.manifest_path), p.license_file ? [p.license_file] : []),
  };
}

async function cargoCrates(): Promise<{ crates: SourcePackage[]; extras: SourcePackage[] }> {
  const linked = new Map<string, CargoPackage>();
  const all = new Map<string, CargoPackage>();
  for (const target of TARGETS) {
    const args = ["metadata", "--format-version", "1", "--locked", "--filter-platform", target];
    const meta = JSON.parse(await rustTool("cargo", args)) as CargoMetadata;
    const byId = new Map(meta.packages.map((p) => [p.id, p]));
    for (const p of meta.packages) all.set(p.id, p);
    for (const id of normalDependencies(meta)) linked.set(id, byId.get(id)!);
  }
  const rustc = /^rustc (\S+)/.exec(await rustTool("rustc", ["--version"]))?.[1] ?? "";
  return { crates: [...linked.values()].map(crateSource), extras: nativeComponents([...linked.values()], [...all.values()], rustc) };
}

// ── Code that no crate's licence covers ────────────────────────────────────

function component(name: string, version: string, license: string, url: string, ...texts: string[]): SourcePackage {
  const files = texts.map((text) => ({ name: "LICENSE", text }));
  return { name, version, license, url, repository: null, authors: [], files };
}

const keptText = (name: string) => readText(join(desktopDir, "scripts", "license-texts", name));

/**
 * std and the crates inside it that are not in the app's own list, all under
 * the same terms (see the .rlib files in rustc's sysroot).
 */
const STD_HOLDERS = [
  "The Rust Project Contributors",
  "2016-2018 The gimli Developers (addr2line)",
  "2015 The Rust Project Developers (gimli)",
  "2015 The Gimli Developers (object)",
  "2014 Alex Crichton (rustc-demangle)",
].join("\nCopyright (c) ");

function nativeComponents(linked: CargoPackage[], all: CargoPackage[], rustc: string): SourcePackage[] {
  const isLinked = (name: string) => linked.some((p) => p.name === name);
  // `-src` crates are build dependencies: not in `linked`, but their C code is.
  const sources = (name: string) => {
    const found = all.find((p) => p.name === name);
    if (!found) throw new Error(`licenses: crate ${name} not found; check the native components list`);
    return { dir: dirname(found.manifest_path), version: found.version };
  };
  const out = [
    component(
      "Rust standard library",
      rustc,
      "MIT OR Apache-2.0",
      "https://github.com/rust-lang/rust",
      mitText(STD_HOLDERS),
      // Also in every binary; LICENSE.txt of compiler_builtins 0.1.160.
      keptText("compiler-builtins.txt"),
    ),
  ];
  if (isLinked("libsqlite3-sys")) {
    // Built with `bundled-sqlcipher`: the amalgamation comes from sqlcipher-src.
    const src = sources("sqlcipher-src");
    const versions = /sqlcipher-([\d.]+)-sqlite-([\d.]+)/.exec(src.version);
    if (!versions) throw new Error(`licenses: cannot read versions from sqlcipher-src ${src.version}`);
    out.push(
      component(
        "SQLCipher",
        versions[1]!,
        "BSD-3-Clause",
        "https://www.zetetic.net/sqlcipher/",
        readText(join(src.dir, "sqlcipher", "LICENSE-sqlcipher")),
      ),
      component(
        "SQLite",
        versions[2]!,
        "Public Domain",
        "https://sqlite.org/copyright.html",
        "SQLite is in the public domain.",
      ),
    );
  }
  // Vendored and linked statically on Windows.
  if (isLinked("openssl-sys")) {
    const src = sources("openssl-src");
    out.push(
      component(
        "OpenSSL",
        src.version.split("+")[1] ?? src.version,
        "Apache-2.0",
        "https://www.openssl.org/",
        readText(join(src.dir, "openssl", "LICENSE.txt")),
      ),
    );
  }
  if (isLinked("webview2-com-sys")) {
    // The crate ships WebView2LoaderStatic.lib without its licence. The text is
    // LICENSE.txt of the NuGet package Microsoft.Web.WebView2 1.0.3800.47, whose
    // x64 loader is byte-identical to the one in webview2-com-sys 0.39.1.
    out.push(
      component(
        "Microsoft Edge WebView2 Loader",
        "",
        "BSD-3-Clause",
        "https://www.nuget.org/packages/Microsoft.Web.WebView2",
        keptText("webview2-loader.txt"),
      ),
    );
  }
  return out;
}

// ── npm ────────────────────────────────────────────────────────────────────

interface PackageJson {
  name: string;
  version: string;
  license?: string;
  homepage?: string;
  author?: string | { name?: string };
  repository?: string | { url?: string };
  dependencies?: Record<string, string>;
}

const readJson = (dir: string) => JSON.parse(readText(join(dir, "package.json"))) as PackageJson;

/** Node's lookup from the real path, which is how pnpm's links resolve. */
function packageDir(name: string, from: string): string {
  for (let dir = from; ; dir = dirname(dir)) {
    const candidate = join(dir, "node_modules", name);
    if (existsSync(join(candidate, "package.json"))) return realpathSync(candidate);
    if (dirname(dir) === dir) throw new Error(`licenses: npm package ${name} is not installed (run pnpm install)`);
  }
}

/** The app's runtime `dependencies`, transitively. */
function npmPackages(): SourcePackage[] {
  const found = new Map<string, SourcePackage>();
  const visit = (from: string) => {
    for (const name of Object.keys(readJson(from).dependencies ?? {})) {
      const dir = packageDir(name, from);
      if (found.has(dir)) continue;
      const json = readJson(dir);
      const repo = typeof json.repository === "string" ? json.repository : json.repository?.url;
      const url = repo?.replace(/^git\+/, "").replace(/\.git$/, "");
      const author = typeof json.author === "string" ? json.author : json.author?.name;
      found.set(dir, {
        name: json.name,
        version: json.version,
        license: json.license ?? "",
        url: url || json.homepage || `https://www.npmjs.com/package/${json.name}`,
        repository: url ?? null,
        authors: author ? [author] : [],
        files: licenseFiles(dir),
      });
      visit(dir);
    }
  };
  visit(realpathSync(desktopDir));
  return [...found.values()];
}

// ── Entry points ───────────────────────────────────────────────────────────

export async function collectLicenses(): Promise<Report & { counts: Record<"crates" | "npm" | "extra", number> }> {
  const { crates, extras } = await cargoCrates();
  const npm = npmPackages();
  const report = assemble([...crates, ...npm], extras);
  if (crates.length === 0) report.problems.push("cargo reported no dependencies");
  return { ...report, counts: { crates: crates.length, npm: npm.length, extra: extras.length } };
}

/**
 * The source of `virtual:licenses`. Any problem fails the build; only a plain
 * frontend build on a machine without cargo gets an empty list instead.
 */
export async function licensesModule(options: {
  appBuild: boolean;
  warn: (message: string) => void;
  collect?: () => Promise<Report>;
}): Promise<string> {
  let data: LicenseData;
  try {
    const report = await (options.collect ?? collectLicenses)();
    if (report.problems.length > 0) throw new Error(`licenses:\n  ${report.problems.join("\n  ")}`);
    data = report.data;
  } catch (e) {
    if (!(e instanceof CargoMissingError) || options.appBuild) throw e;
    options.warn("licenses: cargo is not installed, so the open source licence list is empty");
    data = { packages: [], texts: [] };
  }
  return `export default ${JSON.stringify(data)};`;
}

async function main() {
  const { data, counts, fallbacks, problems } = await collectLicenses();
  console.log(`${counts.crates} crates + ${counts.npm} npm + ${counts.extra} extra = ${data.packages.length} packages`);
  console.log(`${data.texts.length} distinct texts, ${Buffer.byteLength(JSON.stringify(data))} bytes of JSON`);
  console.log(`\nWithout a licence file of their own (${fallbacks.length}):`);
  for (const line of fallbacks) console.log(`  ${line}`);
  console.log(`\nProblems (${problems.length}):`);
  for (const line of problems) console.log(`  ${line}`);
  if (problems.length > 0) process.exitCode = 1;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await main();
