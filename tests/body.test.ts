import { describe, expect, it } from "vitest";
import { readText } from "../src/lib/body";

/** A body that arrives in pieces, with no declared size, counting how many were asked for. */
function inPieces(chunks: Uint8Array[], headers: Record<string, string> = {}) {
  let pulled = 0;
  const body = new ReadableStream<Uint8Array>(
    {
      pull(controller) {
        const next = chunks[pulled];
        if (!next) return controller.close();
        pulled += 1;
        controller.enqueue(next);
      }
    },
    { highWaterMark: 0 }
  );
  const request = new Request("https://keep.example/", { method: "POST", body, headers, duplex: "half" } as RequestInit);
  return { request, pulled: () => pulled };
}

const post = (body?: string) => new Request("https://keep.example/", { method: "POST", body });

describe("reading a request body", () => {
  it("returns a body within the limit, even with a letter split between two pieces", async () => {
    const bytes = new TextEncoder().encode("ação");
    const { request } = inPieces([bytes.slice(0, 2), bytes.slice(2)]);
    expect(await readText(request, bytes.length)).toBe("ação");
    expect(await readText(post(), 10)).toBe("");
  });

  it("counts bytes, not letters", async () => {
    expect(await readText(post("é".repeat(3000)), 4096)).toBeNull();
    expect(await readText(post("a".repeat(4096)), 4096)).toBe("a".repeat(4096));
    expect(await readText(post("a".repeat(4097)), 4096)).toBeNull();
  });

  it("stops reading as soon as the limit is passed", async () => {
    const { request, pulled } = inPieces(Array.from({ length: 100 }, () => new Uint8Array(1000)));
    expect(await readText(request, 4096)).toBeNull();
    expect(pulled()).toBeLessThanOrEqual(6);
  });

  it("refuses a declared size over the limit without reading anything", async () => {
    const { request, pulled } = inPieces([new Uint8Array(10)], { "content-length": "999999" });
    expect(await readText(request, 4096)).toBeNull();
    expect(pulled()).toBe(0);
  });
});
