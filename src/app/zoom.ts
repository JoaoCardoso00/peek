/**
 * Zoom for the person watching: only their picture is enlarged, in their browser.
 * Nothing is sent to the host or to the room.
 */
import { useCallback, useEffect, useState, type RefObject } from "react";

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

const distance = (a: Point, b: Point) => Math.hypot(a.x - b.x, a.y - b.y);
const middle = (a: Point, b: Point): Point => ({ x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 });

/**
 * Wheel, drag, pinch, double click or tap and the + - 0 keys over the video, while `active`.
 * Leaving the live goes back to the normal size.
 */
export function useZoom(
  playerRef: RefObject<HTMLElement | null>,
  videoRef: RefObject<HTMLVideoElement | null>,
  active: boolean
) {
  const [view, setView] = useState(NORMAL);
  const [dragging, setDragging] = useState(false);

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
      return { x: event.clientX - box.left - box.width / 2, y: event.clientY - box.top - box.height / 2 };
    };
    const zoomBy = (factor: number, point: Point) => {
      const frame = measure();
      setView((now) => moveView(now, now.scale * factor, point, point, frame));
    };
    const reset = () => setView(NORMAL);

    let shown = measure();
    const resized = () => {
      const before = shown;
      const after = measure();
      shown = after;
      setView((now) => resizeView(now, before, after));
    };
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
      if (event.target instanceof Element && event.target.closest("input, textarea, select")) return;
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
      document.removeEventListener("keydown", key);
      setView(NORMAL);
      setDragging(false);
    };
  }, [active, playerRef, videoRef]);

  const reset = useCallback(() => setView(NORMAL), []);
  // Rounding leftovers from zooming back out don't count.
  const zoomed = view.scale > 1.001;
  return { view, zoomed, dragging, reset };
}
