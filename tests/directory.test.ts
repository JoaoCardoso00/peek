import { env, runDurableObjectAlarm } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { GUILDS_HEADER, type DirectoryDO, type Listing, type PublicLive } from "../src/do/directory";
import type { RoomDO } from "../src/do/room";

const TOKEN = "hostsecret_hostsecret_hostsecret";
const rooms = (env as unknown as { ROOMS: DurableObjectNamespace<RoomDO> }).ROOMS;
const directories = (env as unknown as { DIRECTORY: DurableObjectNamespace<DirectoryDO> }).DIRECTORY;
const directory = () => directories.get(directories.idFromName("lives"));

/** A WebSocket with a tiny inbox. */
function inbox(ws: WebSocket) {
  ws.accept();
  const queued: Array<Record<string, unknown>> = [];
  const waiters: Array<(frame: Record<string, unknown>) => void> = [];
  ws.addEventListener("message", (event) => {
    if (typeof event.data !== "string" || event.data === "pong") return;
    const frame = JSON.parse(event.data) as Record<string, unknown>;
    const waiter = waiters.shift();
    if (waiter) waiter(frame);
    else queued.push(frame);
  });
  const next = () =>
    queued.length > 0
      ? Promise.resolve(queued.shift()!)
      : new Promise<Record<string, unknown>>((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error("timed out waiting for a frame")), 2000);
          waiters.push((frame) => {
            clearTimeout(timer);
            resolve(frame);
          });
        });
  return { ws, next };
}

async function subscribe(guilds: string) {
  const response = await directory().fetch("https://directory/lives", {
    headers: { Upgrade: "websocket", [GUILDS_HEADER]: guilds }
  });
  expect(response.status).toBe(101);
  const socket = inbox(response.webSocket!);
  /** Waits for a list that satisfies the condition. */
  const until = async (matches: (lives: PublicLive[]) => boolean) => {
    for (;;) {
      const lives = (await socket.next()).lives as PublicLive[];
      if (matches(lives)) return lives;
    }
  };
  return { ...socket, until };
}

async function join(roomId: string, role: "host" | "viewer") {
  const room = rooms.get(rooms.idFromName(roomId));
  const response = await room.fetch(`https://room/ws?room=${roomId}&role=${role}`, {
    headers: { Upgrade: "websocket" }
  });
  return inbox(response.webSocket!);
}

async function create(roomId: string, guildId: string | null) {
  const listing: Listing | undefined = guildId
    ? { roomId, guildId, hostId: "42", roomUrl: `https://keep.example/s/${roomId}` }
    : undefined;
  const room = rooms.get(rooms.idFromName(roomId));
  expect(await room.createFromDiscord(TOKEN, "Ana", "https://cdn.discordapp.com/a.png", listing)).toBe(true);
}

async function goLive(roomId: string) {
  const host = await join(roomId, "host");
  host.ws.send(JSON.stringify({ type: "host", token: TOKEN, name: "Ana", session: "s1" }));
  expect((await host.next()).type).toBe("hosted");
  return host;
}

const has = (roomId: string) => (lives: PublicLive[]) => lives.some((live) => live.roomId === roomId);
const lacks = (roomId: string) => (lives: PublicLive[]) => !has(roomId)(lives);

describe("live directory", () => {
  it("shows a stream only to people in the same server, from start to stop", async () => {
    await create("listed01", "guild-a");
    const member = await subscribe("guild-a,guild-z");
    const outsider = await subscribe("guild-b");
    expect(await member.until(() => true)).toEqual([]);

    const host = await goLive("listed01");
    const [live] = await member.until(has("listed01"));
    expect(live).toMatchObject({
      roomId: "listed01",
      hostId: "42",
      name: "Ana",
      avatarUrl: "https://cdn.discordapp.com/a.png",
      url: "https://keep.example/s/listed01",
      viewers: 0
    });
    expect(live).not.toHaveProperty("guildId");

    const viewer = await join("listed01", "viewer");
    await member.until((lives) => lives.some((item) => item.roomId === "listed01" && item.viewers === 1));

    host.ws.send(JSON.stringify({ type: "stop" }));
    await member.until(lacks("listed01"));
    for (let frame = 0; frame < 2; frame++) {
      const lives = (await outsider.next().catch(() => ({ lives: [] }))).lives as PublicLive[];
      expect(lives).toEqual([]);
    }
    viewer.ws.close(1000);
  });

  it("leaves rooms without a listing out", async () => {
    await create("hidden01", null);
    await create("listed02", "guild-c");
    const member = await subscribe("guild-c");
    await goLive("hidden01");
    const host = await goLive("listed02");
    const lives = await member.until(has("listed02"));
    expect(lives.map((live) => live.roomId)).toEqual(["listed02"]);
    host.ws.send(JSON.stringify({ type: "stop" }));
    await member.until(lacks("listed02"));
  });

  it("forgets a stream that ended without saying so", async () => {
    const ghost = {
      roomId: "ghost001",
      roomUrl: "https://keep.example/s/ghost001",
      guildId: "guild-d",
      hostId: "7",
      name: "Fantasma",
      viewers: 3,
      startedAt: 1
    };
    const member = await subscribe("guild-d");
    await directory().publish(ghost);
    await member.until(has("ghost001"));
    expect(await runDurableObjectAlarm(directory())).toBe(true);
    await member.until(lacks("ghost001"));

    // Someone arriving later never sees it.
    await directory().publish(ghost);
    const late = await subscribe("guild-d");
    expect(await late.until(() => true)).toEqual([]);
  });
});
