import { SELF, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DISCORD_MAX_RETRIES, HOST_GRACE_MS, type RoomDO } from "../src/do/room";

type Frame = Record<string, unknown> & { type: string };

const TOKEN = "hostsecret_hostsecret_hostsecret";
const DAY_MS = 24 * 60 * 60 * 1000;

async function open(room: string, role: "host" | "viewer") {
  const response = await SELF.fetch(`https://peek.test/ws?room=${room}&role=${role}`, {
    headers: { Upgrade: "websocket" }
  });
  const ws = response.webSocket!;
  ws.accept();
  const frames: Frame[] = [];
  ws.addEventListener("message", (event) => {
    if (typeof event.data === "string" && event.data !== "pong") frames.push(JSON.parse(event.data) as Frame);
  });
  const until = async (type: string): Promise<void> => {
    await vi.waitFor(() => expect(frames.map((f) => f.type)).toContain(type));
  };
  return { ws, frames, until, send: (frame: Frame) => ws.send(JSON.stringify(frame)) };
}

async function goLive(room: string) {
  await stubFor(room).createFromDiscord(TOKEN, "Host"); // no-op when it already exists
  const host = await open(room, "host");
  host.send({ type: "host", token: TOKEN, name: "Host", session: "s1" });
  await host.until("hosted");
  return host;
}

function stubFor(room: string) {
  const rooms = (env as unknown as { ROOMS: DurableObjectNamespace<RoomDO> }).ROOMS;
  return rooms.get(rooms.idFromName(room));
}

/** Simulates the server noticing that the host's connection died without a goodbye. */
async function dropHost(room: string) {
  await runInDurableObject(stubFor(room), async (instance, ctx) => {
    for (const ws of ctx.getWebSockets("host")) await instance.webSocketClose(ws, 1006);
  });
}

/** Moves a stored deadline into the past and runs the alarm, like the clock reaching it. */
async function expire(room: string, key: string) {
  await runInDurableObject(stubFor(room), async (instance, ctx) => {
    await ctx.storage.put(key, Date.now() - 1);
    await instance.alarm();
  });
}

function stored<T>(room: string, key: string) {
  return runInDurableObject(stubFor(room), (_instance, ctx) => ctx.storage.get<T>(key));
}

describe("host connection drops", () => {
  it("keeps the stream live while the host has time to come back", async () => {
    const room = "dropreturn";
    await goLive(room);
    const viewer = await open(room, "viewer");
    await viewer.until("state");

    await dropHost(room);
    expect((await stubFor(room).snapshot()).live).toBe(true);
    const deadline = await stored<number>(room, "hostEndsAt");
    expect(deadline! - Date.now()).toBeLessThanOrEqual(HOST_GRACE_MS);

    await goLive(room);
    expect(await stored(room, "hostEndsAt")).toBeUndefined();
    expect((await stubFor(room).snapshot()).live).toBe(true);
    expect(viewer.frames.map((f) => f.type)).not.toContain("ended");
  });

  it("ends the stream when the host stays away", async () => {
    const room = "dropgone";
    await goLive(room);
    const viewer = await open(room, "viewer");
    await viewer.until("state");

    await dropHost(room);
    await expire(room, "hostEndsAt");
    await viewer.until("ended");
    expect((await stubFor(room).snapshot()).live).toBe(false);
  });
});

describe("sharer's photo", () => {
  it("stays with the room after the host goes live", async () => {
    const room = "photoroom";
    const avatarUrl = "https://cdn.discordapp.com/avatars/1/abc.png?size=128";
    await stubFor(room).createFromDiscord(TOKEN, "Owner", avatarUrl);
    expect((await stubFor(room).snapshot()).avatarUrl).toBe(avatarUrl);
    await goLive(room);
    expect(await stubFor(room).snapshot()).toMatchObject({ live: true, avatarUrl });
  });
});

describe("idle cleanup", () => {
  it("keeps a room until its countdown is over", async () => {
    const room = "notyetidle";
    const host = await goLive(room);
    host.send({ type: "stop" });
    host.ws.close(1000, "done");
    await vi.waitFor(async () => expect((await stubFor(room).snapshot()).live).toBe(false));

    // An early or repeated alarm must not wipe the room.
    await runInDurableObject(stubFor(room), (instance) => instance.alarm());
    await runInDurableObject(stubFor(room), (instance) => instance.alarm());
    expect(await stored(room, "state")).toBeDefined();
    const left = (await stored<number>(room, "expiresAt"))! - Date.now();
    expect(left).toBeGreaterThan(6 * DAY_MS);
    expect(left).toBeLessThanOrEqual(7 * DAY_MS);
  });

  it("counts the seven days from the end of the live", async () => {
    const room = "countsfromend";
    const host = await goLive(room);
    // As if the countdown that began with the live were almost over.
    await runInDurableObject(stubFor(room), (_instance, ctx) => ctx.storage.put("expiresAt", Date.now() + 60_000));
    host.send({ type: "stop" });
    await vi.waitFor(async () =>
      expect((await stored<number>(room, "expiresAt"))! - Date.now()).toBeGreaterThan(6 * DAY_MS)
    );
    host.ws.close(1000, "done");
  });

  it("deletes an empty room once the countdown is over", async () => {
    const room = "longidle";
    expect(await stubFor(room).createFromDiscord(TOKEN, "Owner")).toBe(true);
    await expire(room, "expiresAt");
    expect(await stored(room, "state")).toBeUndefined();
  });

  it("gives rooms from before the countdown a fresh one", async () => {
    const room = "oldroom";
    await stubFor(room).createFromDiscord(TOKEN, "Owner");
    await runInDurableObject(stubFor(room), async (instance, ctx) => {
      await ctx.storage.delete("expiresAt");
      await instance.alarm();
    });
    expect(await stored(room, "state")).toBeDefined();
    expect(await stored(room, "expiresAt")).toBeDefined();
  });
});

describe("Discord card updates", () => {
  afterEach(() => vi.unstubAllGlobals());

  async function roomWithCard(room: string) {
    await stubFor(room).createFromDiscord(TOKEN, "Owner");
    await runInDurableObject(stubFor(room), async (instance, ctx) => {
      (instance as unknown as { env: { DISCORD_BOT_TOKEN: string } }).env.DISCORD_BOT_TOKEN = "test-token";
      await ctx.storage.put("discordMessages", [{ channelId: "1", messageId: "2", roomUrl: `https://peek.test/s/${room}` }]);
    });
  }

  const failures: Array<[string, () => Promise<Response>]> = [
    ["rate limit", async () => new Response("slow down", { status: 429 })],
    ["network error", () => Promise.reject(new Error("offline"))]
  ];

  it.each(failures)("retries after a %s without deleting the room", async (label, failure) => {
    const room = `retry${label.replace(/\W/g, "")}`.slice(0, 16);
    await roomWithCard(room);
    vi.stubGlobal("fetch", vi.fn(failure));
    await expire(room, "discordSyncAt");
    expect(await stored(room, "discordAttempts")).toBe(1);
    expect(await stored<number>(room, "discordSyncAt")).toBeGreaterThan(Date.now());
    expect(await stored(room, "state")).toBeDefined();

    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}")));
    await expire(room, "discordSyncAt");
    expect(await stored(room, "discordSyncAt")).toBeUndefined();
    expect(await stored(room, "discordAttempts")).toBeUndefined();
  });

  it("gives up after a few attempts", async () => {
    const room = "retrygiveup";
    await roomWithCard(room);
    const fetcher = vi.fn(async () => new Response("down", { status: 500 }));
    vi.stubGlobal("fetch", fetcher);
    for (let attempt = 0; attempt <= DISCORD_MAX_RETRIES; attempt += 1) await expire(room, "discordSyncAt");
    expect(fetcher).toHaveBeenCalledTimes(DISCORD_MAX_RETRIES + 1);
    expect(await stored(room, "discordSyncAt")).toBeUndefined();
    expect(await stored(room, "state")).toBeDefined();
  });
});
