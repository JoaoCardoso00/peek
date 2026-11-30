import { SELF, env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it, vi } from "vitest";
import { MAX_PENDING_HOSTS, type RoomDO } from "../src/do/room";

type Frame = Record<string, unknown> & { type: string };

const TOKEN = "hostsecret_hostsecret_hostsecret";

/** Opens a WebSocket to the test worker and gives back a tiny inbox to await frames. */
async function open(room: string, role: "host" | "viewer", name?: string, viewerKey?: string, ip = "203.0.113.1") {
  const url = new URL("https://peek.test/ws");
  url.searchParams.set("room", room);
  url.searchParams.set("role", role);
  if (name) url.searchParams.set("name", name);
  if (role === "viewer" && viewerKey) url.searchParams.set("viewer", viewerKey);
  const response = await SELF.fetch(url, { headers: { Upgrade: "websocket", "CF-Connecting-IP": ip } });
  expect(response.status).toBe(101);
  const ws = response.webSocket!;
  ws.accept();

  const inbox: Frame[] = [];
  const waiters: Array<(f: Frame) => void> = [];
  ws.addEventListener("message", (event) => {
    if (typeof event.data !== "string" || event.data === "pong") return;
    const frame = JSON.parse(event.data) as Frame;
    const waiter = waiters.shift();
    if (waiter) waiter(frame);
    else inbox.push(frame);
  });

  const next = (): Promise<Frame> => {
    const queued = inbox.shift();
    if (queued) return Promise.resolve(queued);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("timed out waiting for a frame")), 2000);
      waiters.push((f) => {
        clearTimeout(timer);
        resolve(f);
      });
    });
  };
  const until = async (type: string): Promise<Frame> => {
    for (;;) {
      const frame = await next();
      if (frame.type === type) return frame;
    }
  };
  const send = (frame: Frame) => ws.send(JSON.stringify(frame));
  return { ws, next, until, send };
}

function roomStub(room: string) {
  const rooms = (env as unknown as { ROOMS: DurableObjectNamespace<RoomDO> }).ROOMS;
  return rooms.get(rooms.idFromName(room));
}

/** What /share and the app do before anyone can go live. */
async function issue(room: string) {
  expect(await roomStub(room).createFromDiscord(TOKEN, "Someone")).toBe(true);
}

async function snapshot(room: string) {
  const response = await SELF.fetch(`https://peek.test/snapshot?room=${room}`);
  return (await response.json()) as { hostName: string; live: boolean; viewers: number };
}

describe("room signaling", () => {
  it("rejects a non-websocket request", async () => {
    const response = await SELF.fetch("https://peek.test/ws?room=abc123&role=host");
    expect(response.status).toBe(426);
  });

  it("only lets rooms made by /share or the app go live", async () => {
    const room = "justvisit";
    const viewer = await open(room, "viewer", "Ana");
    await viewer.until("state");
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Anyone", session: "s1" });
    await expect(host.until("error")).resolves.toMatchObject({ code: "not-issued" });
    expect(await snapshot(room)).toMatchObject({ live: false });

    // Asking again changes nothing: the attempt did not claim the room.
    await issue(room);
    host.send({ type: "host", token: TOKEN, name: "Owner", session: "s2" });
    await host.until("hosted");
    expect(await snapshot(room)).toMatchObject({ live: true, hostName: "Owner" });
  });

  it("tells an early viewer to wait, then flips to live when the host arrives", async () => {
    const room = "waitroom1";
    await issue(room);
    const viewer = await open(room, "viewer", "Ana");
    const state = await viewer.until("state");
    expect(state.live).toBe(false);
    expect(state.you).toBeTypeOf("string");
    expect(await snapshot(room)).toMatchObject({ live: false, viewers: 1 });

    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Joao", session: "abc" });
    const hosted = await host.until("hosted");
    expect((hosted.viewers as Array<{ name: string }>).map((v) => v.name)).toEqual(["Ana"]);

    const live = await viewer.until("state");
    expect(live).toMatchObject({ live: true, hostName: "Joao", session: "abc" });
    expect(await snapshot(room)).toMatchObject({ live: true, hostName: "Joao", viewers: 1 });
  });

  it("relays SDP and ICE between the host and one viewer, and only that viewer", async () => {
    const room = "relayroom";
    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Host", session: "s1" });
    await host.until("hosted");

    const a = await open(room, "viewer", "A");
    const aState = await a.until("state");
    const b = await open(room, "viewer", "B");
    await b.until("state");
    const joinedA = await host.until("viewer-joined");
    expect(joinedA.id).toBe(aState.you);
    await host.until("viewer-joined");

    host.send({ type: "signal", to: aState.you, data: { sdp: { type: "offer", sdp: "v=0" } } });
    const offer = await a.until("signal");
    expect(offer.from).toBe("host");
    expect(offer.data).toEqual({ sdp: { type: "offer", sdp: "v=0" } });

    a.send({ type: "signal", data: { candidate: { candidate: "cand", sdpMid: "0" } } });
    const cand = await host.until("signal");
    expect(cand.from).toBe(aState.you);

    // B must never see A's offer. Give it a moment to prove nothing shows up.
    b.send({ type: "name", name: "Bee" });
    let names: string[] = [];
    while (!names.includes("Bee")) {
      const frame = await b.until("viewers");
      names = (frame.viewers as Array<{ name: string }>).map((v) => v.name).sort();
    }
    expect(names).toEqual(["A", "Bee"]);
  });

  it("counts tabs from the same browser once while signaling every connection", async () => {
    const room = "sametabs";
    await issue(room);
    const viewerKey = "same_browser_viewer_123";
    const first = await open(room, "viewer", "Ana", viewerKey);
    const second = await open(room, "viewer", "Ana", viewerKey);
    const you = (await first.until("state")).you as string;
    expect(await second.until("state")).toMatchObject({ you });
    expect(await snapshot(room)).toMatchObject({ viewers: 1 });

    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Host", session: "tabs" });
    const hosted = await host.until("hosted");
    expect(hosted.viewers).toEqual([{ id: you, name: "Ana" }]);
    const connections = hosted.connections as Array<{ id: string; name: string }>;
    expect(connections).toHaveLength(2);
    expect(new Set(connections.map(({ id }) => id)).size).toBe(2);
  });

  it("never tells anyone a viewer's browser key, which would let them pose as that viewer", async () => {
    const room = "secretkey";
    await issue(room);
    const viewerKey = "private_browser_key_123456";
    const ana = await open(room, "viewer", "Ana", viewerKey);
    const state = await ana.until("state");
    const other = await open(room, "viewer", "Bia", "another_browser_key_654321");
    const seen = await other.until("state");
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Host", session: "keys" });
    const hosted = await host.until("hosted");
    expect(JSON.stringify([state, seen, hosted])).not.toContain(viewerKey);

    // Posing with what is shown in the list does not rename the other person.
    const impostor = await open(room, "viewer", undefined, state.you as string);
    await impostor.until("state");
    impostor.send({ type: "name", name: "Impostor" });
    let names: string[] = [];
    while (!names.includes("Impostor")) {
      names = ((await other.until("viewers")).viewers as Array<{ name: string }>).map((v) => v.name).sort();
    }
    expect(names).toEqual(["Ana", "Bia", "Impostor"]);
  });

  it("gives relay access only to the streamer and to people connected to watch", async () => {
    const room = "relaypass";
    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Host", session: "pass" });
    await host.until("hosted");
    const viewer = await open(room, "viewer", "Ana");
    const pass = (await viewer.until("state")).pass as string;
    expect(pass).toMatch(/^[a-z0-9]{32}$/);
    const second = await open(room, "viewer", "Bia");
    expect((await second.until("state")).pass).not.toBe(pass);

    const stub = roomStub(room);
    expect(await stub.relayAccess("")).toEqual({ live: true, session: "pass", relay: false });
    expect(await stub.relayAccess("", "0".repeat(32))).toMatchObject({ relay: false });
    expect(await stub.relayAccess("wrongtoken_wrongtoken_wrong")).toMatchObject({ relay: false });
    expect(await stub.relayAccess("", pass)).toMatchObject({ relay: true });
    expect(await stub.relayAccess(TOKEN)).toMatchObject({ relay: true });

    // Leaving takes the pass along.
    viewer.ws.close(1000, "bye");
    await vi.waitFor(async () => expect(await stub.relayAccess("", pass)).toMatchObject({ relay: false }));
  });

  it("does not count a viewer who is leaving, even while the socket is still listed", async () => {
    const room = "whoisleft";
    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Host", session: "left" });
    await host.until("hosted");
    const ana = await open(room, "viewer", "Ana", "ana_browser_key_123456");
    const pass = (await ana.until("state")).pass as string;
    await (await open(room, "viewer", "Bia", "bia_browser_key_123456")).until("state");
    const names = (frame: Frame) => (frame.viewers as Array<{ name: string }>).map((v) => v.name);
    // Both are in before either leaves.
    while (names(await host.until("viewers")).length < 2);

    // Cloudflare may still return a closing socket from getWebSockets while it says goodbye.
    // Calling the handler on a listed socket stands for that.
    const stub = roomStub(room);
    await runInDurableObject(stub, async (instance, state) => {
      const leaving = state
        .getWebSockets("viewer")
        .find((ws) => (ws.deserializeAttachment() as { name: string }).name === "Ana")!;
      await instance.webSocketClose(leaving, 1001);
    });
    await host.until("viewer-left");
    expect(names(await host.until("viewers"))).toEqual(["Bia"]);
    expect(await snapshot(room)).toMatchObject({ viewers: 1 });
    expect(await stub.relayAccess("", pass)).toMatchObject({ relay: false });
  });
  it("answers the goodbye of whoever closes, so the socket does not linger", async () => {
    const room = "goodbyes";
    await issue(room);
    const viewer = await open(room, "viewer", "Ana");
    await viewer.until("state");
    const closed = new Promise<number>((resolve) => viewer.ws.addEventListener("close", (e) => resolve(e.code)));
    viewer.ws.close(4000, "done");
    const timeout = new Promise<string>((resolve) => setTimeout(() => resolve("no answer"), 1000));
    expect(await Promise.race([closed, timeout])).toBe(4000);
  });

  it("gives each viewer connection a few relay credentials per hour", async () => {
    const room = "relaylimit";
    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Host", session: "limit" });
    await host.until("hosted");
    const watch = async (key: string) => {
      const viewer = await open(room, "viewer", "Ana", key);
      return { viewer, pass: (await viewer.until("state")).pass as string };
    };
    const ana = await watch("ana_browser_key_123456");
    const stub = roomStub(room);
    const relay = async (pass: string, token = "") => (await stub.relayAccess(token, pass)).relay;

    // Asked all at once: the count cannot be raced past.
    const answers = await Promise.all(Array.from({ length: 8 }, () => relay(ana.pass)));
    expect(answers.filter(Boolean)).toHaveLength(5);

    // A new name does not start the count again.
    ana.viewer.send({ type: "name", name: "Bia" });
    await vi.waitFor(async () =>
      expect(
        await runInDurableObject(stub, (_, state) =>
          state.getWebSockets("viewer").map((ws) => (ws.deserializeAttachment() as { name: string }).name)
        )
      ).toEqual(["Bia"])
    );
    expect(await relay(ana.pass)).toBe(false);

    // Others are not affected, and neither is the streamer.
    expect(await relay((await watch("other_browser_key_65432")).pass)).toBe(true);
    for (let index = 0; index < 8; index += 1) expect(await relay("", TOKEN)).toBe(true);
    // Nor is the streamer's token held back by a spent pass sent along with it.
    expect(await relay(ana.pass, TOKEN)).toBe(true);

    // An hour later the same connection may ask again.
    await runInDurableObject(stub, (_, state) => {
      for (const ws of state.getWebSockets("viewer")) {
        const att = ws.deserializeAttachment() as { pass: string; relayedSince?: number };
        if (att.pass === ana.pass) ws.serializeAttachment({ ...att, relayedSince: Date.now() - 60 * 60 * 1000 });
      }
    });
    const later = await Promise.all(Array.from({ length: 8 }, () => relay(ana.pass)));
    expect(later.filter(Boolean)).toHaveLength(5);
  });

  it("keeps the start time when the same live comes back, and renews it for a new one", async () => {
    const room = "startkept";
    await issue(room);
    const stored = () =>
      runInDurableObject(roomStub(room), (_, state) => state.storage.get<{ startedAt: number; live: boolean }>("state"));
    /** Pretends the live started long ago, so that a new time cannot be mistaken for it. */
    const backdate = () =>
      runInDurableObject(roomStub(room), async (_, state) => {
        const saved = await state.storage.get<Record<string, unknown>>("state");
        await state.storage.put("state", { ...saved, startedAt: 1000 });
      });
    const goLive = async (session: string) => {
      const host = await open(room, "host");
      host.send({ type: "host", token: TOKEN, name: "Host", session });
      await host.until("hosted");
      return host;
    };

    const first = await goLive("one");
    expect((await stored())!.startedAt).toBeGreaterThan(1000);
    await backdate();
    // A dropped connection, not a Stop: the live is still on while the host comes back.
    first.ws.close(4000, "dropped");
    await vi.waitFor(async () =>
      expect(
        await runInDurableObject(roomStub(room), (_, state) => state.storage.get<number>("hostEndsAt"))
      ).toBeDefined()
    );
    const back = await goLive("one");
    expect(await stored()).toMatchObject({ live: true, startedAt: 1000 });

    // Another session replaces the live.
    const other = await goLive("two");
    expect((await stored())!.startedAt).toBeGreaterThan(1000);

    // Stopped and started again, even with the same session, is a new live.
    await backdate();
    other.send({ type: "stop" });
    await vi.waitFor(async () => expect(await stored()).toMatchObject({ live: false }));
    await goLive("two");
    expect((await stored())!.startedAt).toBeGreaterThan(1000);
    back.ws.close(1000, "done");
  });

  it("keeps only a few host connections that have not proved who they are", async () => {
    const room = "idlehosts";
    await issue(room);
    const idle = [];
    for (let index = 0; index < 12; index += 1) idle.push(await open(room, "host"));
    const open_ = () =>
      runInDurableObject(
        roomStub(room),
        (_, ctx) => ctx.getWebSockets("host").filter((ws) => ws.readyState === WebSocket.OPEN).length
      );
    expect(await open_()).toBe(MAX_PENDING_HOSTS);

    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Owner", session: "s1" });
    await host.until("hosted");
    expect(await snapshot(room)).toMatchObject({ live: true, hostName: "Owner" });
    // The one on the air does not count against the others, nor is it closed by newcomers.
    for (let index = 0; index < 8; index += 1) await open(room, "host");
    expect(await open_()).toBe(MAX_PENDING_HOSTS + 1);
    expect(await snapshot(room)).toMatchObject({ live: true, hostName: "Owner" });
  });

  it("does not let someone opening many host connections push the streamer out", async () => {
    const room = "hostflood";
    await issue(room);
    // The streamer connects, and the flood arrives before they say who they are.
    const streamer = await open(room, "host", undefined, undefined, "198.51.100.7");
    for (let index = 0; index < 20; index += 1) await open(room, "host", undefined, undefined, "203.0.113.66");
    streamer.send({ type: "host", token: TOKEN, name: "Owner", session: "s1" });
    await streamer.until("hosted");
    expect(await snapshot(room)).toMatchObject({ live: true, hostName: "Owner" });
  });

  it("ignores what arrives on a host connection that was already closed", async () => {
    const room = "closedhost";
    await issue(room);
    await open(room, "host");
    await runInDurableObject(roomStub(room), async (instance, ctx) => {
      const ws = ctx.getWebSockets("host")[0]!;
      ws.close(1008, "too many");
      await instance.webSocketMessage(ws, JSON.stringify({ type: "host", token: TOKEN, name: "H", session: "s1" }));
    });
    expect(await snapshot(room)).toMatchObject({ live: false });
  });

  it("does not let anyone pose as a viewer who came without a browser key", async () => {
    const room = "nokeyroom";
    await issue(room);
    const ana = await open(room, "viewer", "Ana");
    const shown = (await ana.until("state")).you as string;
    const impostor = await open(room, "viewer", undefined, shown);
    await impostor.until("state");
    impostor.send({ type: "name", name: "Impostor" });
    let names: string[] = [];
    while (!names.includes("Impostor")) {
      names = ((await ana.until("viewers")).viewers as Array<{ name: string }>).map((v) => v.name).sort();
    }
    expect(names).toEqual(["Ana", "Impostor"]);
  });

  it("discards only a room that never went live, and only for its owner", async () => {
    const room = "discarded";
    await issue(room);
    const stub = roomStub(room);
    expect(await stub.discard("wrongtoken_wrongtoken_wrong")).toBe(false);
    expect(await stub.discard(TOKEN)).toBe(true);
    expect(await runInDurableObject(stub, async (_, ctx) => (await ctx.storage.list()).size)).toBe(0);

    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "H", session: "s1" });
    await host.until("hosted");
    host.send({ type: "stop" });
    await vi.waitFor(async () => expect(await snapshot(room)).toMatchObject({ live: false }));
    expect(await stub.discard(TOKEN)).toBe(false);
  });

  it("caps a private room at ten viewer connections", async () => {
    const room = "smallgroup";
    for (let index = 0; index < 10; index += 1) {
      const viewer = await open(room, "viewer", `Guest ${index + 1}`);
      await viewer.until("state");
    }
    const overflow = await open(room, "viewer", "Guest 11");
    await expect(overflow.until("error")).resolves.toMatchObject({ code: "full" });
    expect(await snapshot(room)).toMatchObject({ viewers: 10 });
  });

  it("refuses a second host with the wrong token, and hands over to the same token in a new tab", async () => {
    const room = "ownership";
    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "Owner", session: "s1" });
    await host.until("hosted");

    const impostor = await open(room, "host");
    impostor.send({ type: "host", token: "someoneelse_someoneelse_x", name: "Nope", session: "s2" });
    const refused = await impostor.until("error");
    expect(refused.code).toBe("taken");
    expect(await snapshot(room)).toMatchObject({ live: true, hostName: "Owner" });

    const newTab = await open(room, "host");
    newTab.send({ type: "host", token: TOKEN, name: "Owner", session: "s3" });
    const replaced = await host.until("error");
    expect(replaced.code).toBe("replaced");
    await newTab.until("hosted");
    expect(await snapshot(room)).toMatchObject({ live: true });
  });

  it("ends the stream for viewers when the host disconnects", async () => {
    const room = "byebye";
    await issue(room);
    const host = await open(room, "host");
    host.send({ type: "host", token: TOKEN, name: "H", session: "s1" });
    await host.until("hosted");
    const viewer = await open(room, "viewer");
    await viewer.until("state");
    await host.until("viewer-joined");

    host.ws.close(1000, "done");
    const ended = await viewer.until("ended");
    expect(ended.type).toBe("ended");
    expect(await snapshot(room)).toMatchObject({ live: false, viewers: 1 });
  });
});
