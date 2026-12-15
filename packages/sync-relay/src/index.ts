/**
 * pastetense sync relay: a Worker that routes
 *   wss://<host>/v1/rooms/<group_id>/ws
 * to one Durable Object per room. The room stores opaque, end-to-end
 * encrypted envelopes ({d: device, s: device seq, c: ciphertext}) for a
 * limited time and fans them out to the room's other connected devices.
 * It never sees plaintext or keys.
 */
import { DurableObject } from "cloudflare:workers";
import {
  MAX_BYTES_PER_ROOM,
  MAX_CIPHERTEXT_CHARS,
  MAX_ENVELOPES_PER_PUSH,
  MAX_ENVELOPES_PER_ROOM,
  MAX_MESSAGE_CHARS,
  PROTOCOL_VERSION,
  RETENTION_MS,
} from "./limits";

export interface Env {
  ROOMS: DurableObjectNamespace<Room>;
}

/** Backlog page size (envelopes / approximate characters). */
const PAGE_ENVELOPES = 200;
const PAGE_CHARS = 768 * 1024;

const ROOM_PATH = /^\/v1\/rooms\/([0-9a-f]{32})\/ws$/;
const DEVICE_RE = /^[0-9a-f]{1,64}$/;
const AUTH_RE = /^[0-9a-f]{64}$/;

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/") {
      return new Response("pastetense sync relay\n", { headers: { "content-type": "text/plain" } });
    }
    const m = ROOM_PATH.exec(url.pathname);
    if (!m) return new Response("not found\n", { status: 404 });
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("expected websocket\n", { status: 426 });
    }
    const room = env.ROOMS.get(env.ROOMS.idFromName(m[1]!));
    return room.fetch(request);
  },
} satisfies ExportedHandler<Env>;

interface Envelope {
  d: string;
  s: number;
  c: string;
}

/** Per-socket state; survives hibernation via serializeAttachment. */
interface Attachment {
  device?: string;
  /** True once the backlog was fully paged: only then does it get live broadcasts. */
  live?: boolean;
}

type ClientMsg =
  | { t: "hello"; v: number; cursor: number; device: string; auth: string }
  | { t: "push"; id: number; envelopes: Envelope[] }
  | { t: "pull"; cursor: number }
  | { t: "resync" };

class ProtocolError extends Error {
  constructor(
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

const isUint = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v) && v >= 0;

async function sha256Hex(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(digest)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

function timingSafeEqualHex(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

export class Room extends DurableObject<Env> {
  private sql: SqlStorage;

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.sql = ctx.storage.sql;
    this.sql.exec(`
      CREATE TABLE IF NOT EXISTS envelopes (
        seq    INTEGER PRIMARY KEY AUTOINCREMENT,
        device TEXT    NOT NULL,
        dseq   INTEGER NOT NULL,
        body   TEXT    NOT NULL,
        size   INTEGER NOT NULL,
        at     INTEGER NOT NULL,
        UNIQUE (device, dseq)
      );
      CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
    `);
    // Keep-alive pings are answered by the runtime without waking the object.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  override async fetch(_request: Request): Promise<Response> {
    const pair = new WebSocketPair();
    const [client, server] = [pair[0], pair[1]];
    this.ctx.acceptWebSocket(server);
    server.serializeAttachment({} satisfies Attachment);
    return new Response(null, { status: 101, webSocket: client });
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    try {
      if (typeof message !== "string") throw new ProtocolError("proto", "text frames only");
      if (message.length > MAX_MESSAGE_CHARS) throw new ProtocolError("too_large", "message too large");
      let msg: ClientMsg;
      try {
        msg = JSON.parse(message) as ClientMsg;
      } catch {
        throw new ProtocolError("proto", "invalid json");
      }
      const att = (ws.deserializeAttachment() ?? {}) as Attachment;
      if (!att.device) {
        if (msg.t !== "hello") throw new ProtocolError("proto", "hello first");
        await this.hello(ws, msg);
        return;
      }
      switch (msg.t) {
        case "push":
          this.push(ws, att.device, msg);
          return;
        case "pull":
          if (!isUint(msg.cursor)) throw new ProtocolError("proto", "bad cursor");
          this.sendPage(ws, msg.cursor, false);
          return;
        case "resync":
          this.resync(ws);
          return;
        default:
          throw new ProtocolError("proto", "unknown message");
      }
    } catch (e) {
      const code = e instanceof ProtocolError ? e.code : "internal";
      const text = e instanceof Error ? e.message : String(e);
      try {
        ws.send(JSON.stringify({ t: "error", code, message: text }));
        ws.close(1008, code);
      } catch {
        // already closed
      }
    }
  }

  override async webSocketClose(ws: WebSocket, code: number, reason: string): Promise<void> {
    try {
      ws.close(code === 1005 ? 1000 : code, reason);
    } catch {
      // already closed
    }
  }

  override async webSocketError(): Promise<void> {}

  private meta(k: string): string | undefined {
    const row = this.sql.exec<{ v: string }>("SELECT v FROM meta WHERE k = ?", k).toArray()[0];
    return row?.v;
  }

  private setMeta(k: string, v: string): void {
    this.sql.exec("INSERT INTO meta (k, v) VALUES (?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v", k, v);
  }

  private async hello(ws: WebSocket, msg: Extract<ClientMsg, { t: "hello" }>): Promise<void> {
    if (msg.v !== PROTOCOL_VERSION) throw new ProtocolError("version", `unsupported protocol ${msg.v}`);
    if (typeof msg.device !== "string" || !DEVICE_RE.test(msg.device)) throw new ProtocolError("proto", "bad device");
    if (typeof msg.auth !== "string" || !AUTH_RE.test(msg.auth)) throw new ProtocolError("auth", "bad auth");
    if (!isUint(msg.cursor)) throw new ProtocolError("proto", "bad cursor");

    // Trust on first use: the first device to connect sets the room's verifier.
    const verifier = await sha256Hex(msg.auth);
    const stored = this.meta("verifier");
    if (stored === undefined) this.setMeta("verifier", verifier);
    else if (!timingSafeEqualHex(stored, verifier)) throw new ProtocolError("auth", "room secret mismatch");

    ws.serializeAttachment({ device: msg.device, live: false } satisfies Attachment);
    this.sendPage(ws, msg.cursor, true);
  }

  private head(): number {
    return Number(this.meta("head") ?? 0);
  }

  /** Send envelopes after `cursor`, one page at a time (client pulls the next). */
  private sendPage(ws: WebSocket, cursor: number, first: boolean): void {
    const head = this.head();
    // A cursor beyond the head means the room was reset: start over.
    if (cursor > head) cursor = 0;
    const prunedUpto = Number(this.meta("pruned_upto") ?? 0);

    const envelopes: Envelope[] = [];
    let chars = 0;
    let last = cursor;
    let more = false;
    for (const row of this.sql.exec<{ seq: number; device: string; dseq: number; body: string }>(
      "SELECT seq, device, dseq, body FROM envelopes WHERE seq > ? ORDER BY seq LIMIT ?",
      cursor,
      PAGE_ENVELOPES + 1,
    )) {
      if (envelopes.length >= PAGE_ENVELOPES || (envelopes.length > 0 && chars + row.body.length > PAGE_CHARS)) {
        more = true;
        break;
      }
      envelopes.push({ d: row.device, s: row.dseq, c: row.body });
      chars += row.body.length;
      last = row.seq;
    }
    if (!more) last = Math.max(last, head);

    const out: Record<string, unknown> = { t: "deliver", envelopes, cursor: last, more };
    if (first) {
      out.truncated = cursor < prunedUpto;
      out.resync_at = Number(this.meta("resync_at") ?? 0);
    }
    ws.send(JSON.stringify(out));
    if (!more) {
      const att = ws.deserializeAttachment() as Attachment;
      if (!att.live) ws.serializeAttachment({ ...att, live: true } satisfies Attachment);
    }
  }

  private push(ws: WebSocket, device: string, msg: Extract<ClientMsg, { t: "push" }>): void {
    if (!isUint(msg.id)) throw new ProtocolError("proto", "bad id");
    if (!Array.isArray(msg.envelopes) || msg.envelopes.length > MAX_ENVELOPES_PER_PUSH) {
      throw new ProtocolError("too_large", "too many envelopes");
    }
    for (const e of msg.envelopes) {
      if (e?.d !== device) throw new ProtocolError("proto", "envelope from another device");
      if (!isUint(e.s) || e.s === 0) throw new ProtocolError("proto", "bad seq");
      if (typeof e.c !== "string" || e.c.length === 0 || e.c.length > MAX_CIPHERTEXT_CHARS) {
        throw new ProtocolError("too_large", "bad ciphertext");
      }
    }

    const now = Date.now();
    const fresh: Envelope[] = [];
    let last = 0;
    for (const e of msg.envelopes) {
      // Retried pushes are deduplicated by (device, seq).
      const row = this.sql
        .exec<{ seq: number }>(
          "INSERT INTO envelopes (device, dseq, body, size, at) VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING RETURNING seq",
          e.d,
          e.s,
          e.c,
          e.c.length,
          now,
        )
        .toArray()[0];
      if (row) {
        fresh.push({ d: e.d, s: e.s, c: e.c });
        last = row.seq;
      }
    }
    if (fresh.length > 0) {
      this.setMeta("head", String(last));
      const out = JSON.stringify({ t: "deliver", envelopes: fresh, cursor: last });
      this.broadcast(ws, out);
      this.enforceRetention(now);
    }
    ws.send(JSON.stringify({ t: "ack", id: msg.id, cursor: this.head() }));
  }

  private resync(ws: WebSocket): void {
    const at = Date.now();
    this.setMeta("resync_at", String(at));
    this.broadcast(ws, JSON.stringify({ t: "resync", at }));
  }

  private broadcast(sender: WebSocket, text: string): void {
    for (const other of this.ctx.getWebSockets()) {
      if (other === sender) continue;
      const att = other.deserializeAttachment() as Attachment | null;
      if (!att?.live) continue;
      try {
        other.send(text);
      } catch {
        // closing socket
      }
    }
  }

  private enforceRetention(now: number): void {
    let cutoff = 0;
    const byAge = this.sql
      .exec<{ seq: number | null }>("SELECT max(seq) AS seq FROM envelopes WHERE at < ?", now - RETENTION_MS)
      .toArray()[0];
    cutoff = Math.max(cutoff, byAge?.seq ?? 0);
    const byCount = this.sql
      .exec<{ seq: number }>("SELECT seq FROM envelopes ORDER BY seq DESC LIMIT 1 OFFSET ?", MAX_ENVELOPES_PER_ROOM)
      .toArray()[0];
    cutoff = Math.max(cutoff, byCount?.seq ?? 0);
    const bySize = this.sql
      .exec<{ seq: number }>(
        `SELECT seq FROM (SELECT seq, SUM(size) OVER (ORDER BY seq DESC) AS total FROM envelopes)
         WHERE total > ? ORDER BY seq DESC LIMIT 1`,
        MAX_BYTES_PER_ROOM,
      )
      .toArray()[0];
    cutoff = Math.max(cutoff, bySize?.seq ?? 0);
    if (cutoff > 0) {
      this.sql.exec("DELETE FROM envelopes WHERE seq <= ?", cutoff);
      const prev = Number(this.meta("pruned_upto") ?? 0);
      this.setMeta("pruned_upto", String(Math.max(prev, cutoff)));
    }
  }
}
