import { cloudflareTest } from "@cloudflare/vitest-pool-workers";
import { defineConfig } from "vitest/config";

/** Runs the built Start app (pnpm build first) inside workerd: SSR, server routes, assets, and the /ws entry. */
export default defineConfig({
  plugins: [
    cloudflareTest({
      wrangler: { configPath: "./dist/server/wrangler.json" },
      miniflare: {
        // A made-up relay, whatever the local secrets say: nothing here reaches Cloudflare.
        bindings: {
          CF_TURN_KEY_ID: "",
          CF_TURN_API_TOKEN: "",
          TURN_URL: "turn:relay.test:3478",
          TURN_USERNAME: "test",
          TURN_CREDENTIAL: "test"
        }
      }
    })
  ],
  test: {
    include: ["tests/app/**/*.test.ts"]
  }
});
