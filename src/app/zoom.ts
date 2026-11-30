/**
 * Zoom for the person watching: only their picture is enlarged, in their browser.
 * Nothing is sent to the host or to the room.
 */
import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type { ViewerStatus } from "./useViewer";

export const MAX_ZOOM = 4;
/** Zoom per pixel of wheel movement; a trackpad pinch arrives in much smaller steps. */
const WHEEL_STEP = 0.0015;
const PINCH_STEP = 0.01;
const PINCH_LIMIT = 30;
const KEY_STEP = 1.25;
/** A tap is a touch this short that stays this still; two close together reset the zoom. */
const TAP_MS = 300;
const TAP_SLOP = 12;

export interface Point {
  x: number;
  y: number;
}

export interface Size {
  width: number;
  height: number;
}

/** The player and the resolution of the video inside it. */
export interface Frame {
  player: Size;
  video: Size;
}

/** The picture enlarged `scale` times and moved `x`, `y` pixels from the center. */
export interface View extends Point {
  scale: number;
}

export const NORMAL: View = { scale: 1, x: 0, y: 0 };
const CENTER: Point = { x: 0, y: 0 };

/** The room the picture takes in the player: all of one side, bars on the other. */
export function pictureSize({ player, video }: Frame): Size {
  if (!video.width || !video.height) return player;
  const fit = Math.min(player.width / video.width, player.height / video.height);
  return { width: video.width * fit, height: video.height * fit };
}

/** Keeps a view within limits: the zoom has a ceiling and dragging stops where the picture ends. */
export function clampView(view: View, frame: Frame): View {
  const scale = Math.min(MAX_ZOOM, Math.max(1, view.scale));
  // At the normal size the picture fits: rounding must not leave it a hair off center.
  if (scale === 1) return NORMAL;
  const picture = pictureSize(frame);
  const within = (offset: number, shown: number, room: number) => {
    const limit = Math.max(0, (shown * scale - room) / 2);
    // `|| 0` turns -0 into 0.
    return Math.min(limit, Math.max(-limit, offset)) || 0;
  };
  return {
    scale,
    x: within(view.x, picture.width, frame.player.width),
    y: within(view.y, picture.height, frame.player.height)
  };
}

/**
 * Zooms to `scale` so that what was under `from` ends up under `to`, both measured from the
 * center of the player. The same scale with two different points is a drag.
 */
export function moveView(view: View, scale: number, from: Point, to: Point, frame: Frame): View {
  const next = Math.min(MAX_ZOOM, Math.max(1, scale));
  const ratio = next / view.scale;
  return clampView({ scale: next, x: to.x - (from.x - view.x) * ratio, y: to.y - (from.y - view.y) * ratio }, frame);
}

/** Keeps showing the same part of the picture after the player or the source changes size. */
export function resizeView(view: View, before: Frame, after: Frame): View {
  const was = pictureSize(before);
  const is = pictureSize(after);
  const x = was.width ? view.x * (is.width / was.width) : 0;
  const y = was.height ? view.y * (is.height / was.height) : 0;
  return clampView({ scale: view.scale, x, y }, after);
}

/** Less than this still reads "1×", and is too little to call zoomed. */
const NOTICEABLE = 1.05;

export const isZoomed = (view: View) => view.scale >= NOTICEABLE;

export const zoomLabel = (view: View) => `${view.scale.toLocaleString("pt-BR", { maximumFractionDigits: 1 })}×`;

/** The CSS that shows a view; nothing at the normal size. */
export const zoomTransform = (view: View) =>
  view.scale > 1 ? `translate(${view.x}px, ${view.y}px) scale(${view.scale})` : undefined;

/** Inputs that never receive text, so they leave the shortcuts alone. */
const NOT_TEXT = ["range", "checkbox", "radio", "button", "submit", "reset"];

/** Whether keys pressed in this element are text, not shortcuts. */
export function takesTyping(tag: string, type = ""): boolean {
  const name = tag.toLowerCase();
  if (name === "textarea" || name === "select") return true;
  return name === "input" && !NOT_TEXT.includes(type.toLowerCase());
}

/**
 * `on`: gestures work. `held`: the connection is coming back, the view waits for it.
 * `off`: the live is over for this person, back to the normal size.
 */
export type ZoomPhase = "on" | "held" | "off";

export function zoomPhase(status: ViewerStatus): ZoomPhase {
  if (status === "live") return "on";
  return status === "connecting" || status === "joining" ? "held" : "off";
}

/**
 * Where an offset from the center of the screen falls inside the player, which may be
 * turned 90 degrees clockwise.
 */
export function toPlayer(offset: Point, turned: boolean): Point {
  // `|| 0` turns -0 into 0.
  return turned ? { x: offset.y, y: -offset.x || 0 } : offset;
}

const distance = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y);
const middle = (a: Point, b: Point): Point => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 });

/**
 * Wheel, drag, pinch, double click or tap and the + - 0 keys over the video, while the phase
 * is `on`. Leaving the live goes back to the normal size.
 */
export function useZoom(
  playerRef: RefObject<HTMLElement | null>,
  videoRef: RefObject<HTMLVideoElement | null>,
  phase: ZoomPhase,
  turned = false
) {
  const [view, setView] = useState(NORMAL);
  const [dragging, setDragging] = useState(false);
  /** The player and video the view was last fitted to; it outlives a reconnection. */
  const shown = useRef<Frame | null>(null);
  const active = phase === "on";

  useEffect(() => {
    if (phase !== "off") return;
    shown.current = null;
    setView(NORMAL);
  }, [phase]);

  useEffect(() => {
    const player = playerRef.current;
    const video = videoRef.current;
    if (!active || !player || !video) return;

    const measure = (): Frame => ({
      player: { width: player.clientWidth, height: player.clientHeight },
      video: { width: video.videoWidth, height: video.videoHeight }
    });
    const pointAt = (event: MouseEvent): Point => {
      const box = player.getBoundingClientRect();
      const offset = { x: event.clientX - box.left - box.width / 2, y: event.clientY - box.top - box.height / 2 };
      return toPlayer(offset, turned);
    };
    const zoomBy = (factor: number, point: Point) => {
      const frame = measure();
      setView((now) => moveView(now, now.scale * factor, point, point, frame));
    };
    const reset = () => setView(NORMAL);

    const resized = () => {
      const after = measure();
      const before = shown.current ?? after;
      // A new connection has no resolution until its first picture: wait for it.
      if (!after.video.width && before.video.width) return;
      shown.current = after;
      setView((now) => resizeView(now, before, after));
    };
    // The player may have changed while the view was on hold.
    resized();
    const observer = new ResizeObserver(resized);
    observer.observe(player);

    const wheel = (event: WheelEvent) => {
      // Otherwise Ctrl and a trackpad pinch zoom the whole page.
      event.preventDefault();
      const pixels = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY;
      const amount = event.ctrlKey
        ? Math.min(PINCH_LIMIT, Math.max(-PINCH_LIMIT, pixels)) * PINCH_STEP
        : pixels * WHEEL_STEP;
      zoomBy(Math.exp(-amount), pointAt(event));
    };

    /** Fingers (or the mouse button) currently down on the video. */
    const held = new Map<number, Point>();
    let press: { time: number; point: Point } | null = null;
    let lastTap: { time: number; point: Point } | null = null;

    const down = (event: PointerEvent) => {
      if (event.pointerType === "mouse" && event.button !== 0) return;
      try {
        // Keeps the drag going when the pointer leaves the window.
        video.setPointerCapture(event.pointerId);
      } catch {
        // The pointer is already gone.
      }
      const point = pointAt(event);
      held.set(event.pointerId, point);
      press = held.size === 1 && event.pointerType !== "mouse" ? { time: event.timeStamp, point } : null;
      setDragging(true);
    };

    const move = (event: PointerEvent) => {
      const previous = held.get(event.pointerId);
      if (!previous) return;
      // The button came up somewhere that never told the video, such as a context menu.
      if (event.pointerType === "mouse" && !(event.buttons & 1)) return up(event);
      const point = pointAt(event);
      const frame = measure();
      if (press && distance(press.point, point) > TAP_SLOP) press = null;
      if (held.size === 1) {
        held.set(event.pointerId, point);
        setView((now) => moveView(now, now.scale, previous, point, frame));
        return;
      }
      const [first, second] = [...held.keys()] as [number, number];
      const before = [held.get(first)!, held.get(second)!] as const;
      held.set(event.pointerId, point);
      const after = [held.get(first)!, held.get(second)!] as const;
      const spread = distance(...before);
      const factor = spread ? distance(...after) / spread : 1;
      setView((now) => moveView(now, now.scale * factor, middle(...before), middle(...after), frame));
    };

    const up = (event: PointerEvent) => {
      if (!held.delete(event.pointerId)) return;
      if (held.size === 0) setDragging(false);
      const tap = press;
      press = null;
      if (event.type !== "pointerup" || !tap || event.timeStamp - tap.time > TAP_MS) return;
      if (lastTap && tap.time - lastTap.time < TAP_MS && distance(lastTap.point, tap.point) < TAP_SLOP * 3) {
        lastTap = null;
        reset();
      } else {
        lastTap = { time: event.timeStamp, point: tap.point };
      }
    };

    const key = (event: KeyboardEvent) => {
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      const { target } = event;
      if (target instanceof Element && takesTyping(target.tagName, target.getAttribute("type") ?? "")) return;
      if (event.key === "+" || event.key === "=") zoomBy(KEY_STEP, CENTER);
      else if (event.key === "-") zoomBy(1 / KEY_STEP, CENTER);
      else if (event.key === "0") reset();
    };

    video.addEventListener("resize", resized);
    video.addEventListener("wheel", wheel, { passive: false });
    video.addEventListener("dblclick", reset);
    video.addEventListener("pointerdown", down);
    video.addEventListener("pointermove", move);
    video.addEventListener("pointerup", up);
    video.addEventListener("pointercancel", up);
    // Comes after pointerup too, when there is nothing left to release.
    video.addEventListener("lostpointercapture", up);
    document.addEventListener("keydown", key);
    return () => {
      observer.disconnect();
      video.removeEventListener("resize", resized);
      video.removeEventListener("wheel", wheel);
      video.removeEventListener("dblclick", reset);
      video.removeEventListener("pointerdown", down);
      video.removeEventListener("pointermove", move);
      video.removeEventListener("pointerup", up);
      video.removeEventListener("pointercancel", up);
      video.removeEventListener("lostpointercapture", up);
      document.removeEventListener("keydown", key);
      setDragging(false);
    };
  }, [active, turned, playerRef, videoRef]);

  const reset = useCallback(() => setView(NORMAL), []);
  return { view, zoomed: isZoomed(view), dragging, reset };
}
