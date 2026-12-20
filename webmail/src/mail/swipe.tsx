// Swipe actions of the message list (Settings > Mail > Customize actions > Swipe), applied on touch and pen swipes.
// 365: owa.AppBoot.m.16955bf4.js module 278846 (the swipe wrapper `l(...)` and `SwipeInProgressPlaceholder`) and module
// 13507 (`Tz` / `Mb` the stored actions, `Lm` / `S4` / `dX` colour and icon per action). Thresholds `c = {swipe: 3,
// action: 56, edgeSwipe: 15}`: a touch that starts within 15px of a screen edge is not a swipe; the row follows the finger
// once it moved more than 3px and further sideways than up or down (else it is a scroll); lifting after more than 56px
// runs the action (the row slides out in 200ms first). Dragging right does the "Swipe right" action and reveals it
// at the left edge (`qUrge`: flex-start, icon margin 15px), dragging left the "Swipe left" one at the right (`gR7_v`).
// The reveal is neutral (paneLighterBackground, foreground1) until the threshold, then the action's colours
// (Delete red, Archive green, Pin/Read brand, Flag marigold), icon 16px (20px at the roomy density).

import { tokens } from "@fluentui/react-components";
import {
  Archive20Regular,
  Delete20Regular,
  Flag20Regular,
  MailRead20Regular,
  MailUnread20Regular,
  Pin20Regular,
} from "@fluentui/react-icons";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type PointerEvent,
  type ReactNode,
} from "react";
import type { SwipeAction } from "../settings/local";

export const SWIPE_START = 3;
export const SWIPE_ACTION = 56;
export const SWIPE_EDGE = 15;
/** The slide-out before the action runs (365: `transform 200ms`, then `transitionend`). */
export const SWIPE_SLIDE_MS = 200;

/** What the finger has done so far: nothing yet, a scroll (vertical wins) or a swipe. */
export type SwipeIntent = "undecided" | "scroll" | "swipe";

/** 365 `onTouchMove`: nothing is decided within the first pixels; then a move that is not further sideways than
 * vertical is a scroll, the rest a swipe. */
export function swipeIntent(dx: number, dy: number): SwipeIntent {
  const x = Math.abs(dx);
  const y = Math.abs(dy);
  if (x <= SWIPE_START && y <= SWIPE_START) return "undecided";
  return x <= y ? "scroll" : "swipe";
}

/** True when a touch that starts at `x` is on a screen edge (the browser's back gesture). */
export function onEdge(x: number, width: number): boolean {
  return x < SWIPE_EDGE || x > width - SWIPE_EDGE;
}

/** 365 `onTouchEnd`: more than 56px either way runs the action of that side (when there is one). */
export function swipeCommits(dx: number, action: SwipeAction): boolean {
  return Math.abs(dx) > SWIPE_ACTION && action !== "none";
}

const COLORS: Record<Exclude<SwipeAction, "none">, [string, string]> = {
  delete: [
    tokens.colorPaletteRedBackground1,
    tokens.colorPaletteRedForeground1,
  ],
  archive: [
    tokens.colorPaletteGreenBackground1,
    tokens.colorPaletteGreenForeground1,
  ],
  pin: [tokens.colorBrandBackground2, tokens.colorBrandForeground2],
  read: [tokens.colorBrandBackground2, tokens.colorBrandForeground2],
  flag: [
    tokens.colorPaletteMarigoldBackground1,
    tokens.colorPaletteMarigoldForeground1,
  ],
};

function icon(action: SwipeAction, unread: boolean): ReactNode {
  switch (action) {
    case "delete":
      return <Delete20Regular />;
    case "archive":
      return <Archive20Regular />;
    case "pin":
      return <Pin20Regular />;
    case "flag":
      return <Flag20Regular />;
    case "read":
      return unread ? <MailRead20Regular /> : <MailUnread20Regular />;
    default:
      return null;
  }
}

/** The coloured strip under a row that is being swiped. */
export function SwipeReveal({
  right,
  action,
  passed,
  unread,
  top,
  height,
  big,
}: {
  right: boolean;
  action: SwipeAction;
  passed: boolean;
  unread: boolean;
  top: number;
  height: number;
  big: boolean;
}) {
  if (action === "none") return null;
  const [bg, fg] = COLORS[action];
  return (
    <div
      data-testid={`swipe-reveal-${right ? "right" : "left"}`}
      data-swipe-action={action}
      data-swipe-passed={passed || undefined}
      aria-hidden
      style={{
        position: "absolute",
        left: 0,
        right: 0,
        top,
        height,
        display: "flex",
        alignItems: "center",
        justifyContent: right ? "flex-start" : "flex-end",
        backgroundColor: passed ? bg : tokens.colorNeutralBackground2,
        color: passed ? fg : tokens.colorNeutralForeground1,
        [right ? "paddingLeft" : "paddingRight"]: 15,
        fontSize: big ? 20 : 16,
      }}
    >
      <span style={{ display: "flex", fontSize: "inherit" }}>
        {icon(action, unread)}
      </span>
    </div>
  );
}

interface Gesture {
  id: number;
  x: number;
  y: number;
  dx: number;
  intent: SwipeIntent;
}

export interface SwipeState {
  dx: number;
  /** Released past the threshold: sliding out before the action runs. */
  commit: boolean;
}

/**
 * Pointer handlers for a swipeable row: only `touch` and `pen` pointers (a mouse does not swipe). `actionFor(dx)` is the
 * action of the side a drag of that sign reveals; `run` is called with it once the row has slid out.
 */
export function useSwipe(
  actionFor: (dx: number) => SwipeAction,
  run: (action: SwipeAction) => void,
) {
  const [state, setState] = useState<SwipeState | null>(null);
  const gesture = useRef<Gesture | null>(null);
  const swiped = useRef(false);
  const timer = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  const actionRef = useRef(actionFor);
  actionRef.current = actionFor;
  const runRef = useRef(run);
  runRef.current = run;

  const onPointerDown = useCallback((e: PointerEvent<HTMLElement>) => {
    if (
      e.pointerType === "mouse" ||
      !e.isPrimary ||
      onEdge(e.clientX, window.innerWidth)
    )
      return;
    gesture.current = {
      id: e.pointerId,
      x: e.clientX,
      y: e.clientY,
      dx: 0,
      intent: "undecided",
    };
  }, []);
  const onPointerMove = useCallback((e: PointerEvent<HTMLElement>) => {
    const g = gesture.current;
    if (!g || e.pointerId !== g.id || g.intent === "scroll") return;
    const dx = e.clientX - g.x;
    if (g.intent === "undecided") {
      g.intent = swipeIntent(dx, e.clientY - g.y);
      if (g.intent !== "swipe") return;
      e.currentTarget.setPointerCapture?.(e.pointerId);
    }
    g.dx = dx;
    // The row follows the finger only towards a side that has an action (365: `moveX>0&&M()||moveX<0&&T()`).
    setState({ dx: actionRef.current(dx) === "none" ? 0 : dx, commit: false });
  }, []);
  const end = useCallback(
    (e: PointerEvent<HTMLElement>, cancelled: boolean) => {
      const g = gesture.current;
      if (!g || e.pointerId !== g.id) return;
      gesture.current = null;
      if (g.intent !== "swipe") return;
      // The click that follows the lift is not a tap on the row.
      swiped.current = true;
      window.setTimeout(() => (swiped.current = false), 400);
      const action = actionRef.current(g.dx);
      if (cancelled || !swipeCommits(g.dx, action)) return setState(null);
      const w = e.currentTarget.getBoundingClientRect().width;
      setState({ dx: g.dx > 0 ? w : -w, commit: true });
      window.clearTimeout(timer.current);
      timer.current = window.setTimeout(() => {
        setState(null);
        runRef.current(action);
      }, SWIPE_SLIDE_MS + 20);
    },
    [],
  );
  return {
    state,
    /** True once for the click that ends a swipe. */
    consumeClick: () => {
      const s = swiped.current;
      swiped.current = false;
      return s;
    },
    handlers: {
      onPointerDown,
      onPointerMove,
      onPointerUp: (e: PointerEvent<HTMLElement>) => end(e, false),
      onPointerCancel: (e: PointerEvent<HTMLElement>) => end(e, true),
    },
  };
}
