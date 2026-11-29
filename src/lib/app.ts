/**
 * API used by the Windows app (keep-app).
 *
 * GET  /api/app/oauth  public settings the app needs to start the Discord login
 * POST /api/app/oauth  trades a login code (or refresh token) for tokens; the client secret stays here
 * POST /api/app/rooms  creates a room and posts its card in the chat of the voice channel the person is in;
 *                      { "listed": false } keeps it out of the live list
 * GET  /api/app/lives  WebSocket with who is live in the servers the person belongs to
 * GET  /api/app/usage  how much of the Cloudflare TURN allowance was used, for anyone signed in to the app
 */
import { GUILDS_HEADER } from "../do/directory";
import {
  DISCORD_API,
  configuredGuildIds,
  createRoom,
  discordAvatarUrl,
  discordHeaders,
  postRoomCard,
  type DiscordBindings,
  type DiscordUser
} from "./discord";
import { turnUsage, type IceEnv } from "./ice";
import { safeName } from "./names";

/** Where the app listens for Discord's answer. Must be listed under OAuth2 Redirects in the portal. */
export const APP_REDIRECT_URI = "http://127.0.0.1:53682/callback";

const MAX_BODY = 4_096;
const CODE = /^[A-Za-z0-9._-]{1,512}$/;
const CODE_VERIFIER = /^[A-Za-z0-9._~-]{43,128}$/;

type Fetcher = typeof fetch;

export interface AppBindings extends DiscordBindings, IceEnv {
  DISCORD_APPLICATION_ID?: string;
  DISCORD_CLIENT_SECRET?: string;
}

export async function handleAppRequest(request: Request, bindings: AppBindings, fetcher: Fetcher = fetch): Promise<Response> {
  const path = new URL(request.url).pathname;
  try {
    if (path === "/api/app/oauth" && request.method === "GET") return oauthSettings(bindings);
    if (path === "/api/app/oauth" && request.method === "POST") return await exchangeToken(request, bindings, fetcher);
    if (path === "/api/app/rooms" && request.method === "POST") return await createStreamRoom(request, bindings, fetcher);
    if (path === "/api/app/usage" && request.method === "GET") return await relayUsage(request, bindings, fetcher);
    if (path === "/api/app/lives" && request.method === "GET") return await watchLives(request, bindings, fetcher);
  } catch (error) {
    console.error("App request failed", path, error);
    return fail(502, "Could not reach Discord. Try again.");
  }
  return fail(404, "Not found.");
}

function oauthSettings(bindings: AppBindings): Response {
  if (!bindings.DISCORD_APPLICATION_ID || !bindings.DISCORD_CLIENT_SECRET) {
    return fail(503, "Discord login is not configured on this server.");
  }
  return reply({ clientId: bindings.DISCORD_APPLICATION_ID, redirectUri: APP_REDIRECT_URI });
}

async function exchangeToken(request: Request, bindings: AppBindings, fetcher: Fetcher): Promise<Response> {
  const clientId = bindings.DISCORD_APPLICATION_ID;
  const clientSecret = bindings.DISCORD_CLIENT_SECRET;
  if (!clientId || !clientSecret) return fail(503, "Discord login is not configured on this server.");

  const text = await request.text();
  if (text.length > MAX_BODY) return fail(413, "Request too large.");
  let body: { code?: unknown; codeVerifier?: unknown; refreshToken?: unknown };
  try {
    body = JSON.parse(text) ?? {};
  } catch {
    return fail(400, "Invalid JSON.");
  }

  const form = new URLSearchParams();
  if (typeof body.refreshToken === "string" && CODE.test(body.refreshToken)) {
    form.set("grant_type", "refresh_token");
    form.set("refresh_token", body.refreshToken);
  } else if (
    typeof body.code === "string" &&
    CODE.test(body.code) &&
    typeof body.codeVerifier === "string" &&
    CODE_VERIFIER.test(body.codeVerifier)
  ) {
    form.set("grant_type", "authorization_code");
    form.set("code", body.code);
    form.set("code_verifier", body.codeVerifier);
    form.set("redirect_uri", APP_REDIRECT_URI);
  } else {
    return fail(400, "Missing login code.");
  }

  const response = await fetcher(`${DISCORD_API}/oauth2/token`, {
    method: "POST",
    headers: {
      Authorization: `Basic ${btoa(`${clientId}:${clientSecret}`)}`,
      "Content-Type": "application/x-www-form-urlencoded"
    },
    body: form.toString()
  });
  if (!response.ok) {
    console.warn("Discord token exchange refused", response.status);
    return response.status >= 500 ? fail(502, "Discord is unavailable. Try again.") : fail(401, "Sign in with Discord again.");
  }
  const tokens = (await response.json()) as { access_token?: string; refresh_token?: string; expires_in?: number };
  if (!tokens.access_token) return fail(502, "Discord returned no token.");

  const user = await identify(tokens.access_token, clientId, fetcher);
  if (!user) return fail(401, "Sign in with Discord again.");
  return reply({
    accessToken: tokens.access_token,
    refreshToken: tokens.refresh_token,
    expiresIn: tokens.expires_in ?? 0,
    user: {
      id: user.id,
      name: safeName(user.global_name ?? user.username, "Someone"),
      avatarUrl: discordAvatarUrl({ user })
    }
  });
}

/** The person behind a token, only if the token was issued to this application. */
async function identify(accessToken: string, clientId: string, fetcher: Fetcher): Promise<(DiscordUser & { id: string }) | null> {
  const response = await fetcher(`${DISCORD_API}/oauth2/@me`, {
    headers: { Authorization: `Bearer ${accessToken}` }
  });
  if (response.status === 401 || response.status === 403) return null;
  if (!response.ok) throw new Error(`Discord identity failed with ${response.status}`);
  const body = (await response.json()) as { application?: { id?: string }; user?: DiscordUser };
  if (body.application?.id !== clientId || !body.user?.id || !/^\d+$/.test(body.user.id)) return null;
  return { ...body.user, id: body.user.id };
}

async function createStreamRoom(request: Request, bindings: AppBindings, fetcher: Fetcher): Promise<Response> {
  const clientId = bindings.DISCORD_APPLICATION_ID;
  const botToken = bindings.DISCORD_BOT_TOKEN;
  const guildIds = [...configuredGuildIds(bindings)].filter((id) => /^\d+$/.test(id));
  if (!clientId || !botToken || guildIds.length === 0) {
    return fail(503, "The Keep server is not configured for the app.");
  }

  const accessToken = bearer(request);
  if (!accessToken) return fail(401, "Sign in with Discord first.");
  const user = await identify(accessToken, clientId, fetcher);
  if (!user) return fail(401, "Sign in with Discord again.");

  const place = await findVoiceChannel(guildIds, user.id, botToken, fetcher);
  if (!place) {
    // Say which of the two is missing: being in the server, or being in a call.
    for (const guildId of guildIds) {
      if (await guildMember(guildId, user.id, botToken, fetcher)) {
        return fail(409, "Join a voice channel and try again.");
      }
    }
    return fail(403, "You are not a member of an allowed server.");
  }
  const member = await guildMember(place.guildId, user.id, botToken, fetcher);
  if (!member) return fail(403, "You are not a member of an allowed server.");

  const hostName = safeName(member.nick ?? user.global_name ?? user.username, "Someone");
  const avatarUrl = discordAvatarUrl({ guild_id: place.guildId, member: { avatar: member.avatar, user } });
  const owner = (await wantsListing(request)) ? { guildId: place.guildId, hostId: user.id } : undefined;
  const created = await createRoom(request, bindings, hostName, avatarUrl, owner);
  if (!created) return fail(500, "Could not create the room. Try again.");

  try {
    await postRoomCard(bindings, place.channelId, created.roomId, created.roomUrl, fetcher);
  } catch (error) {
    console.error("Could not publish app room", error);
    return fail(502, "The bot could not post in your voice channel. Check View Channel, Send Messages, and Embed Links.");
  }
  return reply({ ...created, hostName, avatarUrl });
}

/** Streams are listed unless the app says otherwise; older versions send no body. */
async function wantsListing(request: Request): Promise<boolean> {
  const text = await request.text();
  if (!text || text.length > MAX_BODY) return true;
  try {
    return (JSON.parse(text) as { listed?: unknown } | null)?.listed !== false;
  } catch {
    return true;
  }
}

async function watchLives(request: Request, bindings: AppBindings, fetcher: Fetcher): Promise<Response> {
  const clientId = bindings.DISCORD_APPLICATION_ID;
  const botToken = bindings.DISCORD_BOT_TOKEN;
  const directories = bindings.DIRECTORY;
  const guildIds = [...configuredGuildIds(bindings)].filter((id) => /^\d+$/.test(id));
  if (!clientId || !botToken || !directories || guildIds.length === 0) {
    return fail(503, "The Keep server is not configured for the app.");
  }
  if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
    return fail(426, "Expected a WebSocket upgrade.");
  }
  const accessToken = bearer(request);
  if (!accessToken) return fail(401, "Sign in with Discord first.");
  const user = await identify(accessToken, clientId, fetcher);
  if (!user) return fail(401, "Sign in with Discord again.");

  const memberOf: string[] = [];
  for (const guildId of guildIds) {
    if (await guildMember(guildId, user.id, botToken, fetcher)) memberOf.push(guildId);
  }
  if (memberOf.length === 0) return fail(403, "You are not a member of an allowed server.");

  // A new request: nothing the client sent can choose the servers.
  return directories.get(directories.idFromName("lives")).fetch("https://directory/lives", {
    headers: { Upgrade: "websocket", [GUILDS_HEADER]: memberOf.join(",") }
  });
}

async function relayUsage(request: Request, bindings: AppBindings, fetcher: Fetcher): Promise<Response> {
  const clientId = bindings.DISCORD_APPLICATION_ID;
  if (!clientId) return fail(503, "Discord login is not configured on this server.");
  const accessToken = bearer(request);
  if (!accessToken) return fail(401, "Sign in with Discord first.");
  if (!(await identify(accessToken, clientId, fetcher))) return fail(401, "Sign in with Discord again.");
  return reply(await turnUsage(bindings, Date.now(), fetcher));
}

function bearer(request: Request): string | undefined {
  return /^Bearer ([A-Za-z0-9._-]{1,512})$/.exec(request.headers.get("authorization") ?? "")?.[1];
}

/** The voice channel the person is connected to, looking only at allowed servers. */
async function findVoiceChannel(
  guildIds: string[],
  userId: string,
  botToken: string,
  fetcher: Fetcher
): Promise<{ guildId: string; channelId: string } | null> {
  for (const guildId of guildIds) {
    const response = await fetcher(`${DISCORD_API}/guilds/${guildId}/voice-states/${userId}`, {
      headers: discordHeaders(botToken)
    });
    // 404: not in a call there. 403: the bot is not in that server.
    if (response.status === 404 || response.status === 403) continue;
    if (!response.ok) throw new Error(`Discord voice lookup failed with ${response.status}`);
    const state = (await response.json()) as { channel_id?: string | null };
    if (state.channel_id && /^\d+$/.test(state.channel_id)) return { guildId, channelId: state.channel_id };
  }
  return null;
}

async function guildMember(
  guildId: string,
  userId: string,
  botToken: string,
  fetcher: Fetcher
): Promise<{ nick?: string | null; avatar?: string | null } | null> {
  const response = await fetcher(`${DISCORD_API}/guilds/${guildId}/members/${userId}`, {
    headers: discordHeaders(botToken)
  });
  if (response.status === 404 || response.status === 403) return null;
  if (!response.ok) throw new Error(`Discord member lookup failed with ${response.status}`);
  return (await response.json()) as { nick?: string | null; avatar?: string | null };
}
function reply(value: unknown, status = 200): Response {
  return Response.json(value, { status, headers: { "Cache-Control": "no-store" } });
}

function fail(status: number, error: string): Response {
  return reply({ error }, status);
}
