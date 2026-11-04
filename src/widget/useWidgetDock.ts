import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type DockState = { docked: boolean; parked: "left" | "right" | null };
type DockAction = "reveal" | "retract";

export function useWidgetDock(
  shell: RefObject<HTMLDivElement | null>,
  openingMenu: RefObject<boolean>,
  onError: (error: string) => void,
) {
  const [parked, setParked] = useState<DockState["parked"]>(null);
  const docked = useRef(false);
  const timer = useRef<number | undefined>(undefined);
  const cancel = useCallback(() => window.clearTimeout(timer.current), []);
  const send = useCallback((action: DockAction) => {
    void invoke("update_widget_dock", { action }).catch((reason: unknown) => onError(String(reason)));
  }, [onError]);

  const scheduleRetract = useCallback(() => {
    cancel();
    if (!docked.current) return;
    timer.current = window.setTimeout(() => {
      if (!openingMenu.current && !shell.current?.matches(":hover, :focus-visible, :has(:focus-visible)")) {
        send("retract");
      }
    }, 400);
  }, [cancel, openingMenu, send, shell]);

  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    const releases: Array<() => void> = [];
    function subscribe<T>(event: string, callback: (payload: T) => void) {
      void listen<T>(event, ({ payload }) => callback(payload)).then((release) => {
        if (disposed) release();
        else releases.push(release);
      }).catch((reason: unknown) => {
        if (!disposed) onError(String(reason));
      });
    }
    subscribe<DockState>("widget-dock-state", (state) => {
      cancel();
      docked.current = state.docked && !state.parked;
      setParked(state.parked);
      if (docked.current) scheduleRetract();
    });
    subscribe("widget-dock-moving", cancel);
    return () => {
      disposed = true;
      cancel();
      for (const release of releases) release();
    };
  }, [cancel, onError, scheduleRetract, send]);

  return {
    parked,
    cancel,
    scheduleRetract,
    scheduleReveal: () => {
      cancel();
      timer.current = window.setTimeout(() => send("reveal"), 150);
    },
    reveal: () => {
      cancel();
      send("reveal");
    },
  };
}
