import ActivityKit
import ImpromptuIOSCore
import SwiftUI
import WidgetKit

/// Semantic palette derived from `LiveActivityPhase` and canonical Impromptu brand colors
/// (`#18181b` dark surface, `#fafaf9` warm foreground).
struct LiveActivityPalette {
    let accent: Color
    let badgeBackground: Color
    let symbolName: String
    let isActivePulse: Bool

    static let brandSurface = Color(red: 24.0 / 255.0, green: 24.0 / 255.0, blue: 27.0 / 255.0)
    static let brandTile = Color(red: 36.0 / 255.0, green: 36.0 / 255.0, blue: 41.0 / 255.0)
    static let brandForeground = Color(red: 250.0 / 255.0, green: 250.0 / 255.0, blue: 249.0 / 255.0)
    static let runningGreen = Color(red: 52.0 / 255.0, green: 211.0 / 255.0, blue: 153.0 / 255.0)
    static let needsYouAmber = Color(red: 251.0 / 255.0, green: 191.0 / 255.0, blue: 36.0 / 255.0)
    static let completedGreen = Color(red: 74.0 / 255.0, green: 222.0 / 255.0, blue: 128.0 / 255.0)
    static let neutralSlate = Color(red: 161.0 / 255.0, green: 161.0 / 255.0, blue: 170.0 / 255.0)

    static func forState(_ state: ImpromptuActivityAttributes.ContentState) -> LiveActivityPalette {
        if state.phase == .offline {
            return LiveActivityPalette(
                accent: neutralSlate,
                badgeBackground: neutralSlate.opacity(0.18),
                symbolName: "wifi.slash",
                isActivePulse: false
            )
        }
        if state.phase == .needsYou || state.needsYouCount > 0 {
            return LiveActivityPalette(
                accent: needsYouAmber,
                badgeBackground: needsYouAmber.opacity(0.20),
                symbolName: "exclamationmark.circle.fill",
                isActivePulse: true
            )
        }
        switch state.phase {
        case .running:
            return LiveActivityPalette(
                accent: runningGreen,
                badgeBackground: runningGreen.opacity(0.18),
                symbolName: "bolt.fill",
                isActivePulse: true
            )
        case .needsYou:
            return LiveActivityPalette(
                accent: needsYouAmber,
                badgeBackground: needsYouAmber.opacity(0.20),
                symbolName: "exclamationmark.circle.fill",
                isActivePulse: true
            )
        case .completed:
            return LiveActivityPalette(
                accent: completedGreen,
                badgeBackground: completedGreen.opacity(0.18),
                symbolName: "checkmark.circle.fill",
                isActivePulse: false
            )
        case .offline:
            return LiveActivityPalette(
                accent: neutralSlate,
                badgeBackground: neutralSlate.opacity(0.18),
                symbolName: "wifi.slash",
                isActivePulse: false
            )
        case .idle:
            return LiveActivityPalette(
                accent: neutralSlate,
                badgeBackground: neutralSlate.opacity(0.16),
                symbolName: "circle.fill",
                isActivePulse: false
            )
        }
    }
}

/// Vector renderer for Impromptu's canonical Concept B5 Prompt-Cursor `i` mark (`clients/web/src/logo.rs`,
/// `64x64` canvas: block-cursor tittle `28..36 x 12..20 rx=1.25` + stem `M24 24H36V52H28V30H24Z`).
struct ImpromptuCursorGlyph: View {
    let foreground: Color
    let cursorAccent: Color

    init(
        foreground: Color = LiveActivityPalette.brandForeground,
        cursorAccent: Color = LiveActivityPalette.brandForeground
    ) {
        self.foreground = foreground
        self.cursorAccent = cursorAccent
    }

    var body: some View {
        Canvas { context, size in
            let side = min(size.width, size.height)
            let originX = (size.width - side) * 0.5
            let originY = (size.height - side) * 0.5
            let unit = side / 64.0

            let dotRect = CGRect(
                x: originX + 28.0 * unit,
                y: originY + 12.0 * unit,
                width: 8.0 * unit,
                height: 8.0 * unit
            )
            let dotPath = Path(roundedRect: dotRect, cornerRadius: 1.25 * unit)
            context.fill(dotPath, with: .color(cursorAccent))

            var stem = Path()
            stem.move(to: CGPoint(x: originX + 24.0 * unit, y: originY + 24.0 * unit))
            stem.addLine(to: CGPoint(x: originX + 36.0 * unit, y: originY + 24.0 * unit))
            stem.addLine(to: CGPoint(x: originX + 36.0 * unit, y: originY + 52.0 * unit))
            stem.addLine(to: CGPoint(x: originX + 28.0 * unit, y: originY + 52.0 * unit))
            stem.addLine(to: CGPoint(x: originX + 28.0 * unit, y: originY + 30.0 * unit))
            stem.addLine(to: CGPoint(x: originX + 24.0 * unit, y: originY + 30.0 * unit))
            stem.closeSubpath()
            context.fill(stem, with: .color(foreground))
        }
        .accessibilityHidden(true)
    }
}

/// Compact live status dot with soft ambient halo when swarm agents are running or awaiting input.
private struct LiveStatusDot: View {
    let color: Color
    let showHalo: Bool
    var diameter: CGFloat = 7.0

    var body: some View {
        ZStack {
            if showHalo {
                Circle()
                    .fill(color.opacity(0.28))
                    .frame(width: diameter + 5.0, height: diameter + 5.0)
            }
            Circle()
                .fill(color)
                .frame(width: diameter, height: diameter)
        }
        .accessibilityHidden(true)
    }
}

/// Crisp capsule progress indicator shared by Expanded Island and Lock Screen presentations.
private struct SwarmProgressBar: View {
    let fraction: Double
    let tint: Color
    let isDimmed: Bool

    var body: some View {
        let clamped = min(1.0, max(0.0, fraction))
        let percent = Int((clamped * 100.0).rounded())
        HStack(spacing: 8) {
            ProgressView(value: clamped, total: 1.0)
                .progressViewStyle(.linear)
                .tint(isDimmed ? tint.opacity(0.65) : tint)
            Text("\(percent)%")
                .font(.caption2.weight(.semibold))
                .monospacedDigit()
                .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.72))
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Progress \(percent) percent")
    }
}

/// ActivityKit configuration driving Dynamic Island (Compact, Expanded, Minimal) and Lock Screen.
struct ImpromptuSwarmLiveActivity: Widget {
    var body: some WidgetConfiguration {
        ActivityConfiguration(for: ImpromptuActivityAttributes.self) { context in
            ImpromptuLockScreenBannerView(
                attributes: context.attributes,
                state: context.state,
                isStale: context.isStale
            )
            .widgetURL(context.state.validatedDeepLinkURL)
            .activityBackgroundTint(LiveActivityPalette.brandSurface.opacity(0.94))
            .activitySystemActionForegroundColor(LiveActivityPalette.brandForeground)
        } dynamicIsland: { context in
            let palette = LiveActivityPalette.forState(context.state)
            return DynamicIsland {
                DynamicIslandExpandedRegion(.leading) {
                    ExpandedLeadingView(attributes: context.attributes, palette: palette)
                }
                DynamicIslandExpandedRegion(.trailing) {
                    ExpandedTrailingView(state: context.state, palette: palette)
                }
                DynamicIslandExpandedRegion(.bottom) {
                    ExpandedBottomView(state: context.state, palette: palette)
                }
            } compactLeading: {
                CompactLeadingView(state: context.state, palette: palette)
            } compactTrailing: {
                CompactTrailingView(state: context.state, palette: palette)
            } minimal: {
                MinimalIslandView(state: context.state, palette: palette)
            }
            .widgetURL(context.state.validatedDeepLinkURL)
            .keylineTint(palette.accent)
        }
    }
}

// MARK: - Dynamic Island Compact & Minimal Views

private struct CompactLeadingView: View {
    let state: ImpromptuActivityAttributes.ContentState
    let palette: LiveActivityPalette

    var body: some View {
        HStack(spacing: 3) {
            ImpromptuCursorGlyph(
                foreground: LiveActivityPalette.brandForeground,
                cursorAccent: palette.accent
            )
            .frame(width: 18, height: 18)
            LiveStatusDot(color: palette.accent, showHalo: palette.isActivePulse, diameter: 6)
        }
        .padding(.leading, 2)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Impromptu, \(state.phase.statusCaption)")
    }
}

private struct CompactTrailingView: View {
    let state: ImpromptuActivityAttributes.ContentState
    let palette: LiveActivityPalette

    var body: some View {
        Group {
            if state.phase == .offline {
                Image(systemName: "wifi.slash")
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(palette.accent)
                    .accessibilityLabel("Offline")
            } else if state.needsYouCount > 0 {
                HStack(spacing: 2) {
                    Image(systemName: "exclamationmark.circle.fill")
                        .font(.caption2.weight(.bold))
                    Text(state.compactCountText)
                        .font(.caption.weight(.bold))
                        .monospacedDigit()
                        .contentTransition(.numericText())
                }
                .foregroundStyle(palette.accent)
                .accessibilityLabel(
                    state.needsYouCount == 1 ? "1 item needs you" : "\(state.needsYouCount) items need you"
                )
            } else if state.runningAgents > 0 || (state.phase == .running && state.activeTasks > 0) {
                HStack(spacing: 2) {
                    Image(systemName: "bolt.fill")
                        .font(.caption2.weight(.semibold))
                    Text(state.compactCountText)
                        .font(.caption.weight(.semibold))
                        .monospacedDigit()
                        .contentTransition(.numericText())
                }
                .foregroundStyle(palette.accent)
                .accessibilityLabel(runningCompactAccessibilityLabel)
            } else if state.phase == .completed {
                Image(systemName: "checkmark.circle.fill")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(palette.accent)
                    .accessibilityLabel("Completed")
            } else {
                Text("0")
                    .font(.caption.weight(.medium))
                    .monospacedDigit()
                    .foregroundStyle(palette.accent)
                    .accessibilityLabel("Standing by")
            }
        }
        .padding(.trailing, 2)
    }

    private var runningCompactAccessibilityLabel: String {
        if state.runningAgents > 0 {
            return state.runningAgents == 1 ? "1 agent running" : "\(state.runningAgents) agents running"
        }
        return state.activeTasks == 1 ? "1 active task" : "\(state.activeTasks) active tasks"
    }
}

private struct MinimalIslandView: View {
    let state: ImpromptuActivityAttributes.ContentState
    let palette: LiveActivityPalette

    var body: some View {
        ZStack {
            Circle()
                .strokeBorder(palette.accent.opacity(0.85), lineWidth: 1.75)
            if state.needsYouCount > 0 {
                Text(state.needsYouCount > 9 ? "!" : "\(state.needsYouCount)")
                    .font(.system(size: 11, weight: .bold, design: .rounded))
                    .monospacedDigit()
                    .foregroundStyle(palette.accent)
            } else if state.runningAgents > 0 && state.runningAgents <= 9 {
                Text("\(state.runningAgents)")
                    .font(.system(size: 11, weight: .semibold, design: .rounded))
                    .monospacedDigit()
                    .foregroundStyle(palette.accent)
            } else if state.phase == .completed {
                Image(systemName: "checkmark")
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(palette.accent)
            } else {
                ImpromptuCursorGlyph(
                    foreground: LiveActivityPalette.brandForeground,
                    cursorAccent: palette.accent
                )
                .frame(width: 14, height: 14)
            }
        }
        .frame(width: 22, height: 22)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(minimalAccessibilityLabel)
    }

    private var minimalAccessibilityLabel: String {
        if state.needsYouCount > 0 {
            return "Impromptu: \(state.needsYouCount) items need you"
        }
        if state.runningAgents > 0 {
            return "Impromptu: \(state.runningAgents) agents running"
        }
        return "Impromptu: \(state.phase.statusCaption)"
    }
}

// MARK: - Dynamic Island Expanded Views

private struct ExpandedLeadingView: View {
    let attributes: ImpromptuActivityAttributes
    let palette: LiveActivityPalette

    var body: some View {
        HStack(spacing: 6) {
            ZStack {
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(LiveActivityPalette.brandTile)
                ImpromptuCursorGlyph(
                    foreground: LiveActivityPalette.brandForeground,
                    cursorAccent: palette.accent
                )
                .frame(width: 18, height: 18)
            }
            .frame(width: 22, height: 22)

            Text(attributes.workspaceLabel)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(LiveActivityPalette.brandForeground)
                .lineLimit(1)

            if attributes.isDemo {
                Text("DEMO")
                    .font(.system(size: 9, weight: .bold, design: .rounded))
                    .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.75))
                    .padding(.horizontal, 5)
                    .padding(.vertical, 2)
                    .background(
                        Capsule(style: .continuous)
                            .fill(LiveActivityPalette.brandForeground.opacity(0.14))
                    )
            }
        }
    }
}

private struct ExpandedTrailingView: View {
    let state: ImpromptuActivityAttributes.ContentState
    let palette: LiveActivityPalette

    var body: some View {
        HStack(spacing: 5) {
            if state.needsYouCount > 0 {
                StatusPill(
                    icon: "exclamationmark.circle.fill",
                    text: "\(state.needsYouCount)",
                    foreground: LiveActivityPalette.needsYouAmber,
                    background: LiveActivityPalette.needsYouAmber.opacity(0.20)
                )
            }
            if state.runningAgents > 0 {
                StatusPill(
                    icon: "bolt.fill",
                    text: "\(state.runningAgents)",
                    foreground: LiveActivityPalette.runningGreen,
                    background: LiveActivityPalette.runningGreen.opacity(0.18)
                )
            }
            if state.needsYouCount == 0 && state.runningAgents == 0 {
                StatusPill(
                    icon: palette.symbolName,
                    text: state.phase.statusCaption,
                    foreground: palette.accent,
                    background: palette.badgeBackground
                )
            }
        }
    }
}

private struct ExpandedBottomView: View {
    let state: ImpromptuActivityAttributes.ContentState
    let palette: LiveActivityPalette

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(state.headline)
                .font(.subheadline.weight(.medium))
                .foregroundStyle(LiveActivityPalette.brandForeground)
                .lineLimit(1)
                .privacySensitive()

            if let activeForm = state.activeForm {
                Text(activeForm)
                    .font(.caption)
                    .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.68))
                    .lineLimit(1)
                    .privacySensitive()
            }

            if let fraction = state.progressFraction {
                SwarmProgressBar(fraction: fraction, tint: palette.accent, isDimmed: false)
            }

            HStack(spacing: 8) {
                Text(summarySubtitle(for: state))
                    .font(.caption2)
                    .monospacedDigit()
                    .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.58))
                    .lineLimit(1)

                Spacer(minLength: 4)

                DeepLinkActionChip(
                    label: state.primaryActionLabel,
                    url: state.validatedDeepLinkURL,
                    palette: palette
                )
            }
        }
        .padding(.top, 2)
    }
}

// MARK: - Lock Screen / StandBy / Notification Banner View

private struct ImpromptuLockScreenBannerView: View {
    @Environment(\.isLuminanceReduced) private var isLuminanceReduced

    let attributes: ImpromptuActivityAttributes
    let state: ImpromptuActivityAttributes.ContentState
    var isStale: Bool = false

    var body: some View {
        let palette = LiveActivityPalette.forState(state)
        let fgOpacity = isLuminanceReduced ? 0.82 : 1.0

        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                ZStack {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .fill(LiveActivityPalette.brandTile)
                        .overlay(
                            RoundedRectangle(cornerRadius: 6, style: .continuous)
                                .strokeBorder(LiveActivityPalette.brandForeground.opacity(0.14), lineWidth: 0.75)
                        )
                    ImpromptuCursorGlyph(
                        foreground: LiveActivityPalette.brandForeground.opacity(fgOpacity),
                        cursorAccent: palette.accent
                    )
                    .frame(width: 20, height: 20)
                }
                .frame(width: 24, height: 24)

                Text(attributes.workspaceLabel)
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(LiveActivityPalette.brandForeground.opacity(fgOpacity))
                    .lineLimit(1)

                if attributes.isDemo {
                    Text("DEMO")
                        .font(.system(size: 9, weight: .bold, design: .rounded))
                        .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.72))
                        .padding(.horizontal, 5)
                        .padding(.vertical, 2)
                        .background(
                            Capsule(style: .continuous)
                                .fill(LiveActivityPalette.brandForeground.opacity(0.12))
                        )
                }

                Spacer(minLength: 6)

                HStack(spacing: 5) {
                    LiveStatusDot(
                        color: palette.accent,
                        showHalo: palette.isActivePulse && !isLuminanceReduced,
                        diameter: 6
                    )
                    Text(lockScreenBadgeLabel)
                        .font(.caption.weight(.semibold))
                        .monospacedDigit()
                        .foregroundStyle(palette.accent)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 3)
                .background(
                    Capsule(style: .continuous)
                        .fill(isLuminanceReduced ? palette.accent.opacity(0.10) : palette.badgeBackground)
                )
            }

            VStack(alignment: .leading, spacing: 3) {
                Text(state.headline)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(LiveActivityPalette.brandForeground.opacity(fgOpacity))
                    .lineLimit(2)
                    .privacySensitive()

                if let activeForm = state.activeForm {
                    Text(activeForm)
                        .font(.caption)
                        .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.68))
                        .lineLimit(1)
                        .privacySensitive()
                }
            }

            if let fraction = state.progressFraction {
                SwarmProgressBar(
                    fraction: fraction,
                    tint: palette.accent,
                    isDimmed: isLuminanceReduced
                )
            }

            HStack(spacing: 8) {
                Text(summarySubtitle(for: state))
                    .font(.caption2)
                    .monospacedDigit()
                    .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.60))
                    .lineLimit(1)

                if isStale {
                    Text("· Stale")
                        .font(.caption2.weight(.medium))
                        .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.55))
                        .lineLimit(1)
                } else if !isLuminanceReduced {
                    Text("·")
                        .font(.caption2)
                        .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.40))
                    Text(state.updatedAtDate, style: .relative)
                        .font(.caption2)
                        .monospacedDigit()
                        .foregroundStyle(LiveActivityPalette.brandForeground.opacity(0.55))
                        .lineLimit(1)
                }

                Spacer(minLength: 6)

                DeepLinkActionChip(
                    label: state.primaryActionLabel,
                    url: state.validatedDeepLinkURL,
                    palette: palette,
                    isDimmed: isLuminanceReduced
                )
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 13)
    }

    private var lockScreenBadgeLabel: String {
        if state.phase == .offline {
            return state.phase.statusCaption
        }
        if state.needsYouCount > 0 {
            return "\(state.needsYouCount) Needs You"
        }
        if state.runningAgents > 0 {
            return state.runningAgents == 1 ? "1 running" : "\(state.runningAgents) running"
        }
        return state.phase.statusCaption
    }
}

// MARK: - Shared Subviews

private struct StatusPill: View {
    let icon: String
    let text: String
    let foreground: Color
    let background: Color

    var body: some View {
        HStack(spacing: 3) {
            Image(systemName: icon)
                .font(.caption2.weight(.semibold))
            Text(text)
                .font(.caption.weight(.semibold))
                .monospacedDigit()
                .contentTransition(.numericText())
        }
        .foregroundStyle(foreground)
        .padding(.horizontal, 7)
        .padding(.vertical, 3)
        .background(Capsule(style: .continuous).fill(background))
    }
}

private struct DeepLinkActionChip: View {
    let label: String
    let url: URL?
    let palette: LiveActivityPalette
    var isDimmed: Bool = false

    var body: some View {
        if let url {
            Link(destination: url) {
                chipBody
            }
        } else {
            chipBody
        }
    }

    private var chipBody: some View {
        HStack(spacing: 3) {
            Text(label)
                .font(.caption2.weight(.semibold))
                .lineLimit(1)
            Image(systemName: "arrow.up.right")
                .font(.system(size: 9, weight: .bold))
        }
        .foregroundStyle(palette.accent)
        .padding(.horizontal, 9)
        .padding(.vertical, 4)
        .background(
            Capsule(style: .continuous)
                .fill(isDimmed ? palette.accent.opacity(0.10) : palette.badgeBackground)
        )
    }
}

private func summarySubtitle(for state: ImpromptuActivityAttributes.ContentState) -> String {
    var parts: [String] = []
    if state.runningAgents > 0 {
        parts.append(state.runningAgents == 1 ? "1 agent" : "\(state.runningAgents) agents")
    }
    if state.activeTasks > 0 {
        parts.append(state.activeTasks == 1 ? "1 task" : "\(state.activeTasks) tasks")
    }
    if state.needsYouCount > 0 {
        parts.append("\(state.needsYouCount) waiting")
    }
    if parts.isEmpty {
        return state.phase.statusCaption
    }
    return parts.joined(separator: " · ")
}
