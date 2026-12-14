import React, { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  Activity,
  ChevronDown,
  ChevronUp,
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
const FPS_TIERS = [30, 45, 60, 90, 120] as const;

interface ResPreset {
  label: string;
  width: number;
  height: number;
}

const RES_PRESETS: ResPreset[] = [
  { label: "720p", width: 1280, height: 720 },
  { label: "1080p", width: 1920, height: 1080 },
  { label: "1440p", width: 2560, height: 1440 },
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
  const [hudExpanded, setHudExpanded] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [audioOn, setAudioOn] = useState(true);
  const [fpsCap, setFpsCap] = useState<number>(60);
  const [resIdx, setResIdx] = useState<number>(1);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [pointerLocked, setPointerLocked] = useState(false);
  const [hideLocalCursor, setHideLocalCursor] = useState(false);
  const [showStats, setShowStats] = useState(false);
  const [lockToast, setLockToast] = useState(false);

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
      setHudExpanded(false);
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
        setHudExpanded(false);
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
          setHudExpanded((v) => !v);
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
  }, [
    drawerOpen,
    flushPendingMoves,
    onDisconnect,
    toggleFullscreen,
    togglePointerLock,
  ]);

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
    if (down && hudExpanded) {
      setHudExpanded(false);
    }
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

  function selectFps(fps: number) {
    setFpsCap(fps);
    invoke("set_frame_rate", { fps }).catch(() => {});
  }

  function selectResolution(index: number) {
    setResIdx(index);
    const preset = RES_PRESETS[index];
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
  const pathLabel = session.relayed ? "RELAY" : session.lan ? "LAN" : "P2P";

  return (
    <div className="stream-stage">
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

      {/* Moonlight-style compact 2-row telemetry overlay */}
      {showStats && (
        <div className="stream-telemetry mono">
          <div className="telemetry-row">
            <span
              className={`status-dot ${session.status === "connected" ? "online" : "busy"}`}
            />
            <span className={session.relayed ? "telemetry-warn" : "telemetry-ok"}>
              {pathLabel}
              {session.rtt_ms !== null ? ` ${session.rtt_ms}ms` : ""}
            </span>
            <span className="telemetry-sep">·</span>
            <span>
              {metrics.videoWidth > 0
                ? `${metrics.videoWidth}×${metrics.videoHeight}@${metrics.fps}`
                : `${activeRes.label}@${fpsCap}`}
            </span>
            <span className="telemetry-sep">·</span>
            <span>{codec.toUpperCase()}</span>
          </div>
          <div className="telemetry-row telemetry-sub">
            <span>Q:{metrics.decodeQueue}</span>
            <span className="telemetry-sep">·</span>
            <span>DROP:{metrics.droppedFrames}</span>
            <span className="telemetry-sep">·</span>
            <span>MOUSE:{pointerLocked ? "REL" : "ABS"}</span>
          </div>
        </div>
      )}

      {lockToast && (
        <div className="stream-toast">
          Relative mouse active · Press <kbd className="kbd-chip">Esc</kbd> or{" "}
          <kbd className="kbd-chip">⌃⌥⇧M</kbd> to release
        </div>
      )}

      {/* UU Remote / Parsec-style magnetic top-center handle pill + structured control dock */}
      {!pointerLocked && (
        <div className={`hud-anchor ${hudExpanded ? "is-open" : ""}`}>
          <button
            type="button"
            className="hud-handle"
            onClick={() => setHudExpanded((v) => !v)}
            title="Toggle stream controls (Ctrl+Alt+Shift+H)"
          >
            <span
              className={`status-dot ${session.status === "connected" ? "online" : "busy"}`}
            />
            <span className="hud-handle-peer">{session.peer_name}</span>
            <span
              className={`hud-handle-metric mono ${session.relayed ? "is-relay" : "is-direct"}`}
            >
              {pathLabel}
              {session.rtt_ms !== null ? ` ${session.rtt_ms}ms` : ""}
            </span>
            {metrics.fps > 0 && (
              <span className="hud-handle-fps mono">{metrics.fps}fps</span>
            )}
            {hudExpanded ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
          </button>

          {hudExpanded && (
            <div className="hud-popover">
              {/* Header */}
              <div className="hud-pop-head">
                <div className="hud-pop-title">
                  <span className="hud-peer">{session.peer_name}</span>
                  <span
                    className={`hud-pill ${session.relayed ? "is-relay" : "is-direct"}`}
                  >
                    <Wifi size={10} />
                    {pathLabel}
                    {session.rtt_ms !== null ? ` · ${session.rtt_ms}ms` : ""}
                  </span>
                </div>
                <div className="hud-pop-end">
                  <button
                    type="button"
                    className="hud-icon-btn"
                    title="Lock remote screen & disconnect"
                    onClick={() => onDisconnect(true)}
                  >
                    <Lock size={13} />
                  </button>
                  <button
                    type="button"
                    className="hud-icon-btn danger"
                    title="Disconnect (Ctrl+Alt+Shift+Q)"
                    onClick={() => onDisconnect(false)}
                  >
                    <PhoneOff size={13} />
                  </button>
                </div>
              </div>

              {/* Zone 1: Video & Frame Rate */}
              <div className="hud-section">
                <div className="hud-section-row">
                  <span className="hud-label">RESOLUTION</span>
                  <span className="hud-meta mono">
                    {metrics.videoWidth > 0
                      ? `${metrics.videoWidth}×${metrics.videoHeight}`
                      : activeRes.label}{" "}
                    · {codec.toUpperCase()}
                  </span>
                </div>
                <div className="hud-seg">
                  {RES_PRESETS.map((preset, idx) => (
                    <button
                      key={preset.label}
                      type="button"
                      className={resIdx === idx ? "is-active" : ""}
                      onClick={() => selectResolution(idx)}
                    >
                      {preset.label}
                    </button>
                  ))}
                </div>

                <div className="hud-section-row hud-row-gap">
                  <span className="hud-label">FRAME RATE</span>
                  <span className="hud-meta mono">
                    {metrics.fps > 0 ? `${metrics.fps} actual` : `${fpsCap} cap`}
                  </span>
                </div>
                <div className="hud-seg">
                  {FPS_TIERS.map((tier) => (
                    <button
                      key={tier}
                      type="button"
                      className={fpsCap === tier ? "is-active" : ""}
                      onClick={() => selectFps(tier)}
                    >
                      {tier}
                    </button>
                  ))}
                </div>
              </div>

              {/* Zone 2: Input & Feel 2x2 tiles */}
              <div className="hud-section">
                <span className="hud-label">CONTROL &amp; FEEL</span>
                <div className="hud-tile-grid">
                  <button
                    type="button"
                    className={`hud-tile ${pointerLocked ? "is-active" : ""}`}
                    onClick={togglePointerLock}
                  >
                    <Crosshair size={14} />
                    <div className="hud-tile-text">
                      <span className="hud-tile-name">Relative Mouse</span>
                      <span className="hud-tile-sub">FPS / 3D Lock</span>
                    </div>
                  </button>
                  <button
                    type="button"
                    className={`hud-tile ${hideLocalCursor ? "is-active" : ""}`}
                    onClick={() => setHideLocalCursor((v) => !v)}
                  >
                    <MousePointer2 size={14} />
                    <div className="hud-tile-text">
                      <span className="hud-tile-name">Local Cursor</span>
                      <span className="hud-tile-sub">
                        {hideLocalCursor ? "Hidden" : "Visible"}
                      </span>
                    </div>
                  </button>
                  <button
                    type="button"
                    className={`hud-tile ${audioOn ? "is-active" : ""}`}
                    onClick={toggleAudio}
                  >
                    {audioOn ? <Volume2 size={14} /> : <VolumeX size={14} />}
                    <div className="hud-tile-text">
                      <span className="hud-tile-name">Remote Audio</span>
                      <span className="hud-tile-sub">
                        {audioOn ? "Playing" : "Muted"}
                      </span>
                    </div>
                  </button>
                  <button
                    type="button"
                    className={`hud-tile ${showStats ? "is-active" : ""}`}
                    onClick={() => setShowStats((v) => !v)}
                  >
                    <Activity size={14} />
                    <div className="hud-tile-text">
                      <span className="hud-tile-name">Perf Overlay</span>
                      <span className="hud-tile-sub">
                        {showStats ? "On" : "Off"}
                      </span>
                    </div>
                  </button>
                </div>
              </div>

              {/* Zone 3: Quick Actions */}
              <div className="hud-quick-row">
                <button
                  type="button"
                  className="hud-quick-btn"
                  onClick={() => invoke("request_keyframe").catch(() => {})}
                >
                  <RefreshCw size={12} />
                  <span>Keyframe</span>
                </button>
                <button
                  type="button"
                  className={`hud-quick-btn ${drawerOpen ? "is-active" : ""}`}
                  onClick={() => setDrawerOpen((v) => !v)}
                >
                  <Network size={12} />
                  <span>
                    Forwards
                    {session.forwards.length > 0
                      ? ` (${session.forwards.length})`
                      : ""}
                  </span>
                </button>
                <button
                  type="button"
                  className="hud-quick-btn"
                  onClick={toggleFullscreen}
                >
                  {isFullscreen ? (
                    <Minimize2 size={12} />
                  ) : (
                    <Maximize2 size={12} />
                  )}
                  <span>{isFullscreen ? "Window" : "Fullscreen"}</span>
                </button>
              </div>

              {/* Footer Shortcut Strip */}
              <div className="hud-pop-foot">
                <span>
                  <kbd className="kbd-chip">⌃⌥⇧M</kbd> Lock
                </span>
                <span>
                  <kbd className="kbd-chip">⌃⌥⇧S</kbd> Stats
                </span>
                <span>
                  <kbd className="kbd-chip">⌃⌥⇧H</kbd> Menu
                </span>
                <span>
                  <kbd className="kbd-chip">⌃⌥⇧Q</kbd> Exit
                </span>
              </div>
            </div>
          )}
        </div>
      )}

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
