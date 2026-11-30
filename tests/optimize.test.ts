import { afterEach, describe, expect, it, vi } from "vitest";
import { bitratePerViewer, captureErrorMessage, fetchIceServers, withStereoAudio } from "../src/app/rtc";
import { iceServers } from "../src/lib/ice";

const TURN = { urls: "turn:turn.example:3478", username: "u", credential: "p" };
const STUN = { urls: "stun:stun.example:3478" };

describe("fetchIceServers", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  function server(...answers: object[][]) {
    let call = 0;
    const fetcher = vi.fn(async () => Response.json({ iceServers: answers[Math.min(call++, answers.length - 1)] }));
    vi.stubGlobal("window", { location: { href: "https://keep.test/s/x" } });
    vi.stubGlobal("fetch", fetcher);
    return fetcher;
  }

  it("shares one request and reuses TURN credentials for half an hour", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    const fetcher = server([TURN]);
    await Promise.all([fetchIceServers("shared"), fetchIceServers("shared"), fetchIceServers("shared")]);
    await fetchIceServers("shared");
    expect(fetcher).toHaveBeenCalledTimes(1);
    vi.setSystemTime(Date.now() + 31 * 60 * 1000);
    await fetchIceServers("shared");
    expect(fetcher).toHaveBeenCalledTimes(2);
  });

  it("asks again after a failure, for another room, and while there is no TURN", async () => {
    const fetcher = server([TURN]);
    await fetchIceServers("roomone");
    await fetchIceServers("roomone", { fresh: true });
    await fetchIceServers("roomtwo");
    expect(fetcher).toHaveBeenCalledTimes(3);

    const stunOnly = server([STUN], [TURN]);
    await fetchIceServers("waiting");
    expect(await fetchIceServers("waiting")).toEqual([TURN]);
    expect(stunOnly).toHaveBeenCalledTimes(2);
  });

  it("does not carry one live's credentials into the next, and tells the streamer apart", async () => {
    const calls: Array<RequestInit | undefined> = [];
    let session = "first";
    vi.stubGlobal("window", { location: { href: "https://keep.test/s/x" } });
    vi.stubGlobal("fetch", async (_: unknown, init?: RequestInit) => {
      calls.push(init);
      return Response.json({ iceServers: [TURN], session });
    });
    await fetchIceServers("counted");
    await fetchIceServers("counted", { session: "first" });
    expect(calls).toHaveLength(1);
    session = "second";
    await fetchIceServers("counted", { session: "second", token: "secret" });
    expect(calls).toHaveLength(2);
    expect(calls[0]!.headers).toBeUndefined();
    expect(calls[1]!.headers).toEqual({ "x-peek-token": "secret" });
  });

  it("shows the viewer's pass, without which there is no relay", async () => {
    const calls: Array<RequestInit | undefined> = [];
    vi.stubGlobal("window", { location: { href: "https://keep.test/s/passroom" } });
    vi.stubGlobal("fetch", async (_: unknown, init?: RequestInit) => {
      calls.push(init);
      return Response.json({ iceServers: [] });
    });
    await fetchIceServers("passroom", { session: "s1", pass: "abc" });
    expect(calls[0]!.headers).toEqual({ "x-peek-pass": "abc" });
  });

  it("does not answer a new connection with a request made under the old pass", async () => {
    const calls: unknown[] = [];
    vi.stubGlobal("window", { location: { href: "https://keep.test/s/twopasses" } });
    vi.stubGlobal("fetch", async (_: unknown, init?: RequestInit) => {
      calls.push(init?.headers);
      return Response.json({ iceServers: [TURN] });
    });
    await Promise.all([
      fetchIceServers("twopasses", { session: "s1", pass: "old", fresh: true }),
      fetchIceServers("twopasses", { session: "s1", pass: "new", fresh: true })
    ]);
    expect(calls).toEqual([{ "x-peek-pass": "old" }, { "x-peek-pass": "new" }]);
  });

  it("keeps this live's credentials when a refresh comes back without the relay", async () => {
    let answer: { iceServers: object[]; session: string } = { iceServers: [TURN], session: "s1" };
    const fetcher = vi.fn(async () => Response.json(answer));
    vi.stubGlobal("window", { location: { href: "https://keep.test/s/limited" } });
    vi.stubGlobal("fetch", fetcher);
    await fetchIceServers("limited", { session: "s1" });
    // Refused, as a connection that asked too often is.
    answer = { iceServers: [STUN], session: "s1" };
    expect(await fetchIceServers("limited", { session: "s1", fresh: true })).toEqual([TURN]);
    expect(await fetchIceServers("limited", { session: "s1" })).toEqual([TURN]);
    expect(fetcher).toHaveBeenCalledTimes(2);
    // Another live: nothing carries over.
    answer = { iceServers: [STUN], session: "s2" };
    expect(await fetchIceServers("limited", { session: "s2" })).toEqual([STUN]);
  });

  it("keeps the saved credentials if a refresh fails", async () => {
    server([TURN]);
    await fetchIceServers("flaky");
    vi.stubGlobal("fetch", vi.fn(() => Promise.reject(new Error("offline"))));
    expect(await fetchIceServers("flaky", { fresh: true })).toEqual([TURN]);
  });
});

describe("TURN usage cache", () => {
  const env = {
    CF_TURN_KEY_ID: "turn-key",
    CF_TURN_API_TOKEN: "turn-token",
    CF_ACCOUNT_ID: "b".repeat(32),
    CF_ANALYTICS_API_TOKEN: "analytics-token"
  };
  const usage = () => Response.json({ data: { viewer: { accounts: [{ usage: [] }] } } });

  it("queries analytics once a minute, not once per connection", async () => {
    const fetcher = vi.fn(async (input: RequestInfo | URL) =>
      String(input).includes("/graphql") ? usage() : Response.json({ iceServers: [TURN] })
    );
    const queries = () => fetcher.mock.calls.filter(([input]) => String(input).includes("/graphql")).length;
    const start = Date.UTC(2026, 10, 28);
    await iceServers(env, start, fetcher);
    await iceServers(env, start + 30_000, fetcher);
    expect(queries()).toBe(1);
    await iceServers(env, start + 61_000, fetcher);
    expect(queries()).toBe(2);
  });

  it("does not remember a failed check", async () => {
    const log = vi.spyOn(console, "error").mockImplementation(() => undefined);
    let healthy = false;
    const fetcher = vi.fn(async (input: RequestInfo | URL) => {
      if (!String(input).includes("/graphql")) return Response.json({ iceServers: [TURN] });
      return healthy ? usage() : new Response("down", { status: 500 });
    });
    const start = Date.UTC(2026, 10, 28);
    expect(await iceServers(env, start, fetcher)).toHaveLength(2);
    healthy = true;
    expect(await iceServers(env, start + 1_000, fetcher)).toHaveLength(3);
    log.mockRestore();
  });
});

describe("captureErrorMessage", () => {
  it("stays quiet when the picker is cancelled", () => {
    expect(captureErrorMessage(new DOMException("Permission denied", "NotAllowedError"))).toBeNull();
  });

  it("explains an audio source that won't start", () => {
    const message = captureErrorMessage(new DOMException("Could not start audio source", "NotReadableError"));
    expect(message).toContain("NotReadableError: Could not start audio source");
    expect(message).toContain("sem o áudio do sistema");
  });

  it("reports a capture blocked by the operating system", () => {
    expect(captureErrorMessage(new DOMException("Permission denied by system", "NotAllowedError"))).toContain(
      "denied by system"
    );
  });
});

describe("bitratePerViewer", () => {
  it("keeps full quality up to four connections, then shares the upload", () => {
    expect([0, 1, 4, 5, 8, 10].map(bitratePerViewer)).toEqual([
      8_000_000, 8_000_000, 8_000_000, 6_400_000, 4_000_000, 3_200_000
    ]);
  });
});

describe("withStereoAudio", () => {
  const sdp = [
    "m=audio 9 UDP/TLS/RTP/SAVPF 111 63",
    "a=rtpmap:111 opus/48000/2",
    "a=fmtp:111 minptime=10;useinbandfec=1",
    "a=rtpmap:63 red/48000/2",
    "a=fmtp:63 111/111",
    ""
  ].join("\r\n");

  it("asks for stereo on Opus only", () => {
    const result = withStereoAudio(sdp);
    expect(result).toContain(
      "a=fmtp:111 minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1;maxaveragebitrate=160000\r\n"
    );
    expect(result).toContain("a=fmtp:63 111/111\r\n");
  });

  it("does not repeat what the browser already asked for", () => {
    const once = withStereoAudio(sdp.replace("useinbandfec=1", "stereo=1;useinbandfec=1"));
    expect(once.match(/[ ;]stereo=1/g)).toHaveLength(1);
    expect(withStereoAudio(once)).toBe(once);
  });
});
