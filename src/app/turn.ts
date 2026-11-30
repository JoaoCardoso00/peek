/**
 * Turns the live sideways for someone holding the phone upright, without depending on the
 * system's rotation. The picture is turned by the page, which works on any phone.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import type { ZoomPhase } from "./zoom";

const UPRIGHT_TOUCH = "(pointer: coarse) and (orientation: portrait)";

/**
 * `available`: worth offering the button. `turned`: the player is sideways. It goes back
 * when the live ends or the page itself turns, and survives a reconnection.
 */
export function useTurn(phase: ZoomPhase) {
  const [available, setAvailable] = useState(false);
  const [wanted, setWanted] = useState(false);
  /** Full screen opened by this button, to be closed by it. */
  const ours = useRef(false);
  const turned = wanted && available && phase !== "off";

  useEffect(() => {
    const query = window.matchMedia(UPRIGHT_TOUCH);
    const read = () => setAvailable(query.matches);
    read();
    query.addEventListener("change", read);
    return () => query.removeEventListener("change", read);
  }, []);

  useEffect(() => {
    if (!available || phase === "off") setWanted(false);
  }, [available, phase]);

  useEffect(() => {
    if (!turned) return;
    // Leaving full screen with the phone's back gesture puts the picture back too.
    const changed = () => {
      if (!ours.current || document.fullscreenElement) return;
      ours.current = false;
      setWanted(false);
    };
    document.addEventListener("fullscreenchange", changed);
    return () => {
      document.removeEventListener("fullscreenchange", changed);
      if (!ours.current) return;
      ours.current = false;
      if (document.fullscreenElement) void document.exitFullscreen().catch(() => undefined);
    };
  }, [turned]);

  const toggle = useCallback(() => {
    if (turned) return setWanted(false);
    setWanted(true);
    // The whole page goes full screen: a full screen element cannot be turned. The iPhone
    // offers none, and the picture turns inside the browser.
    const root = document.documentElement;
    if (document.fullscreenElement || !root.requestFullscreen) return;
    ours.current = true;
    root.requestFullscreen().then(
      () => {
        // Turned back before the full screen finished opening.
        if (!ours.current) void document.exitFullscreen().catch(() => undefined);
      },
      () => {
        ours.current = false;
      }
    );
  }, [turned]);

  return { available, turned, toggle };
}
