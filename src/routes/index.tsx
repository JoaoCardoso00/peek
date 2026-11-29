import { createFileRoute } from "@tanstack/react-router";
import { createServerFn } from "@tanstack/react-start";
import { getRequest } from "@tanstack/react-start/server";
import { landingMeta, metaTags, originOf } from "../lib/meta";

const getLanding = createServerFn({ method: "GET" }).handler(async () => {
  const { env } = await import("cloudflare:workers");
  const { APP_DOWNLOAD_URL } = await import("../lib/discord");
  return {
    meta: landingMeta(originOf(getRequest(), env.PUBLIC_URL)),
    downloadUrl: env.APP_DOWNLOAD_URL || APP_DOWNLOAD_URL
  };
});

export const Route = createFileRoute("/")({
  loader: () => getLanding(),
  head: ({ loaderData }) => ({ meta: loaderData ? metaTags(loaderData.meta) : [] }),
  component: Landing
});

/** Streams start from Discord or the app; the website is only where they are watched. */
function Landing() {
  const { downloadUrl } = Route.useLoaderData();

  return (
    <main className="stage" data-state="host-idle">
      <section className="panel">
        <h1>Comece pelo Discord ou pelo app</h1>
        <p className="lead">
          Use <strong>/share</strong> no Discord ou o Keep para Windows. Quem tem o link assiste.
        </p>
        <a className="btn btn-primary btn-big" href={downloadUrl}>
          Baixar o Keep para Windows
        </a>
        <a className="link-btn" href="/privacidade">
          Privacidade
        </a>
      </section>
    </main>
  );
}
