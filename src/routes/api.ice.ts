import { createFileRoute } from "@tanstack/react-router";
import { env } from "cloudflare:workers";
import { iceServers, type IceEnv } from "../lib/ice";
import { ROOM_ID } from "../lib/names";

export const Route = createFileRoute("/api/ice")({
  server: {
    handlers: {
      GET: async ({ request }) => {
        const room = new URL(request.url).searchParams.get("room") ?? "";
        const iceEnv: IceEnv = env;
        let access: { live: boolean; session?: string; relay?: boolean; identifier?: string } = { live: false };
        if (ROOM_ID.test(room)) {
          const stub = env.ROOMS.get(env.ROOMS.idFromName(room));
          // The streamer sends the room token; someone watching, the pass of their connection.
          access = await stub.relayAccess(
            request.headers.get("x-peek-token") ?? "",
            request.headers.get("x-peek-pass") ?? ""
          );
        }
        // Do not mint reusable TURN credentials for arbitrary requests. A
        // viewer refreshes this endpoint after receiving a live offer.
        const servers = await iceServers(
          access.relay ? iceEnv : { STUN_URL: iceEnv.STUN_URL },
          Date.now(),
          fetch,
          access.identifier
        );
        return Response.json(
          { iceServers: servers, session: access.session },
          { headers: { "Cache-Control": "no-store" } }
        );
      }
    }
  }
});
