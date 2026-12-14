import SwiftUI

/// A running stream, edge to edge.
///
/// Design doc 5.3: the top of the screen belongs to the remote window, so there
/// is no toolbar; the floating ball is the only persistent control. Design doc
/// 5.4: a stall never blacks out the picture or blocks it with a modal; it
/// shows a small banner over the last frame.
struct StreamView: View {
    @ObservedObject var session: StreamSession
    @EnvironmentObject private var preferences: StreamPreferences

    var body: some View {
        StreamContent(session: session, input: session.input, preferences: preferences)
            .onAppear { AppDelegate.lock(.landscape) }
            .onDisappear { AppDelegate.lock(.all) }
    }
}

private struct StreamContent: View {
    @ObservedObject var session: StreamSession
    @ObservedObject var input: InputController
    @ObservedObject var preferences: StreamPreferences
    @State private var panelOpen = false
    @State private var keyboard = false

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            StreamSurface(session: session, geometry: input.geometry)
                .ignoresSafeArea()
                .accessibilityIdentifier("stream-surface")

            PointerOverlay(pointer: input.pointer, mode: input.mode, geometry: input.geometry)
                .ignoresSafeArea()

            if session.stage != .connecting {
                HotkeyLayer(
                    preset: preferences.preset,
                    input: input,
                    overlayOpacity: preferences.overlayOpacity.alpha
                )
            }

            if preferences.showTelemetry && session.stage != .connecting {
                TelemetryOverlay(
                    stage: session.stage,
                    path: session.path,
                    videoSize: input.geometry.videoSize,
                    fps: session.liveFps > 0 ? session.liveFps : Int(preferences.frameRate.rawValue)
                )
                .padding(.top, 10)
                .padding(.leading, 14)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                .allowsHitTesting(false)
                .transition(.opacity)
            }

            SoftKeyboard(visible: $keyboard, input: input)
                .frame(width: 1, height: 1)
                .opacity(0)

            if case .stalled = session.stage {
                StallBanner()
                    .frame(maxHeight: .infinity, alignment: .top)
                    .padding(.top, 12)
                    .allowsHitTesting(false)
            }

            if session.stage == .connecting {
                ConnectingOverlay(host: session.host.name, progress: session.progress) {
                    session.hangUp(lock: false)
                }
            }

            FloatingBall(health: health) {
                withAnimation(.easeOut(duration: 0.14)) { panelOpen.toggle() }
            }
            .ignoresSafeArea()

            if panelOpen {
                Color.black.opacity(0.56)
                    .ignoresSafeArea()
                    .transition(.opacity)
                    .onTapGesture {
                        withAnimation(.easeOut(duration: 0.12)) { panelOpen = false }
                    }
                ControlPanel(
                    session: session, input: input,
                    showKeyboard: { keyboard = true },
                    close: {
                        withAnimation(.easeOut(duration: 0.12)) { panelOpen = false }
                    })
                    .transition(.opacity.combined(with: .scale(scale: 0.97)))
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .defersSystemGestures(on: .all)
    }

    private var health: FloatingBall.Health {
        switch session.stage {
        case .stalled: return .stalled
        case .connecting: return .degraded
        default: return session.path.relayed ? .degraded : .good
        }
    }
}

/// Moonlight-style unobtrusive corner telemetry pill (`pointer-events: none`).
struct TelemetryOverlay: View {
    var stage: StreamSession.Stage
    var path: StreamSession.Path
    var videoSize: CGSize
    var fps: Int

    var body: some View {
        HStack(spacing: 6) {
            Circle()
                .fill(dotColor)
                .frame(width: 5, height: 5)
            Text(summaryText)
                .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(Color.white.opacity(0.90))
                .lineLimit(1)
        }
        .padding(.horizontal, 9)
        .padding(.vertical, 4.5)
        .background(
            Capsule()
                .fill(Color.black.opacity(0.58))
                .overlay(Capsule().strokeBorder(Color.white.opacity(0.15), lineWidth: 0.75))
        )
    }

    private var dotColor: Color {
        if case .stalled = stage { return WaystoneTheme.coral }
        return path.relayed ? WaystoneTheme.amber : WaystoneTheme.emerald
    }

    private var summaryText: String {
        let route = path.relayed ? "RELAY" : (path.lan ? "LAN" : "P2P")
        let rttPart = path.rttMs.map { "\(route) \($0)ms" } ?? route
        if videoSize.width > 0 && videoSize.height > 0 {
            return "\(rttPart) · \(Int(videoSize.width))×\(Int(videoSize.height)) · \(fps)fps"
        }
        return "\(rttPart) · \(fps)fps"
    }
}

/// Isolated cursor overlay so 60/120 Hz pointer motion never invalidates the
/// surrounding stream surface, hotkey layer, or floating ball.
private struct PointerOverlay: View {
    @ObservedObject var pointer: InputController.PointerState
    var mode: InputController.Mode
    var geometry: PictureGeometry

    var body: some View {
        let position = geometry.surfacePoint(x: pointer.cursor.x, y: pointer.cursor.y)
        if mode == .trackpad {
            LocalCursor(position: position)
        } else if pointer.directPointerActive {
            DirectTouchReticle(position: position)
        }
    }
}

/// Precision reticle that tracks the remote cursor in trackpad mode so motion
/// feels immediate before the encoded frame catches up.
private struct LocalCursor: View {
    var position: CGPoint

    var body: some View {
        ZStack {
            Circle()
                .stroke(.black.opacity(0.75), lineWidth: 2.5)
                .frame(width: 14, height: 14)
            Circle()
                .strokeBorder(.white.opacity(0.95), lineWidth: 1.25)
                .background(Circle().fill(.black.opacity(0.18)))
                .frame(width: 14, height: 14)
            Circle()
                .fill(.white)
                .frame(width: 2.5, height: 2.5)
        }
        .position(position)
        .allowsHitTesting(false)
    }
}

/// Subtle zero-latency touch feedback while hovering or dragging in direct mode.
private struct DirectTouchReticle: View {
    var position: CGPoint

    var body: some View {
        ZStack {
            Circle()
                .stroke(.black.opacity(0.45), lineWidth: 2)
                .frame(width: 18, height: 18)
            Circle()
                .strokeBorder(.white.opacity(0.75), lineWidth: 1)
                .frame(width: 18, height: 18)
        }
        .position(position)
        .allowsHitTesting(false)
    }
}

private struct StallBanner: View {
    var body: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(WaystoneTheme.coral)
                .frame(width: 5, height: 5)
            Text("网络波动，正在恢复画面…")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(WaystoneTheme.textPrimary)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 6)
        .hudGlassPanel(cornerRadius: 999)
        .transition(.move(edge: .top).combined(with: .opacity))
    }
}

private struct ConnectingOverlay: View {
    var host: String
    var progress: String
    var cancel: () -> Void

    var body: some View {
        ZStack {
            WaystoneTheme.canvas.ignoresSafeArea()

            VStack(alignment: .leading, spacing: 14) {
                Text(host)
                    .font(.system(size: 17, weight: .semibold))
                    .foregroundStyle(WaystoneTheme.textPrimary)
                    .lineLimit(1)

                ConsoleProgressBar()

                HStack(alignment: .center) {
                    Text(progress)
                        .font(.system(size: 12, weight: .regular, design: .monospaced))
                        .foregroundStyle(WaystoneTheme.textSecondary)
                        .lineLimit(1)

                    Spacer(minLength: 12)

                    Button {
                        Haptics.tap()
                        cancel()
                    } label: {
                        Text("取消")
                            .font(.system(size: 12, weight: .medium))
                            .foregroundStyle(WaystoneTheme.textSecondary)
                            .padding(.horizontal, 14)
                            .frame(height: 30)
                            .background(
                                RoundedRectangle(cornerRadius: 5, style: .continuous)
                                    .strokeBorder(WaystoneTheme.border, lineWidth: 0.75)
                            )
                    }
                    .buttonStyle(ConsoleButtonStyle())
                }
            }
            .frame(maxWidth: 320)
            .padding(.horizontal, 24)
        }
        .accessibilityIdentifier("connecting")
    }
}
