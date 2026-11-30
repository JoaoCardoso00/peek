import { createFileRoute, notFound } from "@tanstack/react-router";
import { createServerFn } from "@tanstack/react-start";
import { getRequest } from "@tanstack/react-start/server";
import { Stage } from "../app/Stage";
import { metaTags, originOf, roomMeta, type PageMeta } from "../lib/meta";
import { ROOM_ID } from "../lib/names";

const getRoomPage = createServerFn({ method: "GET" })
  .validator((id: string) => {
    if (!ROOM_ID.test(id)) throw notFound();
    return id;
  })
  .handler(async ({ data: id }): Promise<PageMeta> => {
    const { env } = await import("cloudflare:workers");
    const stub = env.ROOMS.get(env.ROOMS.idFromName(id));
    const snapshot = await stub.snapshot();
    return roomMeta(snapshot, originOf(getRequest(), env.PUBLIC_URL), id);
  });

export const Route = createFileRoute("/s/$id")({
  // Rejected before the server function runs: a notFound thrown by its validator goes unhandled.
  beforeLoad: ({ params }) => {
    if (!ROOM_ID.test(params.id)) throw notFound();
  },
  loader: ({ params }) => getRoomPage({ data: params.id }),
  head: ({ loaderData }) => ({ meta: loaderData ? metaTags(loaderData) : [] }),
  component: RoomPage,
  notFoundComponent: () => (
    <main className="stage" data-state="error">
      <section className="panel">
        <h1>Este link parece errado</h1>
        <p className="lead">Confira o link que você recebeu ou comece o seu com /share no Discord.</p>
      </section>
    </main>
  )
});

function RoomPage() {
  const { id } = Route.useParams();
  return <Stage roomId={id} />;
}
