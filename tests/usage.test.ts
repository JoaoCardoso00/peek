import { SELF, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { describe, expect, it, vi } from "vitest";
import type { RoomDO } from "../src/do/room";
import { USAGE_RETENTION_MS, type LiveRecord, type UsageDO } from "../src/do/usage";
import { handleAppRequest, type AppBindings } from "../src/lib/app";
import { usageReport, type UsageReport } from "../src/lib/report";

const TOKEN = "hostsecret_hostsecret_hostsecret";
const DAY_MS = 24 * 60 * 60 * 1000;
const APP_ID = "111";

const bound = env as unknown as {
  ROOMS: DurableObjectNamespace<RoomDO>;
  USAGE: DurableObjectNamespace<UsageDO>;
};
const room = (id: string) => bound.ROOMS.get(bound.ROOMS.idFromName(id));
const ledger = () => bound.USAGE.get(bound.USAGE.idFromName("lives"));

/** A room made for a streamer, with its host connected. */
async function goLive(roomId: string, hostId: string | undefined, session = "s1", name = "Ana") {
  await room(roomId).createFromDiscord(TOKEN, name, undefined, undefined, hostId);
  const response = await SELF.fetch(`https://peek.test/ws?room=${roomId}&role=host`, {
    headers: { Upgrade: "websocket" }
  });
  const ws = response.webSocket!;
  ws.accept();
  const hosted = new Promise<void>((resolve) =>
    ws.addEventListener("message", (event) => {
      if (String(event.data).includes('"hosted"')) resolve();
    })
  );
  ws.send(JSON.stringify({ type: "host", token: TOKEN, name, session }));
  await hosted;
  return ws;
}

const idOf = (identifier: string | undefined) => identifier!.slice("keep-".length, -2);

/** The relay access of the streamer, whose identifier carries the id of the live. */
async function asHost(roomId: string): Promise<{ identifier?: string }> {
  const access = await room(roomId).relayAccess(TOKEN);
  return access.live ? access : {};
}

/** Connects to watch and gives back the pass for the relay. */
async function watch(roomId: string): Promise<string> {
  const response = await SELF.fetch(`https://peek.test/ws?room=${roomId}&role=viewer`, {
    headers: { Upgrade: "websocket" }
  });
  const ws = response.webSocket!;
  ws.accept();
  return new Promise((resolve) =>
    ws.addEventListener("message", (event) => {
      const frame = JSON.parse(String(event.data)) as { type: string; pass?: string };
      if (frame.type === "state") resolve(frame.pass!);
    })
  );
}

describe("relay identifiers", () => {
  it("tags a live's credentials with one opaque id, telling only the streamer apart", async () => {
    expect(await room("tagwaiting").relayAccess(TOKEN)).toEqual({ live: false });
    await goLive("tagroom", "4242");

    const host = await asHost("tagroom");
    const viewer = await room("tagroom").relayAccess("", await watch("tagroom"));
    expect(host.identifier).toMatch(/^keep-[a-z0-9]{20}-h$/);
    expect(viewer).toMatchObject({ identifier: `keep-${idOf(host.identifier)}-v`, session: "s1" });
    // Without the token or a pass there is nothing to tag.
    expect(await room("tagroom").relayAccess("wrongtoken_wrongtoken_wrong")).not.toHaveProperty("identifier");
    // Neither the person nor the room can be read from it.
    expect(host.identifier).not.toContain("4242");
    expect(host.identifier).not.toContain("tagroom");

    await vi.waitFor(async () => {
      const record = (await ledger().list()).find((item) => item.id === idOf(host.identifier));
      expect(record).toMatchObject({ hostId: "4242", hostName: "Ana", endedAt: null });
    });
  });

  it("keeps rooms made by Discord before this rule, and counts their listed streamer", async () => {
    // As saved by the previous version: no `issued` and no `hostId`.
    const listing = { roomId: "oldshare", guildId: "1", hostId: "31", roomUrl: "https://x" };
    await room("oldshare").createFromDiscord(TOKEN, "Ana", "https://cdn.discordapp.com/a.png", listing);
    await runInDurableObject(room("oldshare"), async (_, ctx) => {
      const { issued: _issued, hostId: _hostId, ...old } = (await ctx.storage.get<Record<string, unknown>>("state"))!;
      await ctx.storage.put("state", old);
    });
    await goLive("oldshare", undefined);
    const id = idOf((await asHost("oldshare")).identifier);
    await vi.waitFor(async () =>
      expect((await ledger().list()).find((item) => item.id === id)).toMatchObject({ hostId: "31" })
    );
  });

  it("keeps the id while the same live reconnects, and closes it when the live ends", async () => {
    const first = await goLive("tagkeep", "7");
    const id = idOf((await asHost("tagkeep")).identifier);
    await goLive("tagkeep", "7", "s1");
    expect(idOf((await asHost("tagkeep")).identifier)).toBe(id);

    const next = await goLive("tagkeep", "7", "s2");
    const second = idOf((await asHost("tagkeep")).identifier);
    expect(second).not.toBe(id);
    await vi.waitFor(async () =>
      expect((await ledger().list()).find((item) => item.id === id)!.endedAt).toBeTypeOf("number")
    );

    next.send(JSON.stringify({ type: "stop" }));
    await vi.waitFor(async () =>
      expect((await ledger().list()).find((item) => item.id === second)!.endedAt).toBeTypeOf("number")
    );
    expect(await room("tagkeep").relayAccess("")).toEqual({ live: false });
    // The room forgets the id with the live, so only the dated list can link it back.
    expect(
      await runInDurableObject(room("tagkeep"), (_, state) => state.storage.get<{ usage?: unknown }>("state"))
    ).not.toHaveProperty("usage");
    first.close();
  });

  it("deletes the link to the streamer when its retention ends", async () => {
    await ledger().started({ id: "old00000000000000000", hostId: "1", hostName: "Old" });
    await ledger().started({ id: "new00000000000000000", hostId: "2", hostName: "New" });
    await runInDurableObject(ledger(), async (instance, ctx) => {
      const key = "live:old00000000000000000";
      const record = (await ctx.storage.get<LiveRecord>(key))!;
      const long = Date.now() - USAGE_RETENTION_MS - 1000;
      await ctx.storage.put(key, { ...record, startedAt: long - 1000, endedAt: long });
      expect((await instance.list()).map((item) => item.hostName)).not.toContain("Old");
      await instance.alarm();
      expect(await ctx.storage.get(key)).toBeUndefined();
      expect(await ctx.storage.get("live:new00000000000000000")).toBeDefined();
      expect(await ctx.storage.getAlarm()).not.toBeNull();
    });
  });
});

describe("usage report", () => {
  const now = Date.UTC(2026, 10, 29, 12);
  const cloudflare = {
    CF_TURN_KEY_ID: "key",
    CF_TURN_API_TOKEN: "turn-token",
    CF_ACCOUNT_ID: "a".repeat(32),
    CF_ANALYTICS_API_TOKEN: "analytics-token"
  };
  const live = (id: string, hostId: string, hostName: string, ago: number): LiveRecord => ({
    id: id.padEnd(20, "0"),
    hostId,
    hostName,
    startedAt: now - ago,
    endedAt: now - ago + 3_600_000
  });
  const rows = (list: Array<[string, number]>) =>
    Response.json({
      data: {
        viewer: {
          accounts: [
            {
              usage: list.map(([customIdentifier, egressBytes]) => ({
                dimensions: { customIdentifier },
                sum: { egressBytes }
              }))
            }
          ]
        }
      }
    });
  const tag = (id: string, role: "h" | "v") => `keep-${id.padEnd(20, "0")}-${role}`;

  it("adds up each live and streamer, apart from what matches no live", async () => {
    const records = [
      live("a", "1", "Ana antiga", 5 * DAY_MS),
      live("b", "1", "Ana", DAY_MS),
      live("c", "2", "Bia", 2 * DAY_MS),
      live("quiet", "2", "Bia", 3 * DAY_MS),
      live("gone", "3", "Fora do período", 20 * DAY_MS)
    ];
    const fetcher = vi.fn(async () =>
      rows([
        [tag("a", "v"), 100],
        [tag("b", "v"), 200],
        [tag("b", "h"), 5],
        [tag("c", "v"), 1000],
        [tag("unknown", "v"), 7],
        ["", 3]
      ])
    );
    const report = await usageReport(cloudflare, records, 7, now, fetcher);
    expect(report).toMatchObject({ state: "ok", days: 7, totalBytes: 1315, unattributedBytes: 10 });
    expect(report.hosts.map((host) => [host.name, host.bytes, host.lives.length])).toEqual([
      ["Bia", 1000, 2],
      ["Ana", 305, 2]
    ]);
    expect(report.hosts[1]).toMatchObject({ hostBytes: 5, viewerBytes: 300 });
    expect(report.hosts[1]!.lives[0]).toMatchObject({ hostBytes: 5, viewerBytes: 200 });
    // Nothing that identifies a person beyond the name they streamed with.
    expect(JSON.stringify(report)).not.toContain("hostId");
    const query = JSON.parse(String((fetcher.mock.calls[0] as unknown as [string, RequestInit])[1].body)).query;
    expect(query).toContain("customIdentifier");
    expect(query).toContain(`datetime_geq: "${new Date(now - 7 * DAY_MS).toISOString()}"`);
  });

  it("says when Cloudflare cannot be asked or is not used", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const refused = await usageReport(cloudflare, [], 31, now, async () =>
      Response.json({ data: null, errors: [{ message: "no" }] })
    );
    expect(refused.state).toBe("unknown");
    expect((await usageReport({}, [], 31, now, fetch)).state).toBe("off");
    log.mockRestore();
  });

  it("is only for the owner of the Discord application", async () => {
    const bindings: AppBindings = {
      ROOMS: bound.ROOMS,
      USAGE: bound.USAGE,
      DISCORD_APPLICATION_ID: APP_ID,
      DISCORD_BOT_TOKEN: "bot",
      ...cloudflare
    };
    const as = (userId: string, application: unknown) =>
      (async (input: RequestInfo | URL) => {
        const url = String(input);
        // Whole addresses: a path without Discord's host fails in the real Worker.
        if (url === "https://discord.com/api/v10/oauth2/@me") {
          return Response.json({ application: { id: APP_ID }, user: { id: userId } });
        }
        if (url === "https://discord.com/api/v10/oauth2/applications/@me") return Response.json(application);
        if (url === "https://api.cloudflare.com/client/v4/graphql") return rows([]);
        throw new Error(`unexpected request: ${url}`);
      }) as typeof fetch;
    const get = (path: string, fetcher: typeof fetch, token = "access") =>
      handleAppRequest(
        new Request(`https://keep.example${path}`, { headers: token ? { Authorization: `Bearer ${token}` } : {} }),
        bindings,
        fetcher
      );

    const app = { owner: { id: "1" } };
    expect((await get("/api/app/report", as("1", app), "")).status).toBe(401);
    expect((await get("/api/app/report", as("2", app))).status).toBe(403);
    const allowed = await get("/api/app/report?days=7", as("1", app));
    expect(allowed.status).toBe(200);
    expect(((await allowed.json()) as UsageReport).days).toBe(7);
    // Anything else asked for falls back to the whole window.
    expect(((await (await get("/api/app/report?days=900", as("1", app))).json()) as UsageReport).days).toBe(31);
    // A team's application belongs to whoever owns the team.
    const team = { owner: { id: "99" }, team: { owner_user_id: "5" } };
    expect((await get("/api/app/report", as("5", team))).status).toBe(200);
    expect((await get("/api/app/report", as("99", team))).status).toBe(403);

    expect(await (await get("/api/app/usage", as("1", app))).json()).toMatchObject({ owner: true });
    expect(await (await get("/api/app/usage", as("2", app))).json()).toMatchObject({ owner: false });
  });
});
