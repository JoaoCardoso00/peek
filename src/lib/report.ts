/**
 * Relay traffic per live and per streamer: Cloudflare's numbers, grouped by the
 * identifier put on each credential, joined with who streamed each live.
 */
import type { LiveRecord } from "../do/usage";
import { ACCOUNT_ID, type IceEnv } from "./ice";
import { USAGE_IDENTIFIER } from "./names";

export const REPORT_DAYS = [1, 7, 31] as const;
const DAY_MS = 24 * 60 * 60 * 1000;

type Fetcher = typeof fetch;

/** Traffic through the streamer's own connection, and through the connections of those watching. */
interface Split {
  hostBytes: number;
  viewerBytes: number;
}

export interface LiveUsage extends Split {
  startedAt: number;
  endedAt: number | null;
}

export interface HostUsage extends Split {
  name: string;
  bytes: number;
  lives: LiveUsage[];
}

export interface UsageReport {
  /** "unknown" when Cloudflare could not be asked; "off" without Cloudflare TURN. */
  state: "ok" | "unknown" | "off";
  days: number;
  totalBytes: number;
  /** Relayed traffic that matches no live on record. */
  unattributedBytes: number;
  hosts: HostUsage[];
}

export async function usageReport(
  env: IceEnv,
  records: LiveRecord[],
  days: number,
  now: number,
  fetcher: Fetcher
): Promise<UsageReport> {
  const empty = { days, totalBytes: 0, unattributedBytes: 0, hosts: [] };
  if (!env.CF_TURN_KEY_ID) return { ...empty, state: "off" };
  const from = now - days * DAY_MS;
  const rows = await bytesByIdentifier(env, from, now, fetcher);
  if (!rows) return { ...empty, state: "unknown" };

  const traffic = new Map<string, Split>();
  let totalBytes = 0;
  let unattributedBytes = 0;
  const known = new Set(records.map((record) => record.id));
  for (const { identifier, bytes } of rows) {
    totalBytes += bytes;
    const [, id, role] = USAGE_IDENTIFIER.exec(identifier) ?? [];
    if (!id || !known.has(id)) {
      unattributedBytes += bytes;
      continue;
    }
    const split = traffic.get(id) ?? { hostBytes: 0, viewerBytes: 0 };
    split[role === "h" ? "hostBytes" : "viewerBytes"] += bytes;
    traffic.set(id, split);
  }

  const hosts = new Map<string, HostUsage>();
  // Newest first, so each person shows the latest name they streamed with.
  for (const record of [...records].sort((a, b) => b.startedAt - a.startedAt)) {
    const split = traffic.get(record.id) ?? { hostBytes: 0, viewerBytes: 0 };
    const bytes = split.hostBytes + split.viewerBytes;
    if (bytes === 0 && (record.endedAt ?? now) < from) continue;
    let host = hosts.get(record.hostId);
    if (!host) {
      host = { name: record.hostName, bytes: 0, hostBytes: 0, viewerBytes: 0, lives: [] };
      hosts.set(record.hostId, host);
    }
    host.bytes += bytes;
    host.hostBytes += split.hostBytes;
    host.viewerBytes += split.viewerBytes;
    host.lives.push({ startedAt: record.startedAt, endedAt: record.endedAt, ...split });
  }

  return {
    state: "ok",
    days,
    totalBytes,
    unattributedBytes,
    hosts: [...hosts.values()].sort((a, b) => b.bytes - a.bytes)
  };
}

async function bytesByIdentifier(
  env: IceEnv,
  from: number,
  to: number,
  fetcher: Fetcher
): Promise<Array<{ identifier: string; bytes: number }> | null> {
  const accountId = env.CF_ACCOUNT_ID ?? "";
  const apiToken = env.CF_ANALYTICS_API_TOKEN ?? "";
  if (!ACCOUNT_ID.test(accountId) || !apiToken) return null;
  const query = `query TurnReport {
    viewer {
      accounts(filter: { accountTag: "${accountId}" }) {
        usage: callsTurnUsageAdaptiveGroups(
          limit: 10000
          filter: { datetime_geq: "${new Date(from).toISOString()}", datetime_leq: "${new Date(to).toISOString()}" }
        ) {
          dimensions { customIdentifier }
          sum { egressBytes }
        }
      }
    }
  }`;
  try {
    const response = await fetcher("https://api.cloudflare.com/client/v4/graphql", {
      method: "POST",
      headers: { Authorization: `Bearer ${apiToken}`, "Content-Type": "application/json" },
      body: JSON.stringify({ query })
    });
    if (!response.ok) return null;
    const body = (await response.json()) as {
      data?: {
        viewer?: {
          accounts?: Array<{
            usage?: Array<{ dimensions?: { customIdentifier?: string }; sum?: { egressBytes?: number } }>;
          }>;
        };
      };
      errors?: unknown[] | null;
    };
    const usage = body.data?.viewer?.accounts?.[0]?.usage;
    if (body.errors?.length || !usage) {
      console.error("TURN report query refused", JSON.stringify(body.errors));
      return null;
    }
    return usage.map((row) => ({
      identifier: row.dimensions?.customIdentifier ?? "",
      bytes: row.sum?.egressBytes ?? 0
    }));
  } catch (error) {
    console.error("TURN report query failed", error);
    return null;
  }
}
