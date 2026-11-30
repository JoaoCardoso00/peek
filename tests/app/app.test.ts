import { SELF, env } from "cloudflare:test";
import { describe, expect, it } from "vitest";
import type { RoomDO } from "../../src/do/room";

const TOKEN = "hostsecret_hostsecret_hostsecret";

async function hostRoom(room: string, name: string) {
  const rooms = (env as unknown as { ROOMS: DurableObjectNamespace<RoomDO> }).ROOMS;
  await rooms.get(rooms.idFromName(room)).createFromDiscord(TOKEN, name);
  const response = await SELF.fetch(`https://peek.test/ws?room=${room}&role=host`, {
    headers: { Upgrade: "websocket" }
  });
  expect(response.status).toBe(101);
  const ws = response.webSocket!;
  ws.accept();
  const hosted = new Promise<void>((resolve) => {
    ws.addEventListener("message", (event) => {
      if (typeof event.data === "string" && JSON.parse(event.data).type === "hosted") resolve();
    });
  });
  ws.send(JSON.stringify({ type: "host", token: TOKEN, name, session: "sess1" }));
  await hosted;
  return ws;
}

describe("built app", () => {
  it("answers the health check", async () => {
    const response = await SELF.fetch("https://peek.test/health");
    expect(await response.json()).toEqual({ ok: true });
  });

  // Static files (/banner.png, /icon.svg) are answered by Cloudflare's asset layer before the
  // Worker runs, which SELF.fetch bypasses, so they are not asserted here.

  it("404s a malformed room id", async () => {
    const response = await SELF.fetch("https://peek.test/s/NOPE!");
    expect(response.status).toBe(404);
  });

  it("renders the private Discord room claim page", async () => {
    const response = await SELF.fetch("https://peek.test/claim/abc123");
    expect(response.status).toBe(200);
    expect(await response.text()).toContain("Abrindo a sua sala");
  });

  it("renders the landing page with Open Graph tags", async () => {
    const response = await SELF.fetch("https://peek.test/");
    expect(response.status).toBe(200);
    const html = await response.text();
    expect(html).toContain('property="og:title"');
    expect(html).toContain("https://peek.test/banner.png");
    expect(html).toContain("/share");
    expect(html).toContain("keep-app/releases/latest");
  });

  it("renders a room page whose embed changes once the host is live", async () => {
    const before = await (await SELF.fetch("https://peek.test/s/embedroom")).text();
    expect(before).toContain("Tela de Alguém");
    expect(before).toContain("#5865f2");

    const ws = await hostRoom("embedroom", "Joao");
    const after = await (await SELF.fetch("https://peek.test/s/embedroom")).text();
    expect(after).toContain("Joao está transmitindo a tela");
    expect(after).toContain("#da373c");
    expect(after).toContain("https://peek.test/banner.png");
    ws.close(1000, "done");
  });

  it("serves the privacy notice and keeps relay credentials for live rooms", async () => {
    const privacy = await SELF.fetch("https://peek.test/privacidade");
    expect(privacy.status).toBe(200);
    const notice = await privacy.text();
    expect(notice).toContain("32 dias");
    expect(notice).toContain("A sala é apagada depois de 7 dias sem uso.");
    const ws = await hostRoom("icelive", "Joao");
    const body = (await (await SELF.fetch("https://peek.test/api/ice?room=icelive")).json()) as { session?: string };
    expect(body.session).toBe("sess1");
    ws.close(1000, "done");
  });

  it("hands the relay only to the streamer and to someone connected to watch", async () => {
    const ws = await hostRoom("relayroute", "Ana");
    const viewer = (
      await SELF.fetch("https://peek.test/ws?room=relayroute&role=viewer", { headers: { Upgrade: "websocket" } })
    ).webSocket!;
    viewer.accept();
    const pass = await new Promise<string>((resolve) =>
      viewer.addEventListener("message", (event) => {
        const frame = JSON.parse(String(event.data)) as { type: string; pass?: string };
        if (frame.type === "state") resolve(frame.pass!);
      })
    );
    const relayed = async (headers: Record<string, string>) => {
      const response = await SELF.fetch("https://peek.test/api/ice?room=relayroute", { headers });
      const body = (await response.json()) as { iceServers: Array<{ urls: string | string[] }> };
      return body.iceServers.some((server) => [server.urls].flat().some((url) => url.startsWith("turn:")));
    };
    expect(await relayed({})).toBe(false);
    expect(await relayed({ "x-peek-pass": "0".repeat(32) })).toBe(false);
    expect(await relayed({ "x-peek-token": "wrongtoken_wrongtoken_wrong" })).toBe(false);
    expect(await relayed({ "x-peek-token": TOKEN })).toBe(true);
    expect(await relayed({ "x-peek-pass": pass })).toBe(true);
    viewer.close(1000, "done");
    ws.close(1000, "done");
  });

  it("returns ICE servers", async () => {
    const response = await SELF.fetch("https://peek.test/api/ice");
    const body = (await response.json()) as { iceServers: Array<{ urls: string }> };
    expect(body.iceServers[0]?.urls).toContain("stun:");
  });

  it("no longer takes or serves pictures of a live", async () => {
    const url = "https://peek.test/t/thumbroom/thumb.jpg";
    const ws = await hostRoom("thumbroom", "H");
    const upload = await SELF.fetch(url, {
      method: "PUT",
      headers: { "content-type": "image/jpeg", "x-peek-token": TOKEN },
      body: new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 1, 2, 3])
    });
    expect(upload.status).toBe(404);
    expect((await SELF.fetch(url, { redirect: "manual" })).status).toBe(404);
    ws.close(1000, "done");
  });

  it("rejects bad room ids on the websocket entry", async () => {
    const response = await SELF.fetch("https://peek.test/ws?room=NOPE!&role=host", { headers: { Upgrade: "websocket" } });
    expect(response.status).toBe(400);
  });
});
