import { env, runInDurableObject } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import { APP_REDIRECT_URI, handleAppRequest, type AppBindings } from "../src/lib/app";

const APP_ID = "111";
/** The channel where streams are announced. */
const CHANNEL = "777";

const bindings: AppBindings = {
  ROOMS: (env as unknown as AppBindings).ROOMS,
  DISCORD_APPLICATION_ID: APP_ID,
  DISCORD_CLIENT_SECRET: "secret",
  DISCORD_BOT_TOKEN: "bot",
  DISCORD_GUILD_IDS: "888, 999",
  DISCORD_ANNOUNCE_CHANNEL_ID: CHANNEL
};

interface Call {
  url: string;
  init: RequestInit | undefined;
}

/** A stand-in for Discord: each route answers with a status and a body. */
function discord(routes: Record<string, [number, unknown]>) {
  const calls: Call[] = [];
  const fetcher = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    calls.push({ url, init });
    const path = url.replace("https://discord.com/api/v10", "");
    const [status, body] = routes[`${init?.method ?? "GET"} ${path}`] ?? [404, {}];
    return Response.json(body, { status });
  }) as typeof fetch;
  return { calls, fetcher };
}

const me: [number, unknown] = [200, { application: { id: APP_ID }, user: { id: "42", username: "ana", global_name: "Ana" } }];

const goodRoutes: Record<string, [number, unknown]> = {
  "GET /oauth2/@me": me,
  // Not in the first server (the default 404), a member of the second.
  "GET /guilds/999/members/42": [200, { nick: "Aninha", avatar: null }],
  [`POST /channels/${CHANNEL}/messages`]: [200, { id: "7" }]
};

function post(path: string, body?: unknown, token?: string) {
  return new Request(`https://keep.example${path}`, {
    method: "POST",
    headers: token ? { Authorization: `Bearer ${token}` } : {},
    body: body === undefined ? undefined : JSON.stringify(body)
  });
}

describe("app login", () => {
  it("publishes only the public login settings", async () => {
    const response = await handleAppRequest(new Request("https://keep.example/api/app/oauth"), bindings);
    expect(await response.json()).toEqual({ clientId: APP_ID, redirectUri: APP_REDIRECT_URI });
  });

  it("trades a code for tokens and the person's name and photo", async () => {
    const { calls, fetcher } = discord({
      "POST /oauth2/token": [200, { access_token: "access", refresh_token: "refresh", expires_in: 600 }],
      "GET /oauth2/@me": me
    });
    const response = await handleAppRequest(
      post("/api/app/oauth", { code: "abc", codeVerifier: "v".repeat(43) }),
      bindings,
      fetcher
    );
    expect(await response.json()).toMatchObject({
      accessToken: "access",
      refreshToken: "refresh",
      expiresIn: 600,
      user: { id: "42", name: "Ana", avatarUrl: expect.stringContaining("cdn.discordapp.com") }
    });
    const form = new URLSearchParams(String(calls[0]!.init!.body));
    expect(form.get("redirect_uri")).toBe(APP_REDIRECT_URI);
    expect(form.get("code_verifier")).toBe("v".repeat(43));
  });

  it("refreshes a session", async () => {
    const { calls, fetcher } = discord({
      "POST /oauth2/token": [200, { access_token: "next", refresh_token: "again", expires_in: 600 }],
      "GET /oauth2/@me": me
    });
    const response = await handleAppRequest(post("/api/app/oauth", { refreshToken: "refresh" }), bindings, fetcher);
    expect(response.status).toBe(200);
    expect(new URLSearchParams(String(calls[0]!.init!.body)).get("grant_type")).toBe("refresh_token");
  });

  it("rejects an incomplete request and a refused code", async () => {
    const { fetcher } = discord({ "POST /oauth2/token": [400, { error: "invalid_grant" }] });
    expect((await handleAppRequest(post("/api/app/oauth", { code: "abc" }), bindings, fetcher)).status).toBe(400);
    const refused = await handleAppRequest(
      post("/api/app/oauth", { code: "abc", codeVerifier: "v".repeat(43) }),
      bindings,
      fetcher
    );
    expect(refused.status).toBe(401);
  });
});

describe("app request size", () => {
  it("limits the login request in bytes, before asking Discord anything", async () => {
    const { calls, fetcher } = discord({});
    // 3 000 letters, 6 000 bytes.
    for (const refreshToken of ["é".repeat(3000), "a".repeat(5000)]) {
      const response = await handleAppRequest(post("/api/app/oauth", { refreshToken }), bindings, fetcher);
      expect(response.status).toBe(413);
    }
    expect(calls).toEqual([]);
  });

  it("treats oversized room options as asking for nothing special", async () => {
    const { calls, fetcher } = discord(goodRoutes);
    const options = { listed: false, announce: false, padding: "x".repeat(5000) };
    const response = await handleAppRequest(post("/api/app/rooms", options, "access"), bindings, fetcher);
    expect(response.status).toBe(200);
    // Announced and listed, as when nothing is asked.
    expect(calls.some((call) => call.url.endsWith(`/channels/${CHANNEL}/messages`))).toBe(true);
    const { roomId } = (await response.json()) as { roomId: string };
    const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(roomId));
    expect(
      await runInDurableObject(room, (_, state) => state.storage.get<{ listing?: unknown }>("state"))
    ).toHaveProperty("listing.roomId", roomId);
  });
});

describe("app rooms", () => {
  it("lets a member stream without being in a voice channel, under their name in that server", async () => {
    // Discord would answer 404 for the voice state; nothing asks for it.
    const { calls, fetcher } = discord({
      ...goodRoutes,
      "GET /guilds/999/members/42": [200, { nick: "Aninha", avatar: "serverface" }]
    });
    const response = await handleAppRequest(post("/api/app/rooms", { announce: false }, "access"), bindings, fetcher);
    expect(response.status).toBe(200);
    expect(calls.some((call) => call.url.includes("voice-states"))).toBe(false);
    const { roomId, hostName, avatarUrl } = (await response.json()) as Record<string, string> & { roomId: string };
    expect(hostName).toBe("Aninha");
    expect(avatarUrl).toContain("/guilds/999/users/42/avatars/serverface");
    const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(roomId));
    expect(
      await runInDurableObject(room, (_, state) => state.storage.get<{ listing?: unknown }>("state"))
    ).toMatchObject({ listing: { guildId: "999", hostId: "42" }, hostId: "42" });
  });

  it("creates a room and posts its card in the announcement channel", async () => {
    const { calls, fetcher } = discord(goodRoutes);
    const response = await handleAppRequest(post("/api/app/rooms", undefined, "access"), bindings, fetcher);
    expect(response.status).toBe(200);
    const body = (await response.json()) as { roomId: string; token: string; roomUrl: string; hostName: string };
    expect(body.hostName).toBe("Aninha");
    expect(body.roomUrl).toBe(`https://keep.example/s/${body.roomId}`);
    expect(body.token).toHaveLength(32);

    const posts = calls.filter((call) => call.init?.method === "POST");
    expect(posts).toHaveLength(1);
    const sent = posts[0]!;
    expect(sent.url).toContain(`/channels/${CHANNEL}/messages`);
    expect(JSON.parse(String(sent.init!.body)).embeds[0].author.name).toBe("Aninha");

    const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(body.roomId));
    expect(await room.snapshot()).toMatchObject({ hostName: "Aninha", live: false });
  });

  it("needs a token issued to this application", async () => {
    const missing = await handleAppRequest(post("/api/app/rooms"), bindings, discord({}).fetcher);
    expect(missing.status).toBe(401);

    const foreign = discord({
      ...goodRoutes,
      "GET /oauth2/@me": [200, { application: { id: "another-app" }, user: { id: "42" } }]
    });
    const response = await handleAppRequest(post("/api/app/rooms", undefined, "access"), bindings, foreign.fetcher);
    expect(response.status).toBe(401);
    expect(foreign.calls).toHaveLength(1);
  });

  it("refuses members the server is still holding back", async () => {
    const later = new Date(Date.now() + 60_000).toISOString();
    for (const held of [{ pending: true }, { communication_disabled_until: later }]) {
      const { calls, fetcher } = discord({
        ...goodRoutes,
        "GET /guilds/999/members/42": [200, { nick: "Aninha", ...held }]
      });
      const response = await handleAppRequest(post("/api/app/rooms", undefined, "access"), bindings, fetcher);
      expect(response.status, JSON.stringify(held)).toBe(403);
      expect(((await response.json()) as { error: string }).error).toMatch(/^You cannot stream yet/);
      expect(calls.some((call) => call.init?.method === "POST")).toBe(false);
    }
  });

  it("lets a member stream again once the timeout is over", async () => {
    const { fetcher } = discord({
      ...goodRoutes,
      "GET /guilds/999/members/42": [
        200,
        { pending: false, communication_disabled_until: new Date(Date.now() - 60_000).toISOString() }
      ]
    });
    const response = await handleAppRequest(post("/api/app/rooms", { announce: false }, "access"), bindings, fetcher);
    expect(response.status).toBe(200);
  });

  it("refuses people outside the allowed servers", async () => {
    const outsider = discord({ "GET /oauth2/@me": me });
    const response = await handleAppRequest(post("/api/app/rooms", undefined, "access"), bindings, outsider.fetcher);
    expect(response.status).toBe(403);
    expect(outsider.calls.some((call) => call.init?.method === "POST")).toBe(false);
    expect(outsider.calls.every((call) => !/guilds\/(?!888|999)/.test(call.url))).toBe(true);
  });

  it("does not guess when Discord fails", async () => {
    const broken = discord({ ...goodRoutes, "GET /guilds/999/members/42": [500, {}] });
    const response = await handleAppRequest(post("/api/app/rooms", undefined, "access"), bindings, broken.fetcher);
    expect(response.status).toBe(502);
    expect(broken.calls.some((call) => call.init?.method === "POST")).toBe(false);
  });

  it("reports when the bot cannot post", async () => {
    const muted = discord({ ...goodRoutes, [`POST /channels/${CHANNEL}/messages`]: [403, {}] });
    const response = await handleAppRequest(post("/api/app/rooms", undefined, "access"), bindings, muted.fetcher);
    expect(response.status).toBe(502);
    expect(((await response.json()) as { error: string }).error).toMatch(/^The bot could not post/);
    // The app never got the room's token, so the room must not stay behind.
    const card = muted.calls.find((call) => call.init?.method === "POST")!;
    const roomId = /keep\.example\/s\/([a-z0-9]+)/.exec(String(card.init!.body))![1]!;
    const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(roomId));
    expect(await runInDurableObject(room, async (_, state) => (await state.storage.list()).size)).toBe(0);
  });

  it("posts nothing when the app asks, even if the bot cannot post", async () => {
    const muted = discord({ ...goodRoutes, [`POST /channels/${CHANNEL}/messages`]: [403, {}] });
    const response = await handleAppRequest(post("/api/app/rooms", { announce: false }, "access"), bindings, muted.fetcher);
    expect(response.status).toBe(200);
    expect(muted.calls.some((call) => call.init?.method === "POST")).toBe(false);
    const { roomId } = (await response.json()) as { roomId: string };
    const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(roomId));
    expect(await runInDurableObject(room, (_, state) => state.storage.get("discordMessages"))).toBeUndefined();
  });

  it("still refuses outsiders when nothing will be announced", async () => {
    const outsider = discord({ "GET /oauth2/@me": me });
    const response = await handleAppRequest(post("/api/app/rooms", { announce: false }, "access"), bindings, outsider.fetcher);
    expect(response.status).toBe(403);
  });

  it("is not configured without the announcement channel", async () => {
    const { calls, fetcher } = discord(goodRoutes);
    const response = await handleAppRequest(
      post("/api/app/rooms", undefined, "access"),
      { ...bindings, DISCORD_ANNOUNCE_CHANNEL_ID: undefined },
      fetcher
    );
    expect(response.status).toBe(503);
    expect(calls).toHaveLength(0);
  });
});

describe("app live list", () => {
  const withList: AppBindings = {
    ...bindings,
    DIRECTORY: (env as unknown as AppBindings).DIRECTORY
  };

  function watch(token?: string, extra: Record<string, string> = {}) {
    return new Request("https://keep.example/api/app/lives", {
      headers: { Upgrade: "websocket", ...(token ? { Authorization: `Bearer ${token}` } : {}), ...extra }
    });
  }

  async function firstList(response: Response) {
    const ws = response.webSocket!;
    const message = new Promise<string>((resolve) =>
      ws.addEventListener("message", (event) => resolve(String(event.data)), { once: true })
    );
    ws.accept();
    const list = JSON.parse(await message) as { lives: Array<{ roomId: string }> };
    ws.close(1000);
    return list.lives.map((live) => live.roomId);
  }

  it("needs a signed-in member of an allowed server", async () => {
    expect((await handleAppRequest(watch(), withList, discord({}).fetcher)).status).toBe(401);
    const outsider = discord({ "GET /oauth2/@me": me });
    expect((await handleAppRequest(watch("access"), withList, outsider.fetcher)).status).toBe(403);
    const plain = new Request("https://keep.example/api/app/lives", { headers: { Authorization: "Bearer access" } });
    expect((await handleAppRequest(plain, withList, discord(goodRoutes).fetcher)).status).toBe(426);
  });

  it("lists only the servers the person belongs to, whatever the client claims", async () => {
    const directory = withList.DIRECTORY!.get(withList.DIRECTORY!.idFromName("lives"));
    const rooms = withList.ROOMS;
    // Real rooms, so the directory finds them still live when it checks.
    for (const [roomId, guildId] of [
      ["apimine1", "999"],
      ["apiother", "888"]
    ] as const) {
      const room = rooms.get(rooms.idFromName(roomId));
      const token = "hostsecret_hostsecret_hostsecret";
      await room.createFromDiscord(token, "Ana", undefined, { roomId, guildId, hostId: "42", roomUrl: "https://x" });
      const response = await room.fetch(`https://room/ws?room=${roomId}&role=host`, { headers: { Upgrade: "websocket" } });
      const host = response.webSocket!;
      const hosted = new Promise((resolve) => host.addEventListener("message", resolve, { once: true }));
      host.accept();
      host.send(JSON.stringify({ type: "host", token, name: "Ana", session: "s" }));
      await hosted;
      await directory.publish((await room.presence())!);
    }
    const response = await handleAppRequest(
      watch("access", { "x-keep-guilds": "888,999" }),
      withList,
      discord(goodRoutes).fetcher
    );
    expect(response.status).toBe(101);
    expect(await firstList(response)).toEqual(["apimine1"]);
  });

  it("keeps a stream out of the list when the app asks", async () => {
    for (const [body, listed] of [
      [{ listed: false }, false],
      [{ listed: true }, true],
      [undefined, true]
    ] as const) {
      const response = await handleAppRequest(
        post("/api/app/rooms", body, "access"),
        withList,
        discord(goodRoutes).fetcher
      );
      const { roomId } = (await response.json()) as { roomId: string };
      const room = withList.ROOMS.get(withList.ROOMS.idFromName(roomId));

      const stored = await runInDurableObject(room, (_, state) =>
        state.storage.get<{ listing?: unknown; hostId?: string }>("state")
      );
      expect(Boolean(stored?.listing)).toBe(listed);
      // Relay traffic is counted for the streamer even when the live is not listed.
      expect(stored?.hostId).toBe("42");
    }
  });
});

describe("app relay usage", () => {
  const turn: AppBindings = {
    ...bindings,
    CF_TURN_KEY_ID: "key",
    CF_TURN_API_TOKEN: "turn-token",
    CF_ACCOUNT_ID: "a".repeat(32),
    CF_ANALYTICS_API_TOKEN: "analytics-token",
    TURN_EGRESS_LIMIT_GB: "750"
  };

  function get(token?: string) {
    return new Request("https://keep.example/api/app/usage", {
      headers: token ? { Authorization: `Bearer ${token}` } : {}
    });
  }

  /** Discord and the Cloudflare analytics API. `bytes` undefined means analytics is down. */
  function services(bytes?: number) {
    const calls: string[] = [];
    const fetcher = (async (input: RequestInfo | URL) => {
      const url = String(input);
      calls.push(url);
      if (url.endsWith("/oauth2/@me")) return Response.json(me[1]);
      if (bytes === undefined) return Response.json({}, { status: 500 });
      return Response.json({
        data: { viewer: { accounts: [{ usage: [{ sum: { egressBytes: bytes } }] }] } }
      });
    }) as typeof fetch;
    return { calls, fetcher };
  }

  it("reports what was used and the limit, without any secret", async () => {
    const response = await handleAppRequest(get("access"), turn, services(12_000_000_000).fetcher);
    expect(response.status).toBe(200);
    const text = await response.text();
    expect(JSON.parse(text)).toEqual({
      state: "ok",
      usedBytes: 12_000_000_000,
      limitBytes: 750_000_000_000,
      windowDays: 31,
      owner: false
    });
    expect(text).not.toContain("token");
  });

  it("says when the limit was reached or cannot be verified", async () => {
    const full = await handleAppRequest(get("access"), turn, services(750_000_000_000).fetcher);
    expect(await full.json()).toMatchObject({ state: "blocked" });
    const down = await handleAppRequest(get("access"), turn, services().fetcher);
    expect(await down.json()).toMatchObject({ state: "unknown", usedBytes: null });
  });

  it("says when there is no Cloudflare TURN", async () => {
    const { calls, fetcher } = services(1);
    const response = await handleAppRequest(get("access"), bindings, fetcher);
    expect(await response.json()).toMatchObject({ state: "off", usedBytes: null });
    // Who the person is and who owns the app, but no analytics.
    expect(calls.some((url) => url.includes("graphql"))).toBe(false);
  });

  it("needs a signed-in person before touching analytics", async () => {
    const { calls, fetcher } = services(1);
    expect((await handleAppRequest(get(), turn, fetcher)).status).toBe(401);
    expect(calls).toHaveLength(0);
    const refused = discord({ "GET /oauth2/@me": [401, {}] });
    expect((await handleAppRequest(get("old"), turn, refused.fetcher)).status).toBe(401);
    expect(refused.calls).toHaveLength(1);
  });
});
