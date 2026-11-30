# peek

Share your screen with one link. Streams start from a Discord command or the Windows app, and watching needs no login. This version uses a Discord guild allowlist for private groups.

## How it works

- Only `/share` and the Windows app create rooms that can go live. Opening the website or an arbitrary link never does.
- With `/share`, the browser keeps the secret that proves you own the room in `localStorage`. Click "Share your screen", pick a window in the browser's picker, and the link is on your clipboard.
- Before connecting, each viewer picks a nickname or joins as a visitor. The browser remembers the choice only if asked to.
- While watching, the title says how the video is arriving for that person: P2P, via Cloudflare, or via another relay.
- Viewers can zoom their own picture up to 4x: wheel or pinch to zoom, drag to move, double click or tap to reset, with `+`, `-` and `0` on the keyboard. It enlarges what arrives, so it adds no detail, and nobody else sees it. It does not apply to the iPhone's own full screen player.
- On a phone held upright, **Girar** turns the live sideways with its controls, in full screen where the browser allows it. It goes back when the phone itself turns or the live ends.
- The website is in Portuguese. The Discord bot's messages are in English.
- The link carries Open Graph tags, so Discord shows "Name is sharing their screen", the Keep banner, and a viewer count. The `?v=` query string changes per session so Discord re-fetches the embed instead of showing a cached card.
- Viewers connect over WebRTC straight to the sharer's browser. Signaling goes through a Cloudflare Durable Object (one per room) over WebSockets. Media never touches a server unless a TURN relay is needed.
- Media: up to 1080p60, 8 Mbps per viewer, with tab or system audio when the browser supports it. Codec order prefers VP9 > H264 > AV1 > VP8.
- While live, "Change source" swaps the capture (other monitor, a window, a tab) without dropping viewers, and Settings adjusts resolution (720p/1080p/source), frame rate (30/60), motion vs. text optimization, and audio on/off. Settings persist per browser.

## Discord bot

`/share` does not ask for a link. It creates a new room, posts the public stream card in the channel, and gives the command user a private "Start sharing" button. That button opens Peek on the computer that will share and hands the room secret to that browser. The public card changes when the stream starts, the viewer count changes, and the stream ends.

The operating system's screen picker opens in the browser. Discord does not let a bot request screen capture on a user's behalf.

### Configure the private bot

1. Create an application in the [Discord Developer Portal](https://discord.com/developers/applications). Copy its Application ID and Public Key.
2. Open Bot, create or reset the token, and keep it private. You can leave Public Bot disabled if you manage every server that will install Peek. Enable it if other server admins need to install the bot for you.
3. In Discord, enable Developer Mode under User Settings, Advanced. Right-click each allowed server and copy its Server ID.
4. Create the local configuration:

```sh
cp .dev.vars.example .dev.vars
```

Fill in all four values in `.dev.vars`. Put the allowed server IDs in one comma-separated value:

```dotenv
DISCORD_GUILD_IDS=123456789012345678,234567890123456789
```

Git ignores `.dev.vars`.

5. Run the registration script to print the install URL:

```sh
pnpm discord:register
```

Open the URL and add the bot to every allowed server. Run `pnpm discord:register` again after installation. The script replaces this app's guild commands in each allowlisted server. Rerun it whenever you add or remove a server ID. Removing an ID stops the Worker from accepting commands there, but you should also remove the bot from that server.

### Deploy to Cloudflare

Log in, add the private bot settings, and deploy:

```sh
pnpm exec wrangler login
pnpm exec wrangler secret put DISCORD_PUBLIC_KEY
pnpm exec wrangler secret put DISCORD_BOT_TOKEN
pnpm exec wrangler secret put DISCORD_GUILD_IDS
pnpm deploy
```

Use the values from `.dev.vars` when Wrangler prompts. Once deployment finishes, copy the deployed `https://...workers.dev` address.

Back in the Discord Developer Portal, open General Information and set the Interactions Endpoint URL to:

```text
https://YOUR_PEEK_DOMAIN/api/discord/interactions
```

Discord sends a signed ping to verify the endpoint. Run `/share` in an allowed server after it accepts the URL.

### Windows app

The Windows app, in [`windows-app/`](windows-app/README.md), signs the streamer in with Discord, creates a room, and the bot posts its card in the `DISCORD_ANNOUNCE_CHANNEL_ID` text channel (set in `wrangler.jsonc`), unless the streamer turns the announcement off. The streamer has to be a member of one of the servers in `DISCORD_GUILD_IDS`; being in a voice channel is not required. Members who have not accepted the server rules yet, or who are in a timeout, cannot stream. Their nickname and photo are the ones from the first of those servers they belong to. Signed-in people also see in the app how much of the TURN allowance was used (`GET /api/app/usage`).

The app shows who is live (`GET /api/app/lives`, a WebSocket) to signed-in members of the servers in `DISCORD_GUILD_IDS`; each person only sees streams from servers they belong to. Rooms from `/share` are listed too; app users can opt out. A single `DirectoryDO` keeps the list, added by the `v2` migration. `/app` replies with the download link (the latest GitHub release, or `APP_DOWNLOAD_URL`). `/share` keeps working as before.

1. In the Developer Portal, open OAuth2, add the redirect `http://127.0.0.1:53682/callback`, and copy the client secret.
2. Give the bot View Channel, Send Messages, and Embed Links in the announcement channel.
3. Add the two values the app needs, then deploy:

```sh
pnpm exec wrangler secret put DISCORD_APPLICATION_ID
pnpm exec wrangler secret put DISCORD_CLIENT_SECRET
pnpm deploy
pnpm discord:register
```

`discord:register` is needed whenever commands change, such as adding `/app`.

For local work, set `DISCORD_APPLICATION_ID` and `DISCORD_CLIENT_SECRET` in `.dev.vars`.

### Add TURN fallback

Direct WebRTC should handle most connections. TURN covers mobile carriers, university networks, and restrictive routers that cannot connect directly.

Create a Cloudflare Realtime TURN key. Also create a Cloudflare API token with
`Account Analytics: Read` for this account. Then add all four values:

```sh
pnpm exec wrangler secret put CF_TURN_KEY_ID
pnpm exec wrangler secret put CF_TURN_API_TOKEN
pnpm exec wrangler secret put CF_ACCOUNT_ID
pnpm exec wrangler secret put CF_ANALYTICS_API_TOKEN
pnpm deploy
```

Peek checks the previous 31 days of TURN egress before issuing a two-hour credential. At 750 GB it returns STUN only, so direct P2P still works but relayed viewers cannot join. If the analytics check fails, or any amount in its answer is missing or invalid, it also returns STUN only. Each viewer connection is given at most five credentials in each one-hour window, counted even if none could be issued; reconnecting starts a new connection, so this slows credential collecting without preventing it. The ceiling leaves 250 GB for analytics delay and credentials that were already issued. Rooms accept at most 10 viewer connections at a time; that does not cap the traffic of a credential once issued, and someone who has the link can still connect as a viewer to get one. `TURN_EGRESS_LIMIT_GB` can lower the ceiling but cannot raise it above 750 GB.

A room is deleted after seven days without use, counted from the end of its last live; its link stops working then.

TURN credentials are only issued while the requested room is live, to the streamer (who sends the room token as `x-peek-token`) and to people connected to watch (who send the pass the room gave their connection, as `x-peek-pass`). Everyone else gets STUN only. The stream remains direct P2P whenever ICE can establish a direct connection.

### Relay usage per live

Each live gets a random id. TURN credentials carry it as Cloudflare's `customIdentifier`, ending in `-h` for the streamer (who sends the room token to `/api/ice`) and `-v` for everyone watching, so no viewer can be told apart. `UsageDO` is the only list linking an id to the streamer, and deletes each entry 31 days after the live ends (a daily sweep). The owner of the Discord application, and nobody else, can read the totals per streamer and live in the Windows app (`GET /api/app/report?days=1|7|31`). Cloudflare takes a few minutes to count new traffic, and its numbers are approximate. The privacy notice is served at `/privacidade`.

## Stack

- TanStack Start (React) on Cloudflare Workers via `@cloudflare/vite-plugin`
- Durable Objects: `RoomDO` per room (WebSocket Hibernation API), `DirectoryDO` for the live list, `UsageDO` for the usage report
- Static assets from `public/`
- Tests run inside workerd through `@cloudflare/vitest-pool-workers`

## Develop

```sh
pnpm install
pnpm dev          # vite dev with the Worker and Durable Object running locally
pnpm test         # Durable Object signaling + meta tests, inside workerd
pnpm test:app     # the built app (run pnpm build first): SSR, embed tags, server routes, /ws
pnpm typecheck
pnpm check        # all of the above
```

`pnpm run types` regenerates `worker-configuration.d.ts` after changing `wrangler.jsonc`.

## Deploy

```sh
wrangler login
pnpm deploy
```

Optional variables (set in `wrangler.jsonc` `vars`, or as secrets with `wrangler secret put`):

| Name | Purpose |
| --- | --- |
| `PUBLIC_URL` | Force the origin used in embed image URLs (only needed behind an unusual proxy). |
| `CF_TURN_KEY_ID`, `CF_TURN_API_TOKEN` | Cloudflare Realtime TURN key. `/api/ice` mints short-lived credentials. Make both secrets. |
| `CF_ACCOUNT_ID`, `CF_ANALYTICS_API_TOKEN` | Required spending guard. The token needs `Account Analytics: Read`. TURN stays off if the usage check fails. |
| `TURN_EGRESS_LIMIT_GB` | TURN cutoff over the previous 31 days. Defaults to 750 and cannot exceed 750. |
| `TURN_URL`, `TURN_USERNAME`, `TURN_CREDENTIAL` | Any other TURN provider. `TURN_URL` can be a comma-separated list. |
| `STUN_URL` | Replace the default Google STUN server. |
| `DISCORD_PUBLIC_KEY` | Verifies that interactions came from Discord. |
| `DISCORD_BOT_TOKEN` | Posts and updates the public room card. |
| `DISCORD_GUILD_IDS` | Comma-separated allowlist of Discord server IDs. |
| `DISCORD_ANNOUNCE_CHANNEL_ID` | Text channel where the bot announces streams started in the Windows app. |
| `DISCORD_GUILD_ID` | Legacy single-server setting. It can be used alongside the allowlist during migration. |

Without TURN, viewers behind symmetric NATs (some mobile carriers, some university networks) will not connect. Cloudflare's TURN has a free tier that covers a friend group.

## Limits worth knowing

- The viewer count treats tabs from the same browser profile as one person. Each tab still needs its own WebRTC connection, so it consumes another copy of the sharer's upload.
- The sharer uploads one copy of the stream per connection. At 8 Mbps that is fine for 3 to 5 open players; past that, the sharer's upload becomes the bottleneck. Swapping the mesh for an SFU (Cloudflare Realtime SFU or LiveKit) is the next step if that matters.
- Viewers see the sharer's IP unless a TURN relay is forced, which is how any peer-to-peer call works.
- Room ownership is the token in `localStorage`. After clearing site data, run `/share` again.
- Screen capture needs a desktop browser. Watching works on phones.
