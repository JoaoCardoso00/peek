import { describe, expect, it } from "vitest";
import { discordAvatarUrl, discordRoomMessage, handleDiscordInteraction, verifyDiscordSignature } from "../src/lib/discord";
import type { RoomDO } from "../src/do/room";

describe("Discord interactions", () => {
  it("verifies Discord's Ed25519 request signature", async () => {
    const keys = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
    const publicKey = hex(new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey)));
    const body = JSON.stringify({ type: 1 });
    const timestamp = "1724457600";
    const signature = hex(
      new Uint8Array(await crypto.subtle.sign("Ed25519", keys.privateKey, new TextEncoder().encode(timestamp + body)))
    );
    const headers = new Headers({ "x-signature-ed25519": signature, "x-signature-timestamp": timestamp });

    expect(await verifyDiscordSignature(headers, body, publicKey)).toBe(true);
    expect(await verifyDiscordSignature(headers, `${body} `, publicKey)).toBe(false);
  });

  it("answers Discord's signed ping and rejects commands from another guild", async () => {
    const keys = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
    const publicKey = hex(new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey)));
    const bindings = {
      DISCORD_PUBLIC_KEY: publicKey,
      DISCORD_GUILD_IDS: "friends, second-server",
      ROOMS: {} as DurableObjectNamespace<RoomDO>
    };

    const ping = await signedRequest({ type: 1 }, keys.privateKey);
    const pingResponse = await handleDiscordInteraction(ping, bindings, () => undefined);
    expect(await pingResponse.json()).toEqual({ type: 1 });

    const outsider = await signedRequest(
      {
        type: 2,
        id: "1",
        application_id: "2",
        token: "x",
        guild_id: "somewhere-else",
        channel_id: "3",
        data: { name: "share" }
      },
      keys.privateKey
    );
    const outsiderResponse = await handleDiscordInteraction(outsider, bindings, () => undefined);
    expect(await outsiderResponse.json()).toMatchObject({
      type: 4,
      data: { content: "This private Keep bot only works in its configured servers." }
    });

    const allowed = await signedRequest(
      {
        type: 2,
        id: "1",
        application_id: "2",
        token: "x",
        guild_id: "second-server",
        channel_id: "3",
        data: { name: "share" }
      },
      keys.privateKey
    );
    const allowedResponse = await handleDiscordInteraction(allowed, bindings, () => undefined);
    expect(await allowedResponse.json()).toMatchObject({
      type: 4,
      data: { content: "The Keep bot is missing its bot token or cannot see this channel." }
    });
  });

  it("gives the app download link with /app, only in allowed servers", async () => {
    const keys = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
    const bindings = {
      DISCORD_PUBLIC_KEY: hex(new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey))),
      DISCORD_GUILD_IDS: "friends",
      ROOMS: {} as DurableObjectNamespace<RoomDO>
    };
    const ask = async (guild_id: string, extra: Partial<Record<"APP_DOWNLOAD_URL", string>> = {}) => {
      const request = await signedRequest(
        { type: 2, id: "1", application_id: "2", token: "x", guild_id, channel_id: "3", data: { name: "app" } },
        keys.privateKey
      );
      const response = await handleDiscordInteraction(request, { ...bindings, ...extra }, () => undefined);
      return (await response.json()) as { data: { flags: number; components?: Array<{ components: Array<{ url: string }> }> } };
    };

    const answer = await ask("friends");
    expect(answer.data.flags).toBe(64);
    expect(answer.data.components![0]!.components[0]!.url).toBe("https://github.com/lendasumida/keep-app/releases/latest");
    const custom = await ask("friends", { APP_DOWNLOAD_URL: "https://example.com/keep.exe" });
    expect(custom.data.components![0]!.components[0]!.url).toBe("https://example.com/keep.exe");
    expect((await ask("somewhere-else")).data.components).toBeUndefined();
  });

  it("refuses an oversized interaction, and still takes a large real one", async () => {
    const keys = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
    const bindings = {
      DISCORD_PUBLIC_KEY: hex(new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey))),
      ROOMS: {} as DurableObjectNamespace<RoomDO>
    };
    const send = async (padding: number) => {
      const request = await signedRequest({ type: 1, padding: "x".repeat(padding) }, keys.privateKey);
      return (await handleDiscordInteraction(request, bindings, () => undefined)).status;
    };

    // A member with every role a server can hold is a few kilobytes.
    expect(await send(30_000)).toBe(200);
    expect(await send(70_000)).toBe(413);
  });

  it("builds live, waiting, and ended room cards", () => {
    const base = { hostName: "Ana", session: "s1", viewers: 0 };
    const waiting = discordRoomMessage({ ...base, live: false, started: false }, "https://peek.example/s/abc123");
    const live = discordRoomMessage({ ...base, live: true, started: true, viewers: 2 }, "https://peek.example/s/abc123");
    const ended = discordRoomMessage({ ...base, live: false, started: true }, "https://peek.example/s/abc123");

    expect(waiting.embeds[0]!.title).toBe("Getting ready to share");
    expect(live.embeds[0]!).toMatchObject({
      author: { name: "Ana" },
      title: "Is sharing their screen",
      description: "2 people watching"
    });
    expect(ended.embeds[0]!.title).toBe("Stream ended");
    // The room, and with it the link, is deleted after a week without use.
    expect(ended.embeds[0]!.description).toBe("They can start again from the same private link for up to 7 days.");
  });

  it("puts the sharer's photo beside their name and leaves the stream picture out", () => {
    const avatarUrl = "https://cdn.discordapp.com/avatars/1/abc.png?size=128";
    const card = discordRoomMessage(
      { hostName: "Ana", session: "s1", viewers: 1, live: true, started: true, avatarUrl },
      "https://keep.example/s/abc123"
    );
    expect(card.embeds[0]!.author).toEqual({ name: "Ana", icon_url: avatarUrl });
    expect(card.embeds[0]!).not.toHaveProperty("image");
    expect(card.embeds[0]!).not.toHaveProperty("thumbnail");
  });

  it("picks the server avatar, then the profile avatar, then Discord's default", () => {
    const cdn = "https://cdn.discordapp.com";
    const user = { id: "80351110224678912", avatar: "profile", discriminator: "0" };
    expect(discordAvatarUrl({ guild_id: "42", member: { avatar: "server", user } })).toBe(
      `${cdn}/guilds/42/users/${user.id}/avatars/server.png?size=128`
    );
    expect(discordAvatarUrl({ guild_id: "42", member: { avatar: null, user } })).toBe(
      `${cdn}/avatars/${user.id}/profile.png?size=128`
    );
    const index = Number((BigInt(user.id) >> 22n) % 6n);
    expect(discordAvatarUrl({ user: { ...user, avatar: null } })).toBe(`${cdn}/embed/avatars/${index}.png`);
    expect(discordAvatarUrl({ user: { ...user, avatar: null, discriminator: "1337" } })).toBe(
      `${cdn}/embed/avatars/2.png`
    );
    expect(discordAvatarUrl({ user: { username: "no-id" } })).toBeUndefined();
  });

  it("saves the photo of whoever ran /share with the new room", async () => {
    const keys = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
    const created: unknown[][] = [];
    const bindings = {
      DISCORD_PUBLIC_KEY: hex(new Uint8Array(await crypto.subtle.exportKey("raw", keys.publicKey))),
      DISCORD_GUILD_IDS: "42",
      DISCORD_BOT_TOKEN: "token",
      ROOMS: {
        idFromName: () => "id",
        get: () => ({
          createFromDiscord: async (...args: unknown[]) => {
            created.push(args);
            return true;
          }
        })
      } as unknown as DurableObjectNamespace<RoomDO>
    };
    const request = await signedRequest(
      {
        type: 2,
        id: "1",
        application_id: "2",
        token: "x",
        guild_id: "42",
        channel_id: "3",
        data: { name: "share" },
        member: { nick: "Aninha", user: { id: "7", avatar: "abc", username: "ana" } }
      },
      keys.privateKey
    );
    const response = await handleDiscordInteraction(request, bindings, () => undefined);
    expect(response.status).toBe(200);
    expect(created[0]!.slice(1)).toEqual([
      "Aninha",
      "https://cdn.discordapp.com/avatars/7/abc.png?size=128",
      // Where and who, so the app can list the stream for the same server.
      { guildId: "42", hostId: "7", roomId: expect.any(String), roomUrl: expect.stringContaining("/s/") },
      "7"
    ]);
  });
});

async function signedRequest(payload: unknown, privateKey: CryptoKey): Promise<Request> {
  const body = JSON.stringify(payload);
  const timestamp = "1724457600";
  const signature = hex(
    new Uint8Array(await crypto.subtle.sign("Ed25519", privateKey, new TextEncoder().encode(timestamp + body)))
  );
  return new Request("https://peek.test/api/discord/interactions", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-signature-ed25519": signature,
      "x-signature-timestamp": timestamp
    },
    body
  });
}

function hex(bytes: Uint8Array): string {
  return [...bytes].map((byte) => byte.toString(16).padStart(2, "0")).join("");
}
