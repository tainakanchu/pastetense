import { SELF, env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import type { Room } from "../src/index";
import { RETENTION_MS } from "../src/limits";

/* eslint-disable @typescript-eslint/no-explicit-any */
type Msg = any;

let roomCounter = 0;
const newRoom = () => (++roomCounter).toString(16).padStart(32, "0");
const AUTH = "a".repeat(64);

interface Client {
  ws: WebSocket;
  next(): Promise<Msg>;
  send(m: unknown): void;
  /** Resolves true if no message arrives within `ms`. */
  quiet(ms?: number): Promise<boolean>;
}

async function open(room: string): Promise<Client> {
  const res = await SELF.fetch(`http://relay.test/v1/rooms/${room}/ws`, { headers: { Upgrade: "websocket" } });
  expect(res.status).toBe(101);
  const ws = res.webSocket!;
  ws.accept();
  const queue: Msg[] = [];
  const waiters: ((m: Msg) => void)[] = [];
  ws.addEventListener("message", (e) => {
    const m = JSON.parse(e.data as string);
    const w = waiters.shift();
    if (w) w(m);
    else queue.push(m);
  });
  return {
    ws,
    send: (m) => ws.send(typeof m === "string" ? m : JSON.stringify(m)),
    next: () =>
      queue.length > 0
        ? Promise.resolve(queue.shift())
        : new Promise((resolve, reject) => {
            waiters.push(resolve);
            setTimeout(() => reject(new Error("timeout waiting for message")), 2000);
          }),
    quiet: (ms = 150) =>
      new Promise((resolve) => {
        if (queue.length > 0) return resolve(false);
        const before = waiters.length;
        let got = false;
        waiters.push(() => {
          got = true;
        });
        setTimeout(() => {
          if (!got) waiters.splice(before, 1);
          resolve(!got);
        }, ms);
      }),
  };
}

async function join(room: string, device: string, cursor = 0, auth = AUTH) {
  const c = await open(room);
  c.send({ t: "hello", v: 1, cursor, device, auth });
  const first = await c.next();
  return { c, first };
}

const env_ = (d: string, s: number) => ({ d, s, c: `ciphertext-${d}-${s}` });

describe("routing", () => {
  it("rejects bad paths and non-websocket requests", async () => {
    expect((await SELF.fetch("http://relay.test/v1/rooms/xyz/ws")).status).toBe(404);
    expect((await SELF.fetch(`http://relay.test/v1/rooms/${newRoom()}/ws`)).status).toBe(426);
    expect(await (await SELF.fetch("http://relay.test/")).text()).toContain("relay");
  });
});

describe("room", () => {
  it("relays pushes to other live devices and stores a backlog", async () => {
    const room = newRoom();
    const a = await join(room, "aa");
    expect(a.first).toMatchObject({ t: "deliver", envelopes: [], cursor: 0, more: false, truncated: false });
    const b = await join(room, "bb");

    a.c.send({ t: "push", id: 1, envelopes: [env_("aa", 1), env_("aa", 2)] });
    expect(await a.c.next()).toEqual({ t: "ack", id: 1, cursor: 2 });
    expect(await b.c.next()).toEqual({ t: "deliver", envelopes: [env_("aa", 1), env_("aa", 2)], cursor: 2 });
    expect(await a.c.quiet()).toBe(true); // sender doesn't get its own envelopes back

    // Late joiner gets the backlog; a cursor skips what was already seen.
    const c = await join(room, "cc");
    expect(c.first.envelopes).toEqual([env_("aa", 1), env_("aa", 2)]);
    const d = await join(room, "dd", 1);
    expect(d.first).toMatchObject({ envelopes: [env_("aa", 2)], cursor: 2 });
  });

  it("deduplicates retried pushes", async () => {
    const room = newRoom();
    const a = await join(room, "aa");
    const b = await join(room, "bb");
    a.c.send({ t: "push", id: 1, envelopes: [env_("aa", 1)] });
    await a.c.next();
    await b.c.next();
    a.c.send({ t: "push", id: 2, envelopes: [env_("aa", 1)] });
    expect(await a.c.next()).toMatchObject({ t: "ack", id: 2, cursor: 1 });
    expect(await b.c.quiet()).toBe(true);
  });

  it("rejects a wrong room secret (first device sets it)", async () => {
    const room = newRoom();
    await join(room, "aa");
    const bad = await join(room, "bb", 0, "b".repeat(64));
    expect(bad.first).toMatchObject({ t: "error", code: "auth" });
  });

  it("validates messages", async () => {
    const room = newRoom();
    const pre = await open(room);
    pre.send({ t: "push", id: 1, envelopes: [] });
    expect(await pre.next()).toMatchObject({ t: "error", code: "proto" });

    const a = await join(room, "aa");
    a.c.send({ t: "push", id: 1, envelopes: [env_("bb", 1)] });
    expect(await a.c.next()).toMatchObject({ t: "error", code: "proto" });

    const big = await join(room, "cc");
    big.c.send({ t: "push", id: 1, envelopes: [{ d: "cc", s: 1, c: "x".repeat(800 * 1024) }] });
    expect(await big.c.next()).toMatchObject({ t: "error", code: "too_large" });

    const v = await open(room);
    v.send({ t: "hello", v: 99, cursor: 0, device: "dd", auth: AUTH });
    expect(await v.next()).toMatchObject({ t: "error", code: "version" });
  });

  it("pages large backlogs and only goes live after the last page", async () => {
    const room = newRoom();
    const a = await join(room, "aa");
    let s = 0;
    for (let p = 0; p < 2; p++) {
      const envs = Array.from({ length: 225 }, () => env_("aa", ++s));
      a.c.send({ t: "push", id: p, envelopes: envs });
      await a.c.next();
    }
    const b = await join(room, "bb");
    expect(b.first.envelopes).toHaveLength(200);
    expect(b.first).toMatchObject({ more: true, cursor: 200 });

    // Not live yet: a push now is not broadcast to b, but b will page it.
    a.c.send({ t: "push", id: 9, envelopes: [env_("aa", ++s)] });
    await a.c.next();
    expect(await b.c.quiet()).toBe(true);

    b.c.send({ t: "pull", cursor: 200 });
    const p2 = await b.c.next();
    expect(p2).toMatchObject({ more: true, cursor: 400 });
    b.c.send({ t: "pull", cursor: 400 });
    const p3 = await b.c.next();
    expect(p3.envelopes).toHaveLength(51);
    expect(p3).toMatchObject({ more: false, cursor: 451 });

    a.c.send({ t: "push", id: 10, envelopes: [env_("aa", ++s)] });
    await a.c.next();
    expect(await b.c.next()).toMatchObject({ t: "deliver", cursor: 452 });
  });

  it("broadcasts resync requests and remembers them for later hellos", async () => {
    const room = newRoom();
    const a = await join(room, "aa");
    const b = await join(room, "bb");
    b.c.send({ t: "resync" });
    const r = await a.c.next();
    expect(r.t).toBe("resync");
    expect(r.at).toBeGreaterThan(0);
    const c = await join(room, "cc");
    expect(c.first.resync_at).toBe(r.at);
  });

  it("enforces retention and reports truncation", async () => {
    const room = newRoom();
    const a = await join(room, "aa");
    a.c.send({ t: "push", id: 1, envelopes: [env_("aa", 1), env_("aa", 2)] });
    await a.c.next();

    const stub = env.ROOMS.get(env.ROOMS.idFromName(room));
    await runInDurableObject(stub, (instance: Room) => {
      (instance as unknown as { enforceRetention(now: number): void }).enforceRetention(Date.now() + RETENTION_MS + 1);
    });

    const late = await join(room, "bb", 0);
    expect(late.first).toMatchObject({ envelopes: [], truncated: true, cursor: 2 });
    const current = await join(room, "cc", 2);
    expect(current.first.truncated).toBe(false);
  });
});
