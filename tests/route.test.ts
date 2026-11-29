import { describe, expect, it } from "vitest";
import { noteRelayCandidate, routeFromStats } from "../src/app/route";

const CLOUDFLARE = [
  { urls: "stun:stun.cloudflare.com:3478" },
  { urls: ["turn:turn.cloudflare.com:3478?transport=udp", "turns:turn.cloudflare.com:443?transport=tcp"] }
];
const OTHER = [{ urls: ["turn:relay.example:3478"] }];

/** A report with one selected pair between the two candidates. */
function report(local: object, remote: object, mark: "transport" | "selected" | "nominated" = "transport") {
  const entries: Array<Record<string, unknown>> = [
    {
      id: "pair",
      type: "candidate-pair",
      localCandidateId: "local",
      remoteCandidateId: "remote",
      state: "succeeded",
      nominated: mark === "nominated",
      selected: mark === "selected"
    },
    { id: "local", type: "local-candidate", ...local },
    { id: "remote", type: "remote-candidate", ...remote }
  ];
  if (mark === "transport") entries.push({ id: "transport", type: "transport", selectedCandidatePairId: "pair" });
  return new Map(entries.map((entry) => [entry.id as string, entry]));
}

const host = { candidateType: "host", address: "192.168.0.2", port: 5000 };
const srflx = { candidateType: "srflx", address: "203.0.113.7", port: 6000 };
const none = new Set<string>();

describe("routeFromStats", () => {
  it("is direct when neither end of the selected pair is a relay", () => {
    for (const mark of ["transport", "selected", "nominated"] as const) {
      expect(routeFromStats(report(host, srflx, mark), CLOUDFLARE, none)).toBe("direct");
    }
    // Offered a relay is not using one.
    expect(routeFromStats(report(host, { candidateType: "prflx", port: 7000 }), CLOUDFLARE, none)).toBe("direct");
  });

  it("names Cloudflare when this side or the other relays through it", () => {
    const mine = { candidateType: "relay", url: "turn:turn.cloudflare.com:443?transport=tcp" };
    expect(routeFromStats(report(mine, srflx), CLOUDFLARE, none)).toBe("cloudflare");
    // Firefox gives no url, and its older spelling.
    expect(routeFromStats(report({ candidateType: "relayed" }, srflx, "selected"), CLOUDFLARE, none)).toBe("cloudflare");
    expect(routeFromStats(report(host, { candidateType: "relay" }), CLOUDFLARE, none)).toBe("cloudflare");
  });

  it("recognizes the host's relay before its type is known", () => {
    const relays = new Set<string>();
    noteRelayCandidate("candidate:1 1 udp 41885439 104.30.1.9 50000 typ relay raddr 0.0.0.0 rport 0", relays);
    noteRelayCandidate("a=candidate:2 1 udp 2113937151 192.168.0.2 5000 typ host", relays);
    expect([...relays]).toEqual(["104.30.1.9:50000"]);
    const early = { candidateType: "prflx", address: "104.30.1.9", port: 50000 };
    expect(routeFromStats(report(host, early), CLOUDFLARE, relays)).toBe("cloudflare");
  });

  it("does not credit Cloudflare for another provider", () => {
    const mine = { candidateType: "relay", url: "turn:relay.example:3478" };
    expect(routeFromStats(report(mine, srflx), OTHER, none)).toBe("relay");
    expect(routeFromStats(report(host, { candidateType: "relay" }), OTHER, none)).toBe("relay");
    expect(routeFromStats(report(host, { candidateType: "relay" }), [...CLOUDFLARE, ...OTHER], none)).toBe("relay");
    // No relay of its own to go by: it cannot say whose the host's relay is.
    expect(routeFromStats(report(host, { candidateType: "relay" }), [], none)).toBe("relay");
  });

  it("says it does not know without a selected pair", () => {
    expect(routeFromStats(new Map(), CLOUDFLARE, none)).toBe("unknown");
    expect(routeFromStats(report({}, srflx), CLOUDFLARE, none)).toBe("unknown");
  });
});
