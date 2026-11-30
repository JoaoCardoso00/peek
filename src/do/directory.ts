import { DurableObject } from "cloudflare:workers";

/*
 * One Durable Object for the whole deployment: who is streaming right now. Rooms report
 * here, and the Windows app listens on a WebSocket.
 *
 * server -> app : { type: "lives", lives: PublicLive[] }
 * app -> server : "ping"                    answered with "pong" without waking the object
 */

/** What a room knows from the moment it is created, if it may appear in the list. */
export interface Listing {
  roomId: string;
  roomUrl: string;
  guildId: string;
  hostId: string;
}

export interface LiveEntry extends Listing {
  name: string;
  avatarUrl?: string;
  viewers: number;
  startedAt: number;
}

export type PublicLive = Omit<LiveEntry, "guildId" | "roomUrl"> & { url: string };

type Subscriber = { guilds: string[]; since: number };

/** While someone listens, rooms are asked this often whether they are still live. */
export const CHECK_EVERY_MS = 60_000;
/** Connections are renewed so that leaving the Discord server is noticed. */
export const SUBSCRIPTION_MAX_MS = 60 * 60 * 1000;
export const GUILDS_HEADER = "x-keep-guilds";
const PREFIX = "live:";

export class DirectoryDO extends DurableObject<Env> {
  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  async publish(entry: LiveEntry): Promise<void> {
    if (await this.put(entry)) await this.broadcast();
  }

  async remove(roomId: string): Promise<void> {
    if (await this.ctx.storage.delete(PREFIX + roomId)) await this.broadcast();
  }

  /** Only the Worker calls this, after checking who is asking and which servers they are in. */
  async fetch(request: Request): Promise<Response> {
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("Expected a WebSocket upgrade.", { status: 426 });
    }
    const guilds = (request.headers.get(GUILDS_HEADER) ?? "").split(",").filter(Boolean);
    await this.prune();

    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    const subscriber: Subscriber = { guilds, since: Date.now() };
    server.serializeAttachment(subscriber);
    this.ctx.acceptWebSocket(server);
    this.send(server, subscriber, await this.entries());
    if ((await this.ctx.storage.getAlarm()) === null) {
      await this.ctx.storage.setAlarm(Date.now() + CHECK_EVERY_MS);
    }
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketClose(ws: WebSocket): Promise<void> {
    try {
      ws.close(1000, "bye");
    } catch {
      // Already closed.
    }
  }

  async alarm(): Promise<void> {
    let listening = 0;
    for (const ws of this.ctx.getWebSockets()) {
      const subscriber = ws.deserializeAttachment() as Subscriber | null;
      if (!subscriber || Date.now() - subscriber.since >= SUBSCRIPTION_MAX_MS) ws.close(1000, "renew");
      else listening += 1;
    }
    // With nobody listening there is nothing to keep fresh; the next subscriber checks.
    if (listening === 0) return;
    await this.prune();
    await this.ctx.storage.setAlarm(Date.now() + CHECK_EVERY_MS);
  }

  /** Drops streams that ended without saying so, such as after a deployment. */
  private async prune(): Promise<void> {
    const changed = await Promise.all(
      (await this.entries()).map(async (entry) => {
        const room = this.env.ROOMS.get(this.env.ROOMS.idFromName(entry.roomId));
        try {
          const current = await room.presence();
          if (current) return this.put(current);
          return this.ctx.storage.delete(PREFIX + entry.roomId);
        } catch (error) {
          console.error("Could not check a live room", error);
          return false;
        }
      })
    );
    if (changed.some(Boolean)) await this.broadcast();
  }

  private async put(entry: LiveEntry): Promise<boolean> {
    const key = PREFIX + entry.roomId;
    const saved = await this.ctx.storage.get<LiveEntry>(key);
    if (saved && JSON.stringify(saved) === JSON.stringify(entry)) return false;
    await this.ctx.storage.put(key, entry);
    return true;
  }

  private async entries(): Promise<LiveEntry[]> {
    const stored = await this.ctx.storage.list<LiveEntry>({ prefix: PREFIX });
    return [...stored.values()].sort((a, b) => a.startedAt - b.startedAt || a.roomId.localeCompare(b.roomId));
  }

  private async broadcast(): Promise<void> {
    const entries = await this.entries();
    for (const ws of this.ctx.getWebSockets()) {
      const subscriber = ws.deserializeAttachment() as Subscriber | null;
      if (subscriber) this.send(ws, subscriber, entries);
    }
  }

  private send(ws: WebSocket, subscriber: Subscriber, entries: LiveEntry[]): void {
    const lives: PublicLive[] = entries
      .filter((entry) => subscriber.guilds.includes(entry.guildId))
      .map(({ guildId: _, roomUrl, ...entry }) => ({ ...entry, url: roomUrl }));
    try {
      ws.send(JSON.stringify({ type: "lives", lives }));
    } catch {
      // Socket already gone.
    }
  }
}
