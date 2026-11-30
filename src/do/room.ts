import { DurableObject } from "cloudflare:workers";
import { updateDiscordRoomMessage, type DiscordMessageRef } from "../lib/discord";
import type { RoomSnapshot } from "../lib/meta";
import { SESSION, TOKEN, hashToken, randomId, safeName, sameHash } from "../lib/names";
import type { Listing, LiveEntry } from "./directory";
import type { UsageDO } from "./usage";

/*
 * One Durable Object per room. Holds the host's WebSocket, every viewer's
 * WebSocket, and the small amount of state the page and the Discord embed need.
 *
 * Wire protocol. Every frame is one JSON object with a `type`.
 *
 * Connect:  GET /ws?room=<id>&role=host
 *           GET /ws?room=<id>&role=viewer&name=<optional>&viewer=<stable-browser-id>
 *
 * host   -> server : { type: "host", token, name, session }
 * both   -> server : { type: "signal", to?, data }      data = { sdp } | { candidate }
 * both   -> server : { type: "name", name }
 * host   -> server : { type: "stop" }
 * both   -> server : "ping"                              answered with "pong" without waking the object
 *
 * server -> host   : { type: "hosted", viewers: Viewer[], connections: ViewerConnection[] }
 * server -> host   : { type: "viewer-joined", id, name }
 * server -> host   : { type: "viewer-left", id }
 * server -> viewer : { type: "state", live, hostName, session, viewers: Viewer[], you, pass }
 * server -> viewer : { type: "ended" }
 * server -> all    : { type: "viewers", viewers: Viewer[] }
 * server -> all    : { type: "signal", from, data }
 * server -> all    : { type: "error", code, message }
 */

export interface Viewer {
  id: string;
  name: string;
}

interface RoomState {
  tokenHash: string | null;
  hostName: string;
  live: boolean;
  session: string;
  startedAt: number | null;
  avatarUrl?: string;
  /** Present when the stream may appear in the app's list of live people. */
  listing?: Listing;
  /** Set by /share and the app. Only these rooms can go live. */
  issued?: boolean;
  /** Discord id of whoever the room was made for. */
  hostId?: string;
  /** While live: the opaque id that groups this live's relay traffic. */
  usage?: { id: string; session: string };
}

/** `at` and `ip` are kept only until it proves who it is, to choose which one waiting to close. */
type HostAttachment = { role: "host"; verified: boolean; at?: number; ip?: string };
type ViewerAttachment = {
  role: "viewer";
  id: string;
  /** Kept by the browser to be known again. Never sent to anyone: it would let them pose as it. */
  viewerKey?: string;
  /** What everyone sees in its place. */
  publicId?: string;
  /** Shown to /api/ice to be given the relay, for as long as this connection lasts. */
  pass?: string;
  /** How many times the pass was given the relay in the hour that began at `relayedSince`. */
  relayed?: number;
  relayedSince?: number;
  /** Set when the connection closes: the socket may still be listed for a while. */
  left?: boolean;
  name: string;
};
type Attachment = HostAttachment | ViewerAttachment;

interface ViewerConnection {
  id: string;
  name: string;
}

const DEFAULT_STATE: RoomState = {
  tokenHash: null,
  hostName: "Alguém",
  live: false,
  session: "0",
  startedAt: null
};

// This is a private friend-group deployment. The connection cap also bounds
// how much already-issued TURN traffic can continue after the 750 GB cutoff.
export const MAX_VIEWERS = 10;
/** Relay credentials one viewer connection can be given per hour. */
const RELAY_PER_PASS = 5;
const RELAY_WINDOW_MS = 60 * 60 * 1000;
/** Host connections waiting to prove who they are; more than this closes the oldest. */
export const MAX_PENDING_HOSTS = 5;
/** How long an unused room is kept, so that its link and Discord card still say how it ended. */
const IDLE_TTL_MS = 7 * 24 * 60 * 60 * 1000;
const MAX_FRAME = 64 * 1024;
const DISCORD_SYNC_DELAY_MS = 750;
/** Failed card updates back off 2 s, 4 s, 8 s, 16 s, 32 s, then give up until the next change. */
export const DISCORD_MAX_RETRIES = 5;
const DISCORD_RETRY_BASE_MS = 2_000;
/** How long a host whose connection dropped has to come back before the stream ends. */
export const HOST_GRACE_MS = 10_000;
/** Close codes sent on purpose: Stop, a closed or reloaded tab. Anything else is a dropped connection. */
const DELIBERATE_CLOSE = new Set([1000, 1001, 1005]);
/** Everything the room's single alarm waits for, each stored as a timestamp. */
const DEADLINES = ["hostEndsAt", "discordSyncAt", "expiresAt"];
const VIEWER_KEY = /^[A-Za-z0-9_-]{16,64}$/;

export class RoomDO extends DurableObject<Env> {
  private arming: Promise<void> = Promise.resolve();
  private listing: Promise<void> = Promise.resolve();
  private recording: Promise<void> = Promise.resolve();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  // ---- state helpers ----

  private async state(): Promise<RoomState> {
    return (await this.ctx.storage.get<RoomState>("state")) ?? { ...DEFAULT_STATE };
  }

  private async save(state: RoomState): Promise<void> {
    await this.ctx.storage.put("state", state);
  }

  private attachment(ws: WebSocket): Attachment | null {
    return (ws.deserializeAttachment() as Attachment | null) ?? null;
  }

  private hostSocket(): WebSocket | null {
    for (const ws of this.ctx.getWebSockets("host")) {
      const att = this.attachment(ws);
      if (att?.role === "host" && att.verified) return ws;
    }
    return null;
  }

  private viewerSockets(): Array<{ ws: WebSocket; att: ViewerAttachment }> {
    const out: Array<{ ws: WebSocket; att: ViewerAttachment }> = [];
    for (const ws of this.ctx.getWebSockets("viewer")) {
      const att = this.attachment(ws);
      if (att?.role === "viewer" && !att.left) out.push({ ws, att });
    }
    return out;
  }

  /** One entry per browser, however many tabs it has open. */
  private viewers(): Viewer[] {
    const unique = new Map<string, Viewer>();
    for (const { att } of this.viewerSockets()) {
      const id = att.publicId ?? att.id;
      if (!unique.has(id)) unique.set(id, { id, name: att.name });
    }
    return [...unique.values()];
  }

  private viewerConnections(): ViewerConnection[] {
    return this.viewerSockets().map(({ att }) => ({ id: att.id, name: att.name }));
  }

  private send(ws: WebSocket, frame: Record<string, unknown>): void {
    try {
      ws.send(JSON.stringify(frame));
    } catch {
      // Socket already gone. The close handler cleans up.
    }
  }

  private stateFrame(state: RoomState, viewer: ViewerAttachment) {
    return {
      type: "state",
      live: state.live,
      hostName: state.hostName,
      session: state.session,
      viewers: this.viewers(),
      you: viewer.publicId ?? viewer.id,
      pass: viewer.pass
    };
  }

  private broadcastViewers(): void {
    const frame = { type: "viewers", viewers: this.viewers() };
    const host = this.hostSocket();
    if (host) this.send(host, frame);
    for (const { ws } of this.viewerSockets()) this.send(ws, frame);
    this.changed();
  }

  private async endStream(state: RoomState): Promise<void> {
    await this.ctx.storage.delete("hostEndsAt");
    if (!state.live) return;
    state.live = false;
    const usage = state.usage;
    delete state.usage;
    await this.save(state);
    for (const { ws } of this.viewerSockets()) this.send(ws, { type: "ended" });
    this.changed();
    // The countdown that deletes the room starts over from the end of the live.
    await this.touch();
    if (usage) await this.recordUsage((ledger) => ledger.ended(usage.id));
  }

  /**
   * Writes the list of who streamed what, in order. Called after everyone has been told:
   * other events run while it waits. A failure there never gets in the way of the live.
   */
  private recordUsage(write: (ledger: DurableObjectStub<UsageDO>) => Promise<void>): Promise<void> {
    this.recording = this.recording
      .then(async () => {
        const ledgers = this.env.USAGE;
        if (ledgers) await write(ledgers.get(ledgers.idFromName("lives")));
      })
      .catch((error) => console.error("Could not record the live", error));
    return this.recording;
  }

  // ---- alarm scheduling ----

  /** Points the alarm at the earliest deadline. Calls run in order so an older read never wins. */
  private arm(): Promise<void> {
    this.arming = this.arming
      .catch(() => undefined)
      .then(async () => {
        const deadlines = await this.ctx.storage.get<number>(DEADLINES);
        if (deadlines.size > 0) await this.ctx.storage.setAlarm(Math.min(...deadlines.values()));
      });
    return this.arming;
  }

  /** Restarts the idle countdown that eventually deletes the room. */
  private async touch(): Promise<void> {
    await this.ctx.storage.put("expiresAt", Date.now() + IDLE_TTL_MS);
    await this.arm();
  }

  private async due(key: string): Promise<boolean> {
    const at = await this.ctx.storage.get<number>(key);
    return at !== undefined && at <= Date.now();
  }

  // ---- RPC used by the Worker ----

  async snapshot(): Promise<RoomSnapshot> {
    const state = await this.state();
    return {
      hostName: state.hostName,
      live: state.live,
      started: state.startedAt !== null,
      session: state.session,
      viewers: this.viewers().length,
      avatarUrl: state.avatarUrl
    };
  }

  /** The entry for the list of live people, or null when this room should not be there. */
  async presence(): Promise<LiveEntry | null> {
    const state = await this.state();
    if (!state.live || !state.listing) return null;
    // A dropped host has a few seconds to return. Without a host or that deadline, the
    // stream is gone even though nothing said so.
    if (!this.hostSocket() && (await this.ctx.storage.get<number>("hostEndsAt")) === undefined) return null;
    return {
      ...state.listing,
      name: state.hostName,
      avatarUrl: state.avatarUrl,
      viewers: this.viewers().length,
      startedAt: state.startedAt ?? 0
    };
  }

  /**
   * What /api/ice needs: whether to hand out relay credentials, and how to tag them. Only
   * the streamer, by the room token, and people connected to watch, by their pass, get them.
   */
  async relayAccess(
    token: string,
    pass = ""
  ): Promise<{ live: boolean; session?: string; relay?: boolean; identifier?: string }> {
    const state = await this.state();
    if (!state.live) return { live: false };
    const session = state.session;
    const host = TOKEN.test(token) && state.tokenHash !== null && sameHash(state.tokenHash, await hashToken(token));
    const relay = host || this.spendPass(pass);
    if (!relay || !state.usage) return { live: true, session, relay };
    return { live: true, session, relay, identifier: `keep-${state.usage.id}-${host ? "h" : "v"}` };
  }

  /**
   * Whether this pass may be given the relay once more, counting it if so. A page asks once
   * or a few times per connection and keeps what it gets for half an hour, so the limit is
   * for a connection collecting credentials. Reading and counting happen with no wait between.
   */
  private spendPass(pass: string): boolean {
    const viewer = pass === "" ? undefined : this.viewerSockets().find(({ att }) => att.pass === pass);
    if (!viewer) return false;
    const { ws, att } = viewer;
    const now = Date.now();
    const sameWindow = att.relayedSince !== undefined && now - att.relayedSince < RELAY_WINDOW_MS;
    const relayed = sameWindow ? (att.relayed ?? 0) : 0;
    if (relayed >= RELAY_PER_PASS) return false;
    ws.serializeAttachment({
      ...att,
      relayed: relayed + 1,
      relayedSince: sameWindow ? att.relayedSince : now
    } satisfies ViewerAttachment);
    return true;
  }

  async createFromDiscord(
    token: string,
    name: string,
    avatarUrl?: string,
    listing?: Listing,
    hostId?: string
  ): Promise<boolean> {
    if (!TOKEN.test(token)) return false;
    const state = await this.state();
    if (state.tokenHash !== null) return false;
    state.tokenHash = await hashToken(token);
    state.hostName = safeName(name, "Alguém");
    state.avatarUrl = avatarUrl;
    state.listing = listing;
    state.hostId = hostId;
    state.issued = true;
    await this.save(state);
    await this.touch();
    return true;
  }

  async linkDiscordMessage(ref: DiscordMessageRef): Promise<void> {
    const refs = (await this.ctx.storage.get<DiscordMessageRef[]>("discordMessages")) ?? [];
    const withoutDuplicate = refs.filter((item) => item.messageId !== ref.messageId);
    await this.ctx.storage.put("discordMessages", [...withoutDuplicate, ref].slice(-5));
    await this.scheduleDiscordSync();
  }

  /** Removes a room that never went live, such as one whose card could not be posted. */
  async discard(token: string): Promise<boolean> {
    if (!TOKEN.test(token)) return false;
    // Hashed first, so nothing can happen to the room between reading it and deleting it.
    const hash = await hashToken(token);
    const state = await this.state();
    if (state.tokenHash === null || state.startedAt !== null || !sameHash(state.tokenHash, hash)) return false;
    await this.ctx.storage.deleteAlarm();
    await this.ctx.storage.deleteAll();
    return true;
  }

  // ---- WebSocket lifecycle ----

  async fetch(request: Request): Promise<Response> {
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("Expected a WebSocket upgrade.", { status: 426 });
    }
    const url = new URL(request.url);
    const role = url.searchParams.get("role");
    if (role !== "host" && role !== "viewer") {
      return new Response("role must be host or viewer", { status: 400 });
    }

    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];

    if (role === "host") {
      const ip = request.headers.get("CF-Connecting-IP") ?? "";
      this.makeRoomForPendingHost(ip);
      server.serializeAttachment({ role: "host", verified: false, at: Date.now(), ip } satisfies HostAttachment);
      this.ctx.acceptWebSocket(server, ["host"]);
      return new Response(null, { status: 101, webSocket: client });
    }

    const id = crypto.randomUUID();
    const requestedViewerKey = url.searchParams.get("viewer") ?? "";
    const known = VIEWER_KEY.test(requestedViewerKey);
    // Without a key of its own, one that no browser can ask for: `id` is shown to everyone.
    const viewerKey = known ? requestedViewerKey : `anon:${id}`;
    // Before looking at who is here: other connections may arrive while this one waits.
    const publicId = known ? (await hashToken(viewerKey)).slice(0, 22) : id;

    const existing = this.viewerSockets();
    if (existing.length >= MAX_VIEWERS) {
      // Accept long enough to deliver a protocol error, but do not tag or attach
      // this socket as a viewer. It must never enter presence or TURN bounds.
      this.ctx.acceptWebSocket(server);
      this.send(server, { type: "error", code: "full", message: "Esta transmissão está lotada." });
      server.close(1008, "full");
      return new Response(null, { status: 101, webSocket: client });
    }

    const sameViewer = existing.find(({ att }) => (att.viewerKey ?? att.id) === viewerKey);
    const att: ViewerAttachment = {
      role: "viewer",
      id,
      viewerKey,
      publicId,
      pass: randomId(32),
      name: safeName(url.searchParams.get("name"), sameViewer?.att.name ?? `Visitante ${this.viewers().length + 1}`)
    };
    server.serializeAttachment(att);
    this.ctx.acceptWebSocket(server, ["viewer"]);

    const state = await this.state();
    this.send(server, this.stateFrame(state, att));
    const host = this.hostSocket();
    if (host) this.send(host, { type: "viewer-joined", id: att.id, name: att.name });
    this.broadcastViewers();
    return new Response(null, { status: 101, webSocket: client });
  }

  /**
   * Makes room for one more connection that has yet to prove it is the streamer. The address
   * with the most of them waiting loses its oldest, so a flood only pushes itself out.
   */
  private makeRoomForPendingHost(newcomer: string): void {
    const pending = this.ctx.getWebSockets("host").flatMap((ws) => {
      const att = this.attachment(ws);
      const waiting = ws.readyState === WebSocket.OPEN && att?.role === "host" && !att.verified;
      return waiting ? [{ ws, at: att.at ?? 0, ip: att.ip ?? "" }] : [];
    });
    const excess = pending.length - MAX_PENDING_HOSTS + 1;
    if (excess <= 0) return;
    const count = new Map([[newcomer, 1]]);
    for (const { ip } of pending) count.set(ip, (count.get(ip) ?? 0) + 1);
    pending.sort((a, b) => count.get(b.ip)! - count.get(a.ip)! || a.at - b.at);
    for (const { ws } of pending.slice(0, excess)) ws.close(1008, "too many");
  }

  async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string") return;
    if (message.length > MAX_FRAME) return ws.close(1009, "frame too large");
    let frame: unknown;
    try {
      frame = JSON.parse(message);
    } catch {
      return this.send(ws, { type: "error", code: "bad-json", message: "Mensagem inválida." });
    }
    if (typeof frame !== "object" || frame === null) return;
    const att = this.attachment(ws);
    if (!att) return;
    await this.handle(ws, att, frame as Record<string, unknown>);
  }

  async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    // Answering the goodbye finishes closing the socket; until then it can still be listed.
    // 1005, 1006 and 1015 only describe a close and cannot be sent.
    try {
      ws.close([1005, 1006, 1015].includes(code) ? 1000 : code, "bye");
    } catch {
      // Already closed.
    }
    await this.leave(ws, DELIBERATE_CLOSE.has(code));
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    await this.leave(ws, false);
  }

  async alarm(): Promise<void> {
    if (await this.due("hostEndsAt")) {
      await this.ctx.storage.delete("hostEndsAt");
      if (!this.hostSocket()) await this.endStream(await this.state());
    }
    if (await this.due("discordSyncAt")) await this.runDiscordSync();

    const expiresAt = await this.ctx.storage.get<number>("expiresAt");
    if (expiresAt !== undefined && expiresAt <= Date.now()) {
      const pending = await this.ctx.storage.get<number>("discordSyncAt");
      if (this.ctx.getWebSockets().length === 0 && pending === undefined) {
        await this.ctx.storage.deleteAll();
        return;
      }
    }
    // Rooms created before this deadline existed get a full countdown instead of being deleted.
    if (expiresAt === undefined || expiresAt <= Date.now()) await this.touch();
    else await this.arm();
  }

  /** Something people see elsewhere changed: the Discord card and the list of live people. */
  private changed(): void {
    this.ctx.waitUntil(this.scheduleDiscordSync());
    this.ctx.waitUntil(this.syncListing());
  }

  /** Calls run in order, so an older state never overwrites a newer one. */
  private syncListing(): Promise<void> {
    this.listing = this.listing
      .catch(() => undefined)
      .then(async () => {
        const { listing } = await this.state();
        const directories = this.env.DIRECTORY;
        if (!listing || !directories) return;
        const directory = directories.get(directories.idFromName("lives"));
        const entry = await this.presence();
        if (entry) await directory.publish(entry);
        else await directory.remove(listing.roomId);
      })
      .catch((error) => console.error("Could not update the live list", error));
    return this.listing;
  }

  private async scheduleDiscordSync(): Promise<void> {
    const refs = await this.ctx.storage.get<DiscordMessageRef[]>("discordMessages");
    if (!refs?.length || !this.env.DISCORD_BOT_TOKEN) return;
    await this.ctx.storage.delete("discordAttempts");
    await this.ctx.storage.put("discordSyncAt", Date.now() + DISCORD_SYNC_DELAY_MS);
    await this.arm();
  }

  private async runDiscordSync(): Promise<void> {
    await this.ctx.storage.delete("discordSyncAt");
    const failed = await this.syncDiscordMessages();
    // A change that arrived while we were waiting on Discord already queued its own update.
    if ((await this.ctx.storage.get<number>("discordSyncAt")) !== undefined) return;
    if (failed) {
      const attempts = ((await this.ctx.storage.get<number>("discordAttempts")) ?? 0) + 1;
      if (attempts <= DISCORD_MAX_RETRIES) {
        await this.ctx.storage.put("discordAttempts", attempts);
        await this.ctx.storage.put("discordSyncAt", Date.now() + DISCORD_RETRY_BASE_MS * 2 ** (attempts - 1));
        return;
      }
    }
    await this.ctx.storage.delete("discordAttempts");
    await this.touch();
  }

  /** Returns true when at least one card should be tried again. */
  private async syncDiscordMessages(): Promise<boolean> {
    const token = this.env.DISCORD_BOT_TOKEN;
    const refs = (await this.ctx.storage.get<DiscordMessageRef[]>("discordMessages")) ?? [];
    if (!token || refs.length === 0) return false;
    const snapshot = await this.snapshot();
    const results = await Promise.all(
      refs.map((ref) => updateDiscordRoomMessage(ref, snapshot, token).catch(() => "retry" as const))
    );
    const gone = new Set(refs.filter((_, index) => results[index] === "gone").map((ref) => ref.messageId));
    if (gone.size > 0) {
      // Read again: a new card may have been linked in the meantime.
      const latest = (await this.ctx.storage.get<DiscordMessageRef[]>("discordMessages")) ?? [];
      await this.ctx.storage.put("discordMessages", latest.filter((ref) => !gone.has(ref.messageId)));
    }
    return results.includes("retry");
  }

  private async leave(ws: WebSocket, deliberate: boolean): Promise<void> {
    const att = this.attachment(ws);
    if (!att) return;
    if (att.role === "host") {
      if (!att.verified) return;
      ws.serializeAttachment({ role: "host", verified: false } satisfies HostAttachment);
      const state = await this.state();
      if (deliberate) return this.endStream(state);
      if (!state.live) return;
      await this.ctx.storage.put("hostEndsAt", Date.now() + HOST_GRACE_MS);
      await this.arm();
      return;
    }
    // getWebSockets() may still return the closing socket: mark it so no list counts it.
    ws.serializeAttachment({ ...att, left: true } satisfies ViewerAttachment);
    const host = this.hostSocket();
    if (host) this.send(host, { type: "viewer-left", id: att.id });
    this.broadcastViewers();
  }

  private async handle(ws: WebSocket, att: Attachment, frame: Record<string, unknown>): Promise<void> {
    switch (frame.type) {
      case "host": {
        if (att.role !== "host") return;
        const token = String(frame.token ?? "");
        if (!TOKEN.test(token)) {
          return this.send(ws, { type: "error", code: "bad-request", message: "Chave de transmissão inválida." });
        }
        const state = await this.state();
        // Connecting never creates a room: otherwise anyone could stream, and use the relay.
        // Rooms from before `issued` are told apart by the Discord photo, which only
        // /share and the app ever set.
        const issued = state.issued || state.avatarUrl !== undefined;
        if (!issued || state.tokenHash === null) {
          // A room made in the browser before this rule may still say it is live.
          if (state.live && !this.hostSocket()) await this.endStream(state);
          return this.send(ws, {
            type: "error",
            code: "not-issued",
            message: "Este link não transmite. Comece uma nova live com /share no Discord ou pelo app Keep."
          });
        }
        if (!sameHash(state.tokenHash, await hashToken(token))) {
          return this.send(ws, { type: "error", code: "taken", message: "Este link pertence a outra pessoa." });
        }
        // Closed while we were checking: it must not take the place of a live connection.
        if (ws.readyState !== WebSocket.OPEN) return;
        const previous = this.hostSocket();
        if (previous && previous !== ws) {
          // The newer tab wins. Demote the old socket first so its close handler doesn't end the new stream.
          previous.serializeAttachment({ role: "host", verified: false } satisfies HostAttachment);
          this.send(previous, { type: "error", code: "replaced", message: "Você começou a transmitir em outra aba." });
          previous.close(1000, "replaced");
        }
        ws.serializeAttachment({ role: "host", verified: true } satisfies HostAttachment);
        state.hostName = safeName(frame.name, state.hostName);
        const requested = String(frame.session ?? "");
        const session = SESSION.test(requested) ? requested : Date.now().toString(36);
        // The same session while the live is still on is that live coming back: it keeps its start.
        if (!state.live || state.session !== session || state.startedAt === null) state.startedAt = Date.now();
        state.session = session;
        await this.ctx.storage.delete("hostEndsAt");
        state.live = true;
        state.hostId ??= state.listing?.hostId;
        // The same session is the same live coming back; a new one replaces it.
        const replaced = state.usage && state.usage.session !== state.session ? state.usage : undefined;
        if (state.hostId && (!state.usage || replaced)) {
          state.usage = { id: randomId(20), session: state.session };
        }
        await this.save(state);
        await this.touch();
        this.send(ws, { type: "hosted", viewers: this.viewers(), connections: this.viewerConnections() });
        for (const viewer of this.viewerSockets()) this.send(viewer.ws, this.stateFrame(state, viewer.att));
        this.changed();
        const { usage, hostId, hostName } = state;
        if (usage && hostId) {
          await this.recordUsage(async (ledger) => {
            if (replaced) await ledger.ended(replaced.id);
            await ledger.started({ id: usage.id, hostId, hostName });
          });
        }
        return;
      }
      case "signal": {
        if (att.role === "host") {
          if (!att.verified) return;
          const to = String(frame.to ?? "");
          const target = this.viewerSockets().find((v) => v.att.id === to);
          if (target) this.send(target.ws, { type: "signal", from: "host", data: frame.data });
        } else {
          const host = this.hostSocket();
          if (host) this.send(host, { type: "signal", from: att.id, data: frame.data });
        }
        return;
      }
      case "name": {
        if (att.role === "host") {
          if (!att.verified) return;
          const state = await this.state();
          state.hostName = safeName(frame.name, state.hostName);
          await this.save(state);
          for (const viewer of this.viewerSockets()) this.send(viewer.ws, this.stateFrame(state, viewer.att));
          this.changed();
        } else {
          // Clearing the nickname goes back to being a visitor.
          const name = safeName(frame.name, "Visitante");
          const viewerKey = att.viewerKey ?? att.id;
          for (const viewer of this.viewerSockets()) {
            if ((viewer.att.viewerKey ?? viewer.att.id) === viewerKey) {
              viewer.ws.serializeAttachment({ ...viewer.att, name } satisfies ViewerAttachment);
            }
          }
          this.broadcastViewers();
        }
        return;
      }
      case "stop": {
        if (att.role === "host" && att.verified) await this.endStream(await this.state());
        return;
      }
      default:
        return this.send(ws, { type: "error", code: "unknown", message: "Mensagem desconhecida." });
    }
  }
}
