import SwiftUI

/// Renders a `HotkeyPreset`: glassmorphic keycaps, edge zones, and the virtual
/// thumb joystick with user-adjustable overlay opacity.
struct HotkeyLayer: View {
    let preset: HotkeyPreset
    @ObservedObject var input: InputController
    var overlayOpacity: Double = 0.76

    var body: some View {
        ZStack {
            ForEach(preset.edgeZones) { zone in
                EdgeZoneView(zone: zone, input: input, overlayOpacity: overlayOpacity)
            }
            ForEach(preset.groups) { group in
                CapsuleGroup(group: group, input: input, overlayOpacity: overlayOpacity)
            }
            if let joystick = preset.joystick {
                JoystickView(layout: joystick, input: input, overlayOpacity: overlayOpacity)
                    .padding(.leading, 34)
                    .padding(.bottom, 28)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomLeading)
            }
        }
    }
}

private struct CapsuleGroup: View {
    let group: HotkeyGroup
    @ObservedObject var input: InputController
    let overlayOpacity: Double

    var body: some View {
        layout
            .padding(padding)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: alignment)
    }

    @ViewBuilder
    private var layout: some View {
        switch group.anchor {
        case .leading, .trailing:
            VStack(alignment: group.anchor == .trailing ? .trailing : .leading, spacing: 10) {
                ForEach(group.buttons) { button in
                    HotkeyCapsule(
                        button: button,
                        style: .sidePill,
                        input: input,
                        overlayOpacity: overlayOpacity
                    )
                }
            }
        case .top:
            HStack(spacing: 8) {
                ForEach(group.buttons) { button in
                    HotkeyCapsule(
                        button: button,
                        style: .topPill,
                        input: input,
                        overlayOpacity: overlayOpacity
                    )
                }
            }
        case .bottomTrailing:
            ThumbArcCluster(buttons: group.buttons, input: input, overlayOpacity: overlayOpacity)
        }
    }

    private var alignment: Alignment {
        switch group.anchor {
        case .leading: return .leading
        case .trailing: return .trailing
        case .top: return .top
        case .bottomTrailing: return .bottomTrailing
        }
    }

    private var padding: EdgeInsets {
        switch group.anchor {
        // Clear of the floating ball, which lives on the trailing edge.
        case .trailing: return EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 54)
        case .leading: return EdgeInsets(top: 0, leading: 16, bottom: 0, trailing: 0)
        case .top: return EdgeInsets(top: 12, leading: 0, bottom: 0, trailing: 0)
        case .bottomTrailing: return EdgeInsets(top: 0, leading: 0, bottom: 26, trailing: 50)
        }
    }
}

/// Ergonomic right-hand thumb cluster: compact circular skill orbs (`1-4`)
/// above a curved action row with an enlarged outer-bottom primary thumb pad.
private struct ThumbArcCluster: View {
    let buttons: [HotkeyButton]
    @ObservedObject var input: InputController
    let overlayOpacity: Double

    private var skillButtons: [HotkeyButton] {
        buttons.filter { $0.cap == nil }
    }

    private var actionButtons: [HotkeyButton] {
        buttons.filter { $0.cap != nil }
    }

    var body: some View {
        VStack(alignment: .trailing, spacing: 12) {
            if !skillButtons.isEmpty {
                HStack(spacing: 9) {
                    ForEach(Array(skillButtons.enumerated()), id: \.element.id) { idx, button in
                        HotkeyCapsule(
                            button: button,
                            style: .skillOrb,
                            input: input,
                            overlayOpacity: overlayOpacity
                        )
                        .offset(y: arcOffset(index: idx, count: skillButtons.count))
                    }
                }
                .padding(.trailing, 8)
            }

            if !actionButtons.isEmpty {
                HStack(alignment: .bottom, spacing: 11) {
                    ForEach(actionButtons) { button in
                        HotkeyCapsule(
                            button: button,
                            style: button.emphasis ? .primaryActionOrb : .actionOrb,
                            input: input,
                            overlayOpacity: overlayOpacity
                        )
                    }
                }
            }
        }
    }

    /// Subtle downward curve on outer skill orbs so they follow natural thumb sweep.
    private func arcOffset(index: Int, count: Int) -> CGFloat {
        guard count >= 3 else { return 0 }
        let normalized = Double(index) / Double(count - 1) // 0...1
        let distFromCenter = abs(normalized - 0.5) * 2     // 0 at center, 1 at edges
        return CGFloat(distFromCenter * distFromCenter * 5)
    }
}

/// Translucent glassmorphic on-screen control with specular rim and immediate
/// press/latch feedback.
private struct HotkeyCapsule: View {
    enum Style {
        case sidePill
        case topPill
        case skillOrb
        case actionOrb
        case primaryActionOrb
    }

    let button: HotkeyButton
    let style: Style
    @ObservedObject var input: InputController
    let overlayOpacity: Double
    @State private var pressed = false

    private var latched: Bool {
        if case .toggle(let key) = button.action { return input.latchedKeys.contains(key) }
        return false
    }

    var body: some View {
        labelContent
            .foregroundStyle(latched ? WaystoneTheme.amberInk : Color.white.opacity(0.95))
            .frame(minWidth: minWidth, minHeight: minHeight)
            .background { backgroundLayer }
            .overlay { borderLayer }
            .shadow(
                color: latched ? WaystoneTheme.amber.opacity(0.35) : Color.black.opacity(0.35),
                radius: latched ? 10 : 6,
                y: 3
            )
            .scaleEffect(pressed ? 0.93 : 1.0)
            .opacity(pressed || latched ? 1.0 : overlayOpacity)
            .contentShape(hitShape)
            .gesture(
                DragGesture(minimumDistance: 0)
                    .onChanged { _ in
                        guard !pressed else { return }
                        pressed = true
                        if case .click = button.action {
                            // `InputController.perform(.click)` emits its own haptic.
                        } else {
                            Haptics.tap()
                        }
                        input.perform(button.action, down: true)
                    }
                    .onEnded { _ in
                        pressed = false
                        input.perform(button.action, down: false)
                    }
            )
            .animation(.easeOut(duration: 0.08), value: pressed)
            .animation(.easeOut(duration: 0.14), value: latched)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(button.title)
            .accessibilityValue(latched ? "已按住" : "")
            .accessibilityAddTraits(.isButton)
    }

    @ViewBuilder
    private var labelContent: some View {
        switch style {
        case .topPill:
            HStack(spacing: 6) {
                if let symbol = button.symbol {
                    Image(systemName: symbol)
                        .font(.system(size: 10.5, weight: .semibold))
                        .foregroundStyle(latched ? WaystoneTheme.amberInk : Color.white.opacity(0.82))
                }
                Text(button.title)
                    .font(.system(size: 12, weight: .semibold))
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                if let cap = button.cap {
                    keycapTag(cap)
                }
            }
            .padding(.horizontal, 13)
            .padding(.vertical, 6)

        case .sidePill:
            HStack(spacing: 8) {
                if let symbol = button.symbol {
                    Image(systemName: symbol)
                        .font(.system(size: button.emphasis ? 12 : 11, weight: .semibold))
                        .foregroundStyle(
                            latched
                                ? WaystoneTheme.amberInk
                                : (button.emphasis ? Color.white : Color.white.opacity(0.75))
                        )
                        .frame(width: 14)
                }
                VStack(alignment: .leading, spacing: 1.5) {
                    Text(button.title)
                        .font(.system(size: button.emphasis ? 12.5 : 11.5, weight: .semibold))
                        .lineLimit(1)
                    if let cap = button.cap {
                        Text(cap.uppercased())
                            .font(.system(size: 9, weight: .medium, design: .monospaced))
                            .foregroundStyle(latched ? WaystoneTheme.amberInk.opacity(0.75) : Color.white.opacity(0.55))
                            .lineLimit(1)
                    }
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, button.emphasis ? 9 : 7)

        case .skillOrb:
            Text(button.title)
                .font(.system(size: 13.5, weight: .semibold, design: .monospaced))
                .lineLimit(1)

        case .actionOrb:
            VStack(spacing: 1) {
                if let symbol = button.symbol {
                    Image(systemName: symbol)
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Color.white.opacity(0.92))
                }
                Text(button.title)
                    .font(.system(size: 9.5, weight: .semibold))
                    .lineLimit(1)
                if let cap = button.cap {
                    Text(cap.uppercased())
                        .font(.system(size: 7.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.54))
                        .lineLimit(1)
                }
            }

        case .primaryActionOrb:
            VStack(spacing: 1.5) {
                if let symbol = button.symbol {
                    Image(systemName: symbol)
                        .font(.system(size: 15, weight: .bold))
                        .foregroundStyle(Color.white)
                }
                Text(button.title)
                    .font(.system(size: 10.5, weight: .semibold))
                    .lineLimit(1)
                if let cap = button.cap {
                    Text(cap.uppercased())
                        .font(.system(size: 8, weight: .medium, design: .monospaced))
                        .foregroundStyle(Color.white.opacity(0.60))
                        .lineLimit(1)
                }
            }
        }
    }

    private func keycapTag(_ text: String) -> some View {
        Text(text.uppercased())
            .font(.system(size: 9, weight: .semibold, design: .monospaced))
            .foregroundStyle(latched ? WaystoneTheme.amberInk.opacity(0.85) : Color.white.opacity(0.72))
            .padding(.horizontal, 5)
            .padding(.vertical, 1.5)
            .background(
                Capsule()
                    .fill(latched ? Color.black.opacity(0.14) : Color.white.opacity(0.10))
            )
            .fixedSize(horizontal: true, vertical: false)
    }

    private var isCircular: Bool {
        switch style {
        case .skillOrb, .actionOrb, .primaryActionOrb: return true
        case .sidePill, .topPill: return false
        }
    }

    private var minWidth: CGFloat {
        switch style {
        case .sidePill: return button.emphasis ? 98 : 88
        case .topPill: return 88
        case .skillOrb: return 40
        case .actionOrb: return 56
        case .primaryActionOrb: return 66
        }
    }

    private var minHeight: CGFloat {
        switch style {
        case .sidePill: return button.emphasis ? 44 : 38
        case .topPill: return 30
        case .skillOrb: return 40
        case .actionOrb: return 56
        case .primaryActionOrb: return 66
        }
    }

    private var hitShape: AnyShape {
        if isCircular {
            return AnyShape(Circle())
        }
        return AnyShape(Capsule())
    }

    @ViewBuilder
    private var backgroundLayer: some View {
        if isCircular {
            ZStack {
                if latched {
                    Circle().fill(WaystoneTheme.amber)
                } else {
                    Circle().fill(.ultraThinMaterial)
                    Circle().fill(
                        pressed
                            ? Color.white.opacity(0.24)
                            : Color(white: button.emphasis ? 0.09 : 0.05).opacity(button.emphasis ? 0.72 : 0.62)
                    )
                }
            }
        } else {
            ZStack {
                if latched {
                    Capsule().fill(WaystoneTheme.amber)
                } else {
                    Capsule().fill(.ultraThinMaterial)
                    Capsule().fill(
                        pressed
                            ? Color.white.opacity(0.22)
                            : Color(white: button.emphasis ? 0.09 : 0.05).opacity(button.emphasis ? 0.76 : 0.64)
                    )
                }
            }
        }
    }

    @ViewBuilder
    private var borderLayer: some View {
        let rimGradient = LinearGradient(
            colors: [
                Color.white.opacity(pressed ? 0.70 : (button.emphasis ? 0.44 : 0.28)),
                Color.white.opacity(pressed ? 0.28 : (button.emphasis ? 0.16 : 0.08)),
            ],
            startPoint: .top,
            endPoint: .bottom
        )
        if isCircular {
            Circle()
                .strokeBorder(
                    latched ? AnyShapeStyle(WaystoneTheme.amber) : AnyShapeStyle(rimGradient),
                    lineWidth: button.emphasis || pressed ? 1.1 : 0.85
                )
        } else {
            Capsule()
                .strokeBorder(
                    latched ? AnyShapeStyle(WaystoneTheme.amber) : AnyShapeStyle(rimGradient),
                    lineWidth: button.emphasis || pressed ? 1.1 : 0.85
                )
        }
    }
}

/// Nearly invisible edge strip with a whisper-subtle vertical indicator bar so
/// thumbs can locate the tap zone without obstructing artwork.
private struct EdgeZoneView: View {
    let zone: EdgeZone
    @ObservedObject var input: InputController
    let overlayOpacity: Double
    @State private var flash = false

    var body: some View {
        ZStack(alignment: zone.side == .leading ? .leading : .trailing) {
            LinearGradient(
                colors: [
                    Color.white.opacity(flash ? 0.16 : 0.01),
                    .clear,
                ],
                startPoint: zone.side == .leading ? .leading : .trailing,
                endPoint: zone.side == .leading ? .trailing : .leading)

            Capsule()
                .fill(Color.white.opacity(flash ? 0.65 : 0.20 * overlayOpacity))
                .frame(width: 3, height: 38)
                .padding(zone.side == .leading ? .leading : .trailing, 6)
        }
        .frame(width: zone.width)
        .contentShape(Rectangle())
        // Fire on touch-down; a SwiftUI tap on a near-transparent strip is less responsive.
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    guard !flash else { return }
                    flash = true
                    input.perform(zone.action, down: true)
                }
                .onEnded { _ in
                    input.perform(zone.action, down: false)
                    withAnimation(.easeOut(duration: 0.2)) { flash = false }
                }
        )
        .accessibilityElement()
        .accessibilityLabel("下一句")
        .accessibilityAddTraits(.isButton)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: zone.side == .leading ? .leading : .trailing)
        // A thumb finds the physical edge, not the safe area's.
        .ignoresSafeArea()
    }
}

/// Tactile frosted-glass virtual thumbstick that holds WASD-style keys in eight
/// directions with live cardinal indicators.
struct JoystickView: View {
    let layout: JoystickLayout
    @ObservedObject var input: InputController
    var overlayOpacity: Double = 0.76
    @State private var knob: CGSize = .zero
    @State private var active = false

    private let radius: CGFloat = 58
    private var allKeys: Set<KeyCode> { [layout.up, layout.left, layout.down, layout.right] }

    var body: some View {
        let activeKeys = keys(for: knob)
        ZStack {
            // Outer frosted base
            Circle()
                .fill(.ultraThinMaterial)
                .frame(width: radius * 2, height: radius * 2)
            Circle()
                .fill(Color(white: 0.04).opacity(active ? 0.66 : 0.50))
                .frame(width: radius * 2, height: radius * 2)
            Circle()
                .strokeBorder(
                    LinearGradient(
                        colors: [
                            Color.white.opacity(active ? 0.36 : 0.22),
                            Color.white.opacity(active ? 0.14 : 0.08),
                        ],
                        startPoint: .top,
                        endPoint: .bottom
                    ),
                    lineWidth: 1
                )
                .frame(width: radius * 2, height: radius * 2)

            // Inner deadzone guide ring
            Circle()
                .strokeBorder(Color.white.opacity(active ? 0.16 : 0.09), lineWidth: 0.75)
                .frame(width: radius * 0.84, height: radius * 0.84)

            // Cardinal WASD glyphs that illuminate when engaged
            cardinalLabel("W", engaged: activeKeys.contains(layout.up), offset: CGSize(width: 0, height: -(radius - 13)))
            cardinalLabel("S", engaged: activeKeys.contains(layout.down), offset: CGSize(width: 0, height: radius - 13))
            cardinalLabel("A", engaged: activeKeys.contains(layout.left), offset: CGSize(width: -(radius - 13), height: 0))
            cardinalLabel("D", engaged: activeKeys.contains(layout.right), offset: CGSize(width: radius - 13, height: 0))

            // Tactile concave-styled thumb nub
            ZStack {
                Circle()
                    .fill(
                        LinearGradient(
                            colors: [
                                Color.white.opacity(active ? 0.92 : 0.72),
                                Color.white.opacity(active ? 0.62 : 0.42),
                            ],
                            startPoint: .top,
                            endPoint: .bottom
                        )
                    )
                Circle()
                    .strokeBorder(Color.white.opacity(active ? 0.95 : 0.55), lineWidth: 1)
                Circle()
                    .fill(Color.black.opacity(active ? 0.18 : 0.25))
                    .frame(width: 18, height: 18)
            }
            .frame(width: 40, height: 40)
            .shadow(color: .black.opacity(0.45), radius: 6, y: 2)
            .offset(knob)
        }
        .opacity(active ? 0.98 : overlayOpacity)
        .contentShape(Circle().scale(1.35))
        .gesture(
            DragGesture(minimumDistance: 0)
                .onChanged { value in
                    if !active { active = true }
                    let vector = clamp(value.translation)
                    knob = vector
                    input.hold(keys(for: vector), among: allKeys)
                }
                .onEnded { _ in
                    withAnimation(.easeOut(duration: 0.14)) {
                        knob = .zero
                        active = false
                    }
                    input.hold([], among: allKeys)
                }
        )
        .animation(.easeOut(duration: 0.1), value: active)
        .accessibilityLabel("方向摇杆")
    }

    private func cardinalLabel(_ letter: String, engaged: Bool, offset: CGSize) -> some View {
        Text(letter)
            .font(.system(size: 9.5, weight: engaged ? .bold : .semibold, design: .monospaced))
            .foregroundStyle(engaged ? Color.white : Color.white.opacity(0.28))
            .shadow(color: engaged ? Color.white.opacity(0.65) : .clear, radius: 4)
            .offset(offset)
            .animation(.easeOut(duration: 0.08), value: engaged)
    }

    private func clamp(_ vector: CGSize) -> CGSize {
        let length = hypot(vector.width, vector.height)
        guard length > radius else { return vector }
        return CGSize(width: vector.width / length * radius, height: vector.height / length * radius)
    }

    /// Eight-way: a direction counts once it is past a third of the radius.
    private func keys(for vector: CGSize) -> Set<KeyCode> {
        let threshold = radius / 3
        var keys: Set<KeyCode> = []
        if vector.height < -threshold { keys.insert(layout.up) }
        if vector.height > threshold { keys.insert(layout.down) }
        if vector.width < -threshold { keys.insert(layout.left) }
        if vector.width > threshold { keys.insert(layout.right) }
        return keys
    }
}
