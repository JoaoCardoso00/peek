/** Which way the media is reaching this viewer, read from the connection's own statistics. */

export type Route = "connecting" | "direct" | "cloudflare" | "relay" | "unknown";

/** The parts of an RTCStatsReport used here. */
export interface Stats {
  get(id: string): any;
  forEach(callback: (entry: any) => void): void;
}

const CLOUDFLARE_TURN = "turn.cloudflare.com";

/**
 * `servers` is what this connection was given, and `remoteRelays` the "address:port" of
 * every relay candidate the host announced.
 */
export function routeFromStats(stats: Stats, servers: RTCIceServer[], remoteRelays: ReadonlySet<string>): Route {
  const pair = selectedPair(stats);
  if (!pair) return "unknown";
  const local = stats.get(pair.localCandidateId);
  const remote = stats.get(pair.remoteCandidateId);
  if (!local?.candidateType || !remote?.candidateType) return "unknown";

  if (isRelay(local.candidateType)) {
    // Chrome names the server that gave this candidate.
    return typeof local.url === "string" ? providerOf([local.url]) : providerOf(turnUrls(servers));
  }
  // A relay's packets can arrive before its candidate does, and then look "peer reflexive".
  const address = remote.address ?? remote.ip;
  if (isRelay(remote.candidateType) || (address && remoteRelays.has(`${address}:${remote.port}`))) {
    // The host asks this same server for its relay, so it uses the same provider.
    return providerOf(turnUrls(servers));
  }
  return "direct";
}

/** Adds the address of a relay candidate, from its SDP line, to `into`. */
export function noteRelayCandidate(line: string, into: Set<string>): void {
  const fields = line.replace(/^a=/, "").split(/\s+/);
  const type = fields[fields.indexOf("typ") + 1];
  if (fields.includes("typ") && type === "relay") into.add(`${fields[4]}:${fields[5]}`);
}

function selectedPair(stats: Stats): any {
  let selected: any;
  const nominated: any[] = [];
  stats.forEach((entry) => {
    if (entry.type === "transport" && entry.selectedCandidatePairId) {
      selected ??= stats.get(entry.selectedCandidatePairId);
    }
    if (entry.type === "candidate-pair") {
      // Firefox marks the pair itself instead of naming it on the transport.
      if (entry.selected) selected ??= entry;
      if (entry.nominated && entry.state === "succeeded") nominated.push(entry);
    }
  });
  // Without either mark, the nominated pair that is carrying the media.
  return selected ?? nominated.sort((a, b) => (b.bytesReceived ?? 0) - (a.bytesReceived ?? 0))[0];
}

/** Old Firefox versions said "relayed". */
function isRelay(type: string): boolean {
  return type === "relay" || type === "relayed";
}

function turnUrls(servers: RTCIceServer[]): string[] {
  return servers
    .flatMap((server) => (Array.isArray(server.urls) ? server.urls : [server.urls]))
    .filter((url) => /^turns?:/.test(url));
}

/** Cloudflare is only named when every address that could be in use is Cloudflare's. */
function providerOf(urls: string[]): Route {
  const cloudflare = urls.length > 0 && urls.every((url) => url.split(":")[1]?.split("?")[0] === CLOUDFLARE_TURN);
  return cloudflare ? "cloudflare" : "relay";
}
