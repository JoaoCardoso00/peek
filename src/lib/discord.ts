import type { DirectoryDO } from "../do/directory";
import { readText } from "./body";
import type { RoomSnapshot } from "./meta";
import { safeName } from "./names";

export const DISCORD_API = "https://discord.com/api/v10";
const EPHEMERAL = 1 << 6;
/** Far above any command this bot receives; checked before the signature, which needs the whole body. */
const MAX_INTERACTION_BYTES = 64 * 1024;
/** The latest installer of the Windows app. APP_DOWNLOAD_URL overrides it. */
export const APP_DOWNLOAD_URL = "https://github.com/lendasumida/keep-app/releases/latest";

export interface DiscordUser {
  id?: string;
  username?: string;
  global_name?: string | null;
  discriminator?: string;
  avatar?: string | null;
}

interface DiscordInteraction {
  id: string;
  application_id: string;
  token: string;
  type: number;
  guild_id?: string;
  channel_id?: string;
  data?: { name?: string };
  member?: { nick?: string | null; avatar?: string | null; user?: DiscordUser };
  user?: DiscordUser;
}

export interface DiscordMessageRef {
  channelId: string;
  messageId: string;
  roomUrl: string;
}

export interface DiscordBindings extends PeekOptionalVars {
  ROOMS: DurableObjectNamespace<import("../do/room").RoomDO>;
  DIRECTORY?: DurableObjectNamespace<DirectoryDO>;
}

/** Who a room belongs to, so people in the same server can see it live in the app. */
export interface RoomOwner {
  guildId: string;
  hostId: string;
}

export async function handleDiscordInteraction(
  request: Request,
  bindings: DiscordBindings,
  background: (promise: Promise<unknown>) => void
): Promise<Response> {
  if (!bindings.DISCORD_PUBLIC_KEY) return new Response("Discord is not configured.", { status: 503 });
  const body = await readText(request, MAX_INTERACTION_BYTES);
  if (body === null) return new Response("Request too large.", { status: 413 });
  if (!(await verifyDiscordSignature(request.headers, body, bindings.DISCORD_PUBLIC_KEY))) {
    return new Response("Bad request signature.", { status: 401 });
  }

  let interaction: DiscordInteraction;
  try {
    interaction = JSON.parse(body) as DiscordInteraction;
  } catch {
    return new Response("Invalid JSON.", { status: 400 });
  }

  if (interaction.type === 1) return json({ type: 1 });
  if (interaction.type !== 2) return ephemeral("Keep does not handle this interaction type.");

  switch (interaction.data?.name) {
    case "share":
      return createShare(interaction, request, bindings, background);
    case "app":
      return appLink(interaction, bindings);
    default:
      return ephemeral("Unknown Keep command.");
  }
}

function appLink(interaction: DiscordInteraction, bindings: DiscordBindings): Response {
  if (!interaction.guild_id || !configuredGuildIds(bindings).has(interaction.guild_id)) {
    return ephemeral("This private Keep bot only works in its configured servers.");
  }
  return json({
    type: 4,
    data: {
      flags: EPHEMERAL,
      content:
        "Keep for Windows lets you choose which apps are heard. Download the installer, sign in with Discord and start streaming.",
      components: [actionRow(linkButton("Download Keep", bindings.APP_DOWNLOAD_URL || APP_DOWNLOAD_URL))],
      allowed_mentions: { parse: [] }
    }
  });
}

async function createShare(
  interaction: DiscordInteraction,
  request: Request,
  bindings: DiscordBindings,
  background: (promise: Promise<unknown>) => void
): Promise<Response> {
  const guildIds = configuredGuildIds(bindings);
  if (guildIds.size === 0) {
    return ephemeral("The Keep bot is missing its Discord guild allowlist.");
  }
  if (!interaction.guild_id || !guildIds.has(interaction.guild_id)) {
    return ephemeral("This private Keep bot only works in its configured servers.");
  }
  if (!bindings.DISCORD_BOT_TOKEN || !interaction.channel_id) {
    return ephemeral("The Keep bot is missing its bot token or cannot see this channel.");
  }

  const hostId = (interaction.member?.user ?? interaction.user)?.id;
  const owner = hostId ? { guildId: interaction.guild_id, hostId } : undefined;
  const created = await createRoom(request, bindings, interactionName(interaction), discordAvatarUrl(interaction), owner);
  if (!created) return ephemeral("Keep could not create the room. Run `/share` again.");
  const { roomId, token, roomUrl } = created;
  const claimUrl = `${publicOrigin(request, bindings.PUBLIC_URL)}/claim/${roomId}#${token}`;

  background(publishRoom(interaction, bindings, roomId, roomUrl));

  return json({
    type: 4,
    data: {
      flags: EPHEMERAL,
      content: "Your room is in the channel. Open this on the computer you want to share from.",
      components: [actionRow(linkButton("Start sharing", claimUrl))],
      allowed_mentions: { parse: [] }
    }
  });
}

/** A new room owned by whoever holds the returned token. Null on the unlikely id collision. */
export async function createRoom(
  request: Request,
  bindings: DiscordBindings,
  name: string,
  avatarUrl?: string,
  owner?: RoomOwner,
  /** Whether the stream may appear in the app's list of live people. */
  listed = true
): Promise<{ roomId: string; token: string; roomUrl: string } | null> {
  const roomId = randomString(10, "abcdefghijklmnopqrstuvwxyz0123456789");
  const token = randomString(32, "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-");
  const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(roomId));
  const roomUrl = `${publicOrigin(request, bindings.PUBLIC_URL)}/s/${roomId}`;
  const listing = owner && listed ? { ...owner, roomId, roomUrl } : undefined;
  if (!(await room.createFromDiscord(token, name, avatarUrl, listing, owner?.hostId))) return null;
  return { roomId, token, roomUrl };
}

/** Posts the room's card and links it, so the room keeps it up to date. */
export async function postRoomCard(
  bindings: DiscordBindings,
  channelId: string,
  roomId: string,
  roomUrl: string,
  fetcher: typeof fetch = fetch
): Promise<void> {
  const room = bindings.ROOMS.get(bindings.ROOMS.idFromName(roomId));
  const snapshot = await room.snapshot();
  const response = await fetcher(`${DISCORD_API}/channels/${channelId}/messages`, {
    method: "POST",
    headers: discordHeaders(bindings.DISCORD_BOT_TOKEN!),
    body: JSON.stringify(discordRoomMessage(snapshot, roomUrl))
  });
  if (!response.ok) throw new Error(`Discord message failed with ${response.status}`);
  const message = (await response.json()) as { id: string };
  await room.linkDiscordMessage({ channelId, messageId: message.id, roomUrl });
}

export function configuredGuildIds(bindings: Pick<PeekOptionalVars, "DISCORD_GUILD_ID" | "DISCORD_GUILD_IDS">): Set<string> {
  return new Set(
    [bindings.DISCORD_GUILD_ID, ...(bindings.DISCORD_GUILD_IDS ?? "").split(/[\s,]+/)]
      .map((guildId) => guildId?.trim())
      .filter((guildId): guildId is string => Boolean(guildId))
  );
}

async function publishRoom(
  interaction: DiscordInteraction,
  bindings: DiscordBindings,
  roomId: string,
  roomUrl: string
): Promise<void> {
  try {
    await postRoomCard(bindings, interaction.channel_id!, roomId, roomUrl);
  } catch (error) {
    console.error("Could not publish Discord room", error);
    await editPrivateReply(
      interaction,
      "Keep created the room, but the bot could not post in this channel. Check View Channel, Send Messages, and Embed Links permissions."
    );
  }
}

async function editPrivateReply(interaction: DiscordInteraction, content: string): Promise<void> {
  await fetch(`${DISCORD_API}/webhooks/${interaction.application_id}/${interaction.token}/messages/@original`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ content, components: [], allowed_mentions: { parse: [] } })
  }).catch(() => undefined);
}

export function discordRoomMessage(snapshot: RoomSnapshot, roomUrl: string) {
  // The name sits above, next to the photo, so the title only carries the state.
  const title = snapshot.live ? "Is sharing their screen" : snapshot.started ? "Stream ended" : "Getting ready to share";
  const description = snapshot.live
    ? snapshot.viewers === 1
      ? "1 person watching"
      : `${snapshot.viewers} people watching`
    : snapshot.started
      ? "They can start again from the same private link for up to 7 days."
      : "Waiting for the stream to start.";

  return {
    embeds: [
      {
        author: { name: snapshot.hostName, icon_url: snapshot.avatarUrl },
        title,
        description,
        url: roomUrl,
        color: snapshot.live ? 0xda373c : snapshot.started ? 0x4e5058 : 0x5865f2,
        footer: { text: "keep" }
      }
    ],
    components: [actionRow(linkButton(snapshot.live ? "Watch stream" : "Open stream", roomUrl))],
    allowed_mentions: { parse: [] }
  };
}

export async function updateDiscordRoomMessage(
  ref: DiscordMessageRef,
  snapshot: RoomSnapshot,
  botToken: string
): Promise<"ok" | "gone" | "retry"> {
  const response = await fetch(`${DISCORD_API}/channels/${ref.channelId}/messages/${ref.messageId}`, {
    method: "PATCH",
    headers: discordHeaders(botToken),
    body: JSON.stringify(discordRoomMessage(snapshot, ref.roomUrl))
  });
  if (response.ok) return "ok";
  if (response.status === 403 || response.status === 404) return "gone";
  console.error("Discord room update failed", response.status, await response.text());
  return "retry";
}

export async function verifyDiscordSignature(headers: Headers, body: string, publicKeyHex: string): Promise<boolean> {
  const signature = headers.get("x-signature-ed25519");
  const timestamp = headers.get("x-signature-timestamp");
  if (!signature || !timestamp || !/^[0-9a-f]{64}$/i.test(publicKeyHex) || !/^[0-9a-f]{128}$/i.test(signature)) {
    return false;
  }
  try {
    const key = await crypto.subtle.importKey("raw", hexBytes(publicKeyHex), { name: "Ed25519" }, false, ["verify"]);
    return await crypto.subtle.verify(
      "Ed25519",
      key,
      hexBytes(signature),
      new TextEncoder().encode(timestamp + body)
    );
  } catch {
    return false;
  }
}

function interactionName(interaction: DiscordInteraction): string {
  const user = interaction.member?.user ?? interaction.user;
  return safeName(interaction.member?.nick ?? user?.global_name ?? user?.username, "Someone");
}

/** The photo Discord shows for this person here: server avatar, then profile avatar, then the default one. */
export function discordAvatarUrl(interaction: Pick<DiscordInteraction, "guild_id" | "member" | "user">): string | undefined {
  const user = interaction.member?.user ?? interaction.user;
  if (!user?.id || !/^\d+$/.test(user.id)) return undefined;
  const cdn = "https://cdn.discordapp.com";
  const serverAvatar = interaction.member?.avatar;
  if (serverAvatar && interaction.guild_id) {
    return `${cdn}/guilds/${interaction.guild_id}/users/${user.id}/avatars/${serverAvatar}.png?size=128`;
  }
  if (user.avatar) return `${cdn}/avatars/${user.id}/${user.avatar}.png?size=128`;
  // Accounts that still have a #1234 tag pick their default color differently.
  const legacy = Number(user.discriminator ?? "0");
  const index = legacy > 0 ? legacy % 5 : Number((BigInt(user.id) >> 22n) % 6n);
  return `${cdn}/embed/avatars/${index}.png`;
}

function publicOrigin(request: Request, configured?: string): string {
  return configured?.replace(/\/$/, "") ?? new URL(request.url).origin;
}

export function discordHeaders(botToken: string): Record<string, string> {
  return { Authorization: `Bot ${botToken}`, "Content-Type": "application/json" };
}

function actionRow(...components: unknown[]) {
  return { type: 1, components };
}

function linkButton(label: string, url: string) {
  return { type: 2, style: 5, label, url };
}

function ephemeral(content: string): Response {
  return json({ type: 4, data: { flags: EPHEMERAL, content, allowed_mentions: { parse: [] } } });
}

function json(value: unknown): Response {
  return Response.json(value, { headers: { "Cache-Control": "no-store" } });
}

function randomString(length: number, alphabet: string): string {
  const bytes = crypto.getRandomValues(new Uint8Array(length));
  let result = "";
  for (const byte of bytes) result += alphabet[byte % alphabet.length];
  return result;
}

function hexBytes(hex: string): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(new ArrayBuffer(hex.length / 2));
  for (let i = 0; i < bytes.length; i++) bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return bytes;
}
