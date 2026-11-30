import { describe, expect, it } from "vitest";
import {
  MAX_ZOOM,
  NORMAL,
  clampView,
  isZoomed,
  moveView,
  pictureSize,
  resizeView,
  takesTyping,
  toPlayer,
  zoomLabel,
  zoomPhase,
  zoomTransform,
  type Frame,
  type View
} from "../src/app/zoom";

/** A 16:9 video in a player of the same shape. */
const wide: Frame = { player: { width: 1000, height: 562.5 }, video: { width: 1920, height: 1080 } };
/** The same video in a square player: bars above and below. */
const square: Frame = { player: { width: 1000, height: 1000 }, video: { width: 1920, height: 1080 } };

/** Where a point of the picture, measured from its center, shows up in the player. */
const shownAt = (view: View, x: number, y: number) => ({ x: view.x + view.scale * x, y: view.y + view.scale * y });

describe("zoom", () => {
  it("knows how much of the player the picture takes", () => {
    expect(pictureSize(square).width).toBeCloseTo(1000);
    expect(pictureSize(square).height).toBeCloseTo(562.5);
    expect(pictureSize({ ...square, video: { width: 500, height: 1000 } })).toEqual({ width: 500, height: 1000 });
    // Before the video says its resolution.
    expect(pictureSize({ ...square, video: { width: 0, height: 0 } })).toEqual(square.player);
  });

  it("keeps what is under the pointer where it is", () => {
    const point = { x: 200, y: -100 };
    const view = moveView(NORMAL, 2, point, point, wide);
    expect(view.scale).toBe(2);
    expect(shownAt(view, point.x, point.y)).toEqual(point);
    // Zooming again around another spot keeps that one still.
    const other = { x: 100, y: 50 };
    const under = { x: (other.x - view.x) / view.scale, y: (other.y - view.y) / view.scale };
    expect(shownAt(moveView(view, 3, other, other, wide), under.x, under.y)).toEqual(other);
  });

  it("stays between the normal size and the maximum", () => {
    const center = { x: 0, y: 0 };
    expect(moveView(NORMAL, 10, center, center, wide).scale).toBe(MAX_ZOOM);
    const back = moveView(moveView(NORMAL, 3, { x: 400, y: 200 }, { x: 400, y: 200 }, wide), 0.2, center, center, wide);
    expect(back).toEqual(NORMAL);
  });

  it("adds up many tiny steps, as a slow pinch sends them", () => {
    let view = NORMAL;
    for (let step = 0; step < 200; step += 1) view = moveView(view, view.scale * 1.005, NORMAL, NORMAL, wide);
    expect(view.scale).toBeCloseTo(1.005 ** 200, 5);
  });

  it("stops dragging at the edges of the picture", () => {
    expect(moveView(NORMAL, 1, { x: 0, y: 0 }, { x: 300, y: 300 }, wide)).toEqual(NORMAL);
    const zoomed = { scale: 2, x: 0, y: 0 };
    const far = moveView(zoomed, 2, { x: 0, y: 0 }, { x: 9000, y: -9000 }, wide);
    expect(far.scale).toBe(2);
    expect(far.x).toBeCloseTo(500);
    expect(far.y).toBeCloseTo(-281.25);
  });

  it("leaves a side with bars centered until the picture outgrows it", () => {
    // 562.5 px tall at 1.5x is still shorter than the 1000 px player.
    expect(clampView({ scale: 1.5, x: 100, y: 100 }, square)).toEqual({ scale: 1.5, x: 100, y: 0 });
    expect(clampView({ scale: 3, x: 0, y: 900 }, square).y).toBe((562.5 * 3 - 1000) / 2);
  });

  it("shows the same part after the player changes size", () => {
    const view = { scale: 2, x: 250, y: -140.625 };
    const full: Frame = { ...wide, player: { width: 2000, height: 1125 } };
    expect(resizeView(view, wide, full)).toEqual({ scale: 2, x: 500, y: -281.25 });
    expect(resizeView(NORMAL, wide, full)).toEqual(NORMAL);
    // Another source, narrower: the view is brought within its edges.
    const narrow: Frame = { ...wide, video: { width: 1080, height: 1080 } };
    expect(resizeView(view, wide, narrow).x).toBeCloseTo((562.5 * 2 - 1000) / 2);
  });

  it("never calls the normal size zoomed", () => {
    for (let scale = 1; scale <= MAX_ZOOM; scale += 0.001) {
      const view = { scale, x: 0, y: 0 };
      if (isZoomed(view)) expect(zoomLabel(view), String(scale)).not.toBe("1×");
    }
    expect(isZoomed({ scale: 1.1, x: 0, y: 0 })).toBe(true);
    expect(zoomLabel({ scale: 2.4596, x: 0, y: 0 })).toBe("2,5×");
  });

  it("reads the fingers in the player's own directions when it is turned", () => {
    expect(toPlayer({ x: 3, y: 4 }, false)).toEqual({ x: 3, y: 4 });
    // Down the screen is rightwards in a player turned clockwise; leftwards is its down.
    expect(toPlayer({ x: 0, y: 10 }, true)).toEqual({ x: 10, y: 0 });
    expect(toPlayer({ x: -10, y: 0 }, true)).toEqual({ x: 0, y: 10 });
  });

  it("follows the gesture from the first movement, before it counts as zoomed", () => {
    expect(zoomTransform(NORMAL)).toBeUndefined();
    expect(zoomTransform({ scale: 1.02, x: 3, y: -2 })).toBe("translate(3px, -2px) scale(1.02)");
  });

  it("keeps the shortcuts after the volume or a checkbox was used", () => {
    expect(takesTyping("INPUT", "text")).toBe(true);
    expect(takesTyping("INPUT", "search")).toBe(true);
    expect(takesTyping("TEXTAREA")).toBe(true);
    expect(takesTyping("SELECT")).toBe(true);
    expect(takesTyping("INPUT", "range")).toBe(false);
    expect(takesTyping("INPUT", "checkbox")).toBe(false);
    expect(takesTyping("BUTTON", "button")).toBe(false);
  });

  it("holds the view while reconnecting and drops it when the live is over", () => {
    expect(zoomPhase("live")).toBe("on");
    expect(zoomPhase("connecting")).toBe("held");
    expect(zoomPhase("joining")).toBe("held");
    for (const status of ["waiting", "ended", "error"] as const) expect(zoomPhase(status)).toBe("off");
  });
});
