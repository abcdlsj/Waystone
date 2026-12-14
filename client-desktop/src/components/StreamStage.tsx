import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Activity,
  Crosshair,
  Lock,
  Maximize2,
  Minimize2,
  MousePointer2,
  Network,
  PhoneOff,
  RefreshCw,
  Volume2,
  VolumeX,
  Wifi,
} from "lucide-react";
import {
  AnnexBDecoder,
  mapClientPointToNormalized,
  type RenderMetrics,
} from "../decoder";
import type { SavedForwardRule, SessionSnapshot } from "../types";
import { PortForwardPanel } from "./PortForwardPanel";

interface Props {
  session: SessionSnapshot;
  codec: "h264" | "h265";
  savedRules: SavedForwardRule[];
  registerFrameHandler: (cb: ((packet: ArrayBuffer) => void) | null) => void;
  onDisconnect: (lockScreen: boolean) => void;
  onSaveRules: (peerId: string, rules: SavedForwardRule[]) => Promise<void>;
  onStartForward: (localPort: number, remotePort: number) => Promise<void>;
  onStopForward: (localPort: number) => Promise<void>;
}

const MOVE_INTERVAL_MS = 4;

interface ResPreset {
  label: string;
  width: number;
  height: number;
}

const RES_PRESETS: ResPreset[] = [
  { label: "1080p", width: 1920, height: 1080 },
  { label: "1440p", width: 2560, height: 1440 },
  { label: "720p", width: 1280, height: 720 },
  { label: "4K", width: 3840, height: 2160 },
];

function modifierMask(e: KeyboardEvent): number {
  let m = 0;
  if (e.shiftKey) m |= 1 << 0;
  if (e.ctrlKey) m |= 1 << 1;
  if (e.altKey) m |= 1 << 2;
  if (e.metaKey) m |= 1 << 3;
  return m;
}

function mapMouseButton(button: number): number | null {
  switch (button) {
    case 0:
      return 0; // Left
    case 2:
      return 1; // Right
    case 1:
      return 2; // Middle
    case 3:
      return 3; // Back
    case 4:
      return 4; // Forward
    default:
      return null;
  }
}

function clampI16(v: number): number {
  return Math.max(-32768, Math.min(32767, Math.round(v)));
}

export const StreamStage: React.FC<Props> = ({
  session,
  codec,
  savedRules,
  registerFrameHandler,
  onDisconnect,
  onSaveRules,
  onStartForward,
  onStopForward,
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [metrics, setMetrics] = useState<RenderMetrics>({
    videoWidth: 0,
    videoHeight: 0,
    fps: 0,
    decodeQueue: 0,
    droppedFrames: 0,
  });
  const [decoderError, setDecoderError] = useState<string | null>(null);
  const [hudVisible, setHudVisible] = useState(true);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [audioOn, setAudioOn] = useState(true);
  const [fpsCap, setFpsCap] = useState<number>(60);
  const [resIdx, setResIdx] = useState<number>(0);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [pointerLocked, setPointerLocked] = useState(false);
  const [hideLocalCursor, setHideLocalCursor] = useState(false);
  const [showStats, setShowStats] = useState(false);
  const [lockToast, setLockToast] = useState(false);

  const hudTimer = useRef<number | null>(null);
  const toastTimer = useRef<number | null>(null);
  const lastMoveAt = useRef<number>(0);
  const pendingAbs = useRef<{ x: number; y: number } | null>(null);
  const pendingRel = useRef<{ dx: number; dy: number }>({ dx: 0, dy: 0 });
  const moveFlushTimer = useRef<number | null>(null);
  const lastNorm = useRef<{ x: number; y: number }>({ x: 0.5, y: 0.5 });

  const flushPendingMoves = useCallback(() => {
    if (moveFlushTimer.current !== null) {
      window.clearTimeout(moveFlushTimer.current);
      moveFlushTimer.current = null;
    }
    const rel = pendingRel.current;
    if (rel.dx !== 0 || rel.dy !== 0) {
      const dx = clampI16(rel.dx);
      const dy = clampI16(rel.dy);
      pendingRel.current = { dx: 0, dy: 0 };
      lastMoveAt.current = performance.now();
      invoke("send_mouse_move_rel", { dx, dy }).catch(() => {});
    }
    const abs = pendingAbs.current;
    if (abs) {
      pendingAbs.current = null;
      lastMoveAt.current = performance.now();
      invoke("send_mouse_move", abs).catch(() => {});
    }
  }, []);

  const scheduleMoveFlush = useCallback(() => {
    if (moveFlushTimer.current !== null) return;
    const elapsed = performance.now() - lastMoveAt.current;
    const delay = Math.max(1, MOVE_INTERVAL_MS - elapsed);
    moveFlushTimer.current = window.setTimeout(() => {
      moveFlushTimer.current = null;
      flushPendingMoves();
    }, delay);
  }, [flushPendingMoves]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const decoder = new AnnexBDecoder(
      canvas,
      codec,
      (m) => {
        setMetrics(m);
        setDecoderError(null);
      },
      (err) => setDecoderError(err),
      () => {
        invoke("request_keyframe").catch(() => {});
      },
    );
    registerFrameHandler((pkt) => decoder.pushPacket(pkt));
    return () => {
      registerFrameHandler(null);
      decoder.close();
      if (moveFlushTimer.current !== null) {
        window.clearTimeout(moveFlushTimer.current);
      }
    };
  }, [codec, registerFrameHandler]);

  const togglePointerLock = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    if (document.pointerLockElement === canvas) {
      document.exitPointerLock?.();
    } else if (canvas.requestPointerLock) {
      setDrawerOpen(false);
      setHudVisible(false);
      try {
        const res = canvas.requestPointerLock() as unknown as Promise<void> | undefined;
        if (res && typeof res.catch === "function") {
          res.catch(() => {});
        }
      } catch {
        // Pointer lock may be blocked if not triggered by a user gesture.
      }
    }
  }, []);

  const toggleFullscreen = useCallback(async () => {
    try {
      const win = getCurrentWindow();
      const next = !(await win.isFullscreen());
      await win.setFullscreen(next);
      setIsFullscreen(next);
    } catch {
      // ignore in browser preview
    }
  }, []);

  useEffect(() => {
    function onPointerLockChange() {
      const locked = document.pointerLockElement === canvasRef.current;
      setPointerLocked(locked);
      if (locked) {
        setLockToast(true);
        if (toastTimer.current) window.clearTimeout(toastTimer.current);
        toastTimer.current = window.setTimeout(() => setLockToast(false), 2400);
      } else {
        setLockToast(false);
        flushPendingMoves();
        invoke("release_all_input").catch(() => {});
      }
    }
    document.addEventListener("pointerlockchange", onPointerLockChange);
    return () => {
      document.removeEventListener("pointerlockchange", onPointerLockChange);
      if (toastTimer.current) window.clearTimeout(toastTimer.current);
      if (document.pointerLockElement === canvasRef.current) {
        document.exitPointerLock?.();
      }
    };
  }, [flushPendingMoves]);

  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      if (drawerOpen) return;
      if (
        (e.target as HTMLElement)?.tagName === "INPUT" ||
        (e.target as HTMLElement)?.tagName === "TEXTAREA"
      ) {
        return;
      }

      // Moonlight-style chord: Ctrl+Alt+Shift+<Key> controls the local stream stage
      // without colliding with normal remote OS or game shortcuts.
      if (e.ctrlKey && e.altKey && e.shiftKey && !e.metaKey) {
        if (e.code === "KeyM") {
          e.preventDefault();
          invoke("release_all_input").catch(() => {});
          togglePointerLock();
          return;
        }
        if (e.code === "KeyS") {
          e.preventDefault();
          setShowStats((v) => !v);
          return;
        }
        if (e.code === "KeyH") {
          e.preventDefault();
          setHudVisible((v) => !v);
          return;
        }
        if (e.code === "KeyF") {
          e.preventDefault();
          invoke("release_all_input").catch(() => {});
          toggleFullscreen();
          return;
        }
        if (e.code === "KeyQ") {
          e.preventDefault();
          invoke("release_all_input").catch(() => {});
          onDisconnect(false);
          return;
        }
      }

      e.preventDefault();
      invoke("send_key", {
        code: e.code,
        down: true,
        modifiers: modifierMask(e),
      }).catch(() => {});
    }

    function onKeyUp(e: KeyboardEvent) {
      if (drawerOpen) return;
      if (
        (e.target as HTMLElement)?.tagName === "INPUT" ||
        (e.target as HTMLElement)?.tagName === "TEXTAREA"
      ) {
        return;
      }
      e.preventDefault();
      invoke("send_key", {
        code: e.code,
        down: false,
        modifiers: modifierMask(e),
      }).catch(() => {});
    }

    function onBlur() {
      flushPendingMoves();
      invoke("release_all_input").catch(() => {});
    }

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", onBlur);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", onBlur);
    };
  }, [drawerOpen, flushPendingMoves, onDisconnect, toggleFullscreen, togglePointerLock]);

  function revealHud() {
    if (pointerLocked) return;
    setHudVisible(true);
    if (hudTimer.current) window.clearTimeout(hudTimer.current);
    hudTimer.current = window.setTimeout(() => {
      if (!drawerOpen) setHudVisible(false);
    }, 2800);
  }

  function handlePointerMove(e: React.PointerEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    if (!canvas) return;

    if (document.pointerLockElement === canvas) {
      const nativeEv = e.nativeEvent as PointerEvent & {
        getCoalescedEvents?: () => PointerEvent[];
      };
      const samples =
        typeof nativeEv.getCoalescedEvents === "function"
          ? nativeEv.getCoalescedEvents()
          : [nativeEv];
      let dx = 0;
      let dy = 0;
      if (samples.length > 0) {
        for (const s of samples) {
          dx += s.movementX || 0;
          dy += s.movementY || 0;
        }
      } else {
        dx = nativeEv.movementX || 0;
        dy = nativeEv.movementY || 0;
      }
      if (dx === 0 && dy === 0) return;

      const w = canvas.width || 1920;
      const h = canvas.height || 1080;
      lastNorm.current = {
        x: Math.max(0, Math.min(1, lastNorm.current.x + dx / w)),
        y: Math.max(0, Math.min(1, lastNorm.current.y + dy / h)),
      };

      pendingRel.current.dx += dx;
      pendingRel.current.dy += dy;
      if (performance.now() - lastMoveAt.current >= MOVE_INTERVAL_MS) {
        flushPendingMoves();
      } else {
        scheduleMoveFlush();
      }
      return;
    }

    if (e.clientY < 54) revealHud();
    const pt = mapClientPointToNormalized(canvas, e.clientX, e.clientY);
    if (!pt) return;
    lastNorm.current = pt;
    pendingAbs.current = pt;
    if (performance.now() - lastMoveAt.current >= MOVE_INTERVAL_MS) {
      flushPendingMoves();
    } else {
      scheduleMoveFlush();
    }
  }

  function handlePointerButton(
    e: React.PointerEvent<HTMLCanvasElement>,
    down: boolean,
  ) {
    e.preventDefault();
    const btn = mapMouseButton(e.button);
    const canvas = canvasRef.current;
    if (btn === null || !canvas) return;

    flushPendingMoves();

    if (document.pointerLockElement !== canvas) {
      try {
        if (down) {
          canvas.setPointerCapture(e.pointerId);
        } else if (canvas.hasPointerCapture(e.pointerId)) {
          canvas.releasePointerCapture(e.pointerId);
        }
      } catch {
        // Ignore capture errors if pointer already left.
      }
    }

    const pt =
      document.pointerLockElement === canvas
        ? lastNorm.current
        : mapClientPointToNormalized(canvas, e.clientX, e.clientY);
    if (!pt) return;
    lastNorm.current = pt;
    invoke("send_mouse_button", { button: btn, down, x: pt.x, y: pt.y }).catch(
      () => {},
    );
  }

  function handlePointerCancel(e: React.PointerEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    if (canvas && canvas.hasPointerCapture(e.pointerId)) {
      try {
        canvas.releasePointerCapture(e.pointerId);
      } catch {
        // ignore
      }
    }
    flushPendingMoves();
    invoke("release_all_input").catch(() => {});
  }

  function handleWheel(e: React.WheelEvent<HTMLCanvasElement>) {
    e.preventDefault();
    const dx = Math.max(-120, Math.min(120, Math.round(-e.deltaX / 3)));
    const dy = Math.max(-120, Math.min(120, Math.round(-e.deltaY / 3)));
    if (dx === 0 && dy === 0) return;
    invoke("send_mouse_wheel", { dx, dy }).catch(() => {});
  }

  function cycleFps() {
    const tiers = [120, 90, 60, 45, 30];
    const idx = tiers.indexOf(fpsCap);
    const next = tiers[(idx + 1) % tiers.length];
    setFpsCap(next);
    invoke("set_frame_rate", { fps: next }).catch(() => {});
  }

  function cycleResolution() {
    const nextIdx = (resIdx + 1) % RES_PRESETS.length;
    setResIdx(nextIdx);
    const preset = RES_PRESETS[nextIdx];
    invoke("set_resolution", { width: preset.width, height: preset.height }).catch(
      () => {},
    );
  }

  function toggleAudio() {
    const next = !audioOn;
    setAudioOn(next);
    invoke("set_audio_enabled", { enabled: next }).catch(() => {});
  }

  const cursorHidden = pointerLocked || hideLocalCursor;
  const activeRes = RES_PRESETS[resIdx];

  return (
    <div
      className="stream-stage"
      onMouseMove={(e) => e.clientY < 54 && revealHud()}
    >
      <canvas
        ref={canvasRef}
        className={`stream-canvas ${cursorHidden ? "is-cursor-hidden" : ""}`}
        onPointerMove={handlePointerMove}
        onPointerDown={(e) => handlePointerButton(e, true)}
        onPointerUp={(e) => handlePointerButton(e, false)}
        onPointerCancel={handlePointerCancel}
        onWheel={handleWheel}
        onContextMenu={(e) => e.preventDefault()}
      />

      {metrics.videoWidth === 0 && (
        <div className="stream-overlay-msg">
          <div className="spinner" />
          <div className="stream-overlay-title">
            {session.status === "connected"
              ? `Waiting for first frame from ${session.peer_name}…`
              : `Connecting to ${session.peer_name}…`}
          </div>
          {decoderError && (
            <div className="stream-overlay-err">{decoderError}</div>
          )}
        </div>
      )}

      {showStats && (
        <div className="stream-telemetry mono">
          <span className={session.relayed ? "telemetry-warn" : "telemetry-ok"}>
            {session.relayed ? "RELAY" : session.lan ? "LAN" : "P2P"}
            {session.rtt_ms !== null ? ` ${session.rtt_ms}ms` : ""}
          </span>
          <span className="telemetry-sep">·</span>
          <span>
            {metrics.videoWidth > 0
              ? `${metrics.videoWidth}×${metrics.videoHeight}`
              : activeRes.label}
          </span>
          <span className="telemetry-sep">·</span>
          <span>{metrics.fps}fps</span>
          <span className="telemetry-sep">·</span>
          <span>{codec.toUpperCase()}</span>
          <span className="telemetry-sep">·</span>
          <span>Q:{metrics.decodeQueue}</span>
          <span className="telemetry-sep">·</span>
          <span>DROP:{metrics.droppedFrames}</span>
          <span className="telemetry-sep">·</span>
          <span>{pointerLocked ? "REL" : "ABS"}</span>
        </div>
      )}

      {lockToast && (
        <div className="stream-toast">
          Relative mouse active · Press <kbd className="kbd-chip">Esc</kbd> or{" "}
          <kbd className="kbd-chip">⌃⌥⇧M</kbd> to release
        </div>
      )}

      <div
        className={`stream-hud ${
          !pointerLocked && (hudVisible || drawerOpen) ? "is-visible" : ""
        }`}
        onMouseEnter={() => {
          if (hudTimer.current) window.clearTimeout(hudTimer.current);
          setHudVisible(true);
        }}
        onMouseLeave={revealHud}
      >
        <div className="hud-segment">
          <span
            className={`status-dot ${session.status === "connected" ? "online" : "busy"}`}
          />
          <span className="hud-peer">{session.peer_name}</span>
          <span
            className={`hud-pill ${session.relayed ? "is-relay" : "is-direct"}`}
          >
            <Wifi size={11} />
            {session.relayed ? "Relay" : session.lan ? "LAN" : "P2P"}
            {session.rtt_ms !== null ? ` · ${session.rtt_ms}ms` : ""}
          </span>
          {metrics.fps > 0 && (
            <span className="hud-stat mono">
              {metrics.videoWidth}×{metrics.videoHeight} · {metrics.fps}fps
            </span>
          )}
        </div>

        <div className="hud-divider" />

        <div className="hud-actions">
          <button
            type="button"
            className="hud-btn mono"
            title="Cycle target resolution"
            onClick={cycleResolution}
          >
            {activeRes.label}
          </button>
          <button
            type="button"
            className="hud-btn mono"
            title="Cycle frame rate cap"
            onClick={cycleFps}
          >
            {fpsCap}fps
          </button>
          <button
            type="button"
            className={`hud-btn ${pointerLocked ? "is-active" : ""}`}
            title="Relative mouse / Pointer lock (Ctrl+Alt+Shift+M)"
            onClick={togglePointerLock}
          >
            <Crosshair size={13} />
            {pointerLocked && <span className="hud-count mono">REL</span>}
          </button>
          <button
            type="button"
            className={`hud-btn ${hideLocalCursor ? "is-active" : ""}`}
            title={
              hideLocalCursor
                ? "Show local cursor"
                : "Hide local cursor (avoid double cursor)"
            }
            onClick={() => setHideLocalCursor((v) => !v)}
          >
            <MousePointer2 size={13} />
          </button>
          <button
            type="button"
            className={`hud-btn ${showStats ? "is-active" : ""}`}
            title="Toggle performance telemetry (Ctrl+Alt+Shift+S)"
            onClick={() => setShowStats((v) => !v)}
          >
            <Activity size={13} />
          </button>
          <button
            type="button"
            className="hud-btn"
            title="Request keyframe"
            onClick={() => invoke("request_keyframe").catch(() => {})}
          >
            <RefreshCw size={13} />
          </button>
          <button
            type="button"
            className="hud-btn"
            title={audioOn ? "Mute remote audio" : "Unmute remote audio"}
            onClick={toggleAudio}
          >
            {audioOn ? <Volume2 size={13} /> : <VolumeX size={13} />}
          </button>
          <button
            type="button"
            className={`hud-btn ${drawerOpen ? "is-active" : ""}`}
            title="Port forwarding"
            onClick={() => setDrawerOpen((v) => !v)}
          >
            <Network size={13} />
            {session.forwards.length > 0 && (
              <span className="hud-count mono">{session.forwards.length}</span>
            )}
          </button>
          <button
            type="button"
            className="hud-btn"
            title={
              isFullscreen
                ? "Exit fullscreen (Ctrl+Alt+Shift+F)"
                : "Fullscreen (Ctrl+Alt+Shift+F)"
            }
            onClick={toggleFullscreen}
          >
            {isFullscreen ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
          </button>
          <button
            type="button"
            className="hud-btn"
            title="Lock remote screen & disconnect"
            onClick={() => onDisconnect(true)}
          >
            <Lock size={13} />
          </button>
          <button
            type="button"
            className="hud-btn danger"
            title="Disconnect (Ctrl+Alt+Shift+Q)"
            onClick={() => onDisconnect(false)}
          >
            <PhoneOff size={13} />
          </button>
        </div>
      </div>

      {drawerOpen && (
        <aside className="stream-drawer">
          <PortForwardPanel
            peerId={session.peer_id}
            savedRules={savedRules}
            activeForwards={session.forwards}
            tunnelReady={session.tunnel_ready}
            compact
            onSaveRules={onSaveRules}
            onStartForward={onStartForward}
            onStopForward={onStopForward}
          />
        </aside>
      )}
    </div>
  );
};
