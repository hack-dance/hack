import HackMenuBarCore
import SwiftUI

struct MenuPopoverView: View {
    @Bindable var controller: AppController
    @Environment(\.colorScheme) private var systemScheme
    @State private var showStopped = false

    private var effectiveScheme: ColorScheme {
        controller.appearanceOverride?.colorScheme ?? systemScheme
    }

    private var palette: Palette {
        Palette.forScheme(effectiveScheme)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            headerSection
            hairline
            openDesktopRow
            if let banner = activeBanner {
                bannerRow(banner.message, isError: banner.isError)
            }
            hairline
            bodySection
            hairline
            daemonFooterRow
            hairline
            settingsAndQuitSection
        }
        .frame(width: 304)
        .background(palette.surface)
        .preferredColorScheme(controller.appearanceOverride?.colorScheme)
    }

    // MARK: - Header

    private var headerSection: some View {
        HStack(spacing: 9) {
            HackMarkView(size: 18, color: palette.textPrimary)
            VStack(alignment: .leading, spacing: 1) {
                Text("Hack")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(palette.textPrimary)
                Text(controller.snapshot.headerSummary)
                    .font(.system(size: 11))
                    .foregroundStyle(headerSummaryColor)
                    .lineLimit(1)
            }
            Spacer(minLength: 8)
            if let version = displayVersion {
                Text(version)
                    .font(.system(size: 10, weight: .medium, design: .monospaced))
                    .foregroundStyle(palette.textTertiary)
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(palette.subtleFill, in: RoundedRectangle(cornerRadius: 4))
            }
            HoverIconButton(
                systemName: "arrow.clockwise",
                help: "Refresh status",
                palette: palette,
                disabled: controller.isRefreshing
            ) {
                controller.refreshNow()
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }

    private var headerSummaryColor: Color {
        switch controller.snapshot.statusIcon {
        case .failure: return palette.statusFailed
        case .daemonOff: return palette.textTertiary
        case .idle, .running: return palette.textSecondary
        }
    }

    private var displayVersion: String? {
        switch controller.snapshot.daemon {
        case .running(let v) where !v.isEmpty:
            return "v\(v)"
        default:
            if let v = controller.snapshot.cliVersion, !v.isEmpty {
                return "v\(v)"
            }
            return nil
        }
    }

    // MARK: - Open Hack Desktop

    private var openDesktopRow: some View {
        PopoverActionRow(palette: palette, action: { controller.openDesktop() }) {
            HStack(spacing: 8) {
                Image(systemName: "macwindow")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(palette.textSecondary)
                    .frame(width: 16)
                Text("Open Hack Desktop")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                Spacer()
                Text("⌘O")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(palette.textTertiary)
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 5)
    }

    // MARK: - Banner

    private var activeBanner: (message: String, isError: Bool)? {
        if let err = controller.errorBanner, !err.isEmpty {
            return (err, true)
        }
        switch controller.snapshot.daemon {
        case .mismatch(let dv, let cv):
            return ("hackd v\(dv) does not match CLI v\(cv). Restart daemon to sync.", false)
        case .error(let msg):
            return (msg, true)
        case .running where controller.snapshot.runtimeOk == false:
            return (controller.snapshot.runtimeError ?? "Docker engine is not running.", false)
        default:
            return nil
        }
    }

    private func bannerRow(_ message: String, isError: Bool) -> some View {
        HStack(alignment: .top, spacing: 7) {
            Image(systemName: isError ? "exclamationmark.circle.fill" : "exclamationmark.triangle.fill")
                .font(.system(size: 11.5))
                .foregroundStyle(isError ? palette.statusFailed : palette.statusWarning)
                .padding(.top, 1)
            Text(message)
                .font(.system(size: 11))
                .foregroundStyle(palette.textPrimary)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 4)
            if controller.errorBanner != nil {
                Button {
                    controller.errorBanner = nil
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(palette.textTertiary)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(isError ? palette.errorFill : palette.noticeFill)
        .overlay(
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(isError ? palette.errorBorder : palette.noticeBorder, lineWidth: 1)
        )
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .padding(.horizontal, 10)
        .padding(.bottom, 8)
    }

    // MARK: - Body (Projects or Daemon Off)

    @ViewBuilder
    private var bodySection: some View {
        switch controller.snapshot.daemon {
        case .loading:
            HStack(spacing: 8) {
                ProgressView()
                    .controlSize(.small)
                Text("Connecting to hackd…")
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
                Spacer()
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 16)

        case .cliMissing:
            emptyCard(
                title: "hack CLI not found",
                detail: "Install hack or select a CLI in Hack Desktop settings.",
                buttonTitle: nil,
                buttonAction: nil
            )

        case .off(let stale):
            emptyCard(
                title: stale ? "hackd stopped unexpectedly" : "hackd is off",
                detail: "Start the local daemon to view and control projects.",
                buttonTitle: controller.daemonBusy ? "Starting…" : "Start daemon",
                buttonAction: controller.daemonBusy ? nil : { controller.startDaemon() }
            )

        case .mismatch:
            emptyCard(
                title: "Daemon version mismatch",
                detail: "Restart hackd so it matches your installed hack CLI.",
                buttonTitle: controller.daemonBusy ? "Restarting…" : "Restart daemon",
                buttonAction: controller.daemonBusy ? nil : { controller.restartDaemon() }
            )

        case .error:
            emptyCard(
                title: "Daemon unavailable",
                detail: "Could not read project state from hackd.",
                buttonTitle: "Retry",
                buttonAction: { controller.refreshNow() }
            )

        case .running:
            projectsListSection
        }
    }

    private func emptyCard(
        title: String,
        detail: String,
        buttonTitle: String?,
        buttonAction: (() -> Void)?
    ) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title)
                .font(.system(size: 12.5, weight: .medium))
                .foregroundStyle(palette.textPrimary)
            Text(detail)
                .font(.system(size: 11.5))
                .foregroundStyle(palette.textSecondary)
                .fixedSize(horizontal: false, vertical: true)
            if let buttonTitle {
                Button {
                    buttonAction?()
                } label: {
                    Text(buttonTitle)
                        .font(.system(size: 12, weight: .medium))
                        .foregroundStyle(palette.surface)
                        .padding(.horizontal, 11)
                        .padding(.vertical, 5)
                        .background(palette.textPrimary, in: RoundedRectangle(cornerRadius: 6))
                }
                .buttonStyle(.plain)
                .disabled(buttonAction == nil)
                .padding(.top, 2)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 14)
    }

    private var projectsListSection: some View {
        let running = controller.snapshot.runningProjects
        let attention = controller.snapshot.attentionProjects
        let stopped = controller.snapshot.stoppedProjects
        let inlineStopped = running.isEmpty && attention.isEmpty && stopped.count <= 5
        let visibleCount = running.count + attention.count + ((inlineStopped || showStopped) ? stopped.count : (stopped.isEmpty ? 0 : 1))

        let listContent = VStack(alignment: .leading, spacing: 2) {
            if !running.isEmpty {
                sectionLabel("RUNNING")
                ForEach(running) { project in
                    projectRow(project)
                }
            }

            if !attention.isEmpty {
                sectionLabel("NEEDS ATTENTION")
                    .padding(.top, running.isEmpty ? 0 : 4)
                ForEach(attention) { project in
                    projectRow(project)
                }
            }

            if !stopped.isEmpty {
                if inlineStopped {
                    sectionLabel("STOPPED")
                    ForEach(stopped) { project in
                        projectRow(project)
                    }
                } else {
                    stoppedDisclosure(stopped)
                }
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 6)

        return Group {
            if controller.snapshot.projects.isEmpty {
                emptyCard(
                    title: "No registered projects",
                    detail: "Run `hack init` inside a repository to register it.",
                    buttonTitle: nil,
                    buttonAction: nil
                )
            } else if visibleCount > 6 {
                ScrollView(.vertical) {
                    listContent
                }
                .frame(height: 280)
            } else {
                listContent
            }
        }
    }

    private func sectionLabel(_ title: String) -> some View {
        Text(title)
            .font(.system(size: 10, weight: .semibold))
            .tracking(0.6)
            .foregroundStyle(palette.textTertiary)
            .padding(.horizontal, 8)
            .padding(.top, 4)
            .padding(.bottom, 2)
    }

    private func stoppedDisclosure(_ stopped: [MenuProject]) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            PopoverActionRow(palette: palette, action: { showStopped.toggle() }) {
                HStack(spacing: 6) {
                    Image(systemName: showStopped ? "chevron.down" : "chevron.right")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(palette.textTertiary)
                        .frame(width: 12)
                    Text("Stopped (\(stopped.count))")
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(palette.textSecondary)
                    Spacer()
                }
            }
            .padding(.top, 2)

            if showStopped {
                ForEach(stopped) { project in
                    projectRow(project)
                }
            }
        }
    }

    private func projectRow(_ project: MenuProject) -> some View {
        let isBusy = controller.busyProjects.contains(project.id)
        return ProjectRowView(
            project: project,
            isBusy: isBusy,
            palette: palette,
            onOpen: { controller.openProjectURL(project) },
            onLogs: { controller.openProjectLogs(project) },
            onStart: { controller.startProject(project) },
            onStop: { controller.stopProject(project) }
        )
    }

    // MARK: - Daemon footer

    private var daemonFooterRow: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(daemonDotColor)
                .frame(width: 7, height: 7)
            Text(daemonLabel)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(palette.textSecondary)
                .lineLimit(1)
            Spacer()
            if controller.daemonBusy {
                ProgressView()
                    .controlSize(.mini)
            } else {
                if controller.snapshot.logPath != nil {
                    FooterTextButton(title: "Logs", palette: palette) {
                        controller.openDaemonLogs()
                    }
                }
                switch controller.snapshot.daemon {
                case .running:
                    FooterTextButton(title: "Restart", palette: palette) {
                        controller.restartDaemon()
                    }
                    FooterTextButton(title: "Stop", palette: palette) {
                        controller.stopDaemon()
                    }
                case .off:
                    FooterTextButton(title: "Start", palette: palette) {
                        controller.startDaemon()
                    }
                case .mismatch:
                    FooterTextButton(title: "Restart", palette: palette) {
                        controller.restartDaemon()
                    }
                default:
                    EmptyView()
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    private var daemonDotColor: Color {
        switch controller.snapshot.daemon {
        case .running: return palette.statusRunning
        case .mismatch: return palette.statusWarning
        case .error: return palette.statusFailed
        case .off, .cliMissing, .loading: return palette.statusStopped
        }
    }

    private var daemonLabel: String {
        switch controller.snapshot.daemon {
        case .running: return "hackd running"
        case .off: return "hackd stopped"
        case .mismatch: return "hackd mismatch"
        case .error: return "hackd error"
        case .cliMissing: return "hackd"
        case .loading: return "hackd"
        }
    }

    // MARK: - Settings & Quit

    private var settingsAndQuitSection: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 1) {
                    Text("Start at login")
                        .font(.system(size: 12))
                        .foregroundStyle(controller.startAtLoginAvailable ? palette.textPrimary : palette.textSecondary)
                    if let note = controller.startAtLoginNote {
                        Text(note)
                            .font(.system(size: 10))
                            .foregroundStyle(palette.textTertiary)
                    }
                }
                Spacer()
                Toggle(
                    "",
                    isOn: Binding(
                        get: { controller.startAtLogin },
                        set: { controller.setStartAtLogin($0) }
                    )
                )
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.mini)
                .disabled(!controller.startAtLoginAvailable)
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 6)

            PopoverActionRow(palette: palette, action: { controller.quit() }) {
                HStack {
                    Text("Quit Hack Menu Bar")
                        .font(.system(size: 12))
                        .foregroundStyle(palette.textSecondary)
                    Spacer()
                    Text("⌘Q")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(palette.textTertiary)
                }
            }
            .padding(.horizontal, 6)
            .padding(.bottom, 5)
        }
    }

    private var hairline: some View {
        Rectangle()
            .fill(palette.border)
            .frame(height: 1)
    }
}

// MARK: - Subcomponents

private struct ProjectRowView: View {
    let project: MenuProject
    let isBusy: Bool
    let palette: Palette
    let onOpen: () -> Void
    let onLogs: () -> Void
    let onStart: () -> Void
    let onStop: () -> Void

    @State private var isHovering = false

    private var dotColor: Color {
        switch project.state {
        case .running: return palette.statusRunning
        case .degraded, .starting, .stopping: return palette.statusWarning
        case .failed: return palette.statusFailed
        case .stopped, .unknown: return palette.statusStopped
        }
    }

    var body: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(dotColor)
                .frame(width: 7, height: 7)

            VStack(alignment: .leading, spacing: 1) {
                Text(project.name)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                    .lineLimit(1)
                Text(project.subtitle)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(project.state == .failed ? palette.statusFailed : palette.textSecondary)
                    .lineLimit(1)
            }
            .contentShape(Rectangle())
            .onTapGesture {
                if project.state == .running || project.state == .degraded {
                    onOpen()
                }
            }

            Spacer(minLength: 6)

            if isBusy || project.state == .stopping {
                ProgressView()
                    .controlSize(.mini)
                    .help(project.state == .stopping ? "Stopping \(project.name)" : "Working…")
                    .padding(.trailing, 4)
            } else {
                HStack(spacing: 2) {
                    if (project.state == .running || project.state == .degraded), project.openURL != nil {
                        HoverIconButton(
                            systemName: "arrow.up.right",
                            help: "Open \(project.subtitle)",
                            palette: palette,
                            action: onOpen
                        )
                    }
                    if project.repoRoot != nil && project.state != .stopped {
                        HoverIconButton(
                            systemName: "doc.text",
                            help: "View logs",
                            palette: palette,
                            action: onLogs
                        )
                    }
                    if project.state == .running || project.state == .degraded || project.state == .starting {
                        HoverIconButton(
                            systemName: "stop.fill",
                            help: "Stop \(project.name)",
                            palette: palette,
                            disabled: !project.canAct,
                            action: onStop
                        )
                    } else if project.state == .unknown {
                        HoverIconButton(
                            systemName: "play.fill",
                            help: "Status unknown",
                            palette: palette,
                            disabled: true,
                            action: {}
                        )
                    } else {
                        HoverIconButton(
                            systemName: "play.fill",
                            help: "Start \(project.name)",
                            palette: palette,
                            disabled: !project.canAct,
                            action: onStart
                        )
                    }
                }
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(
            RoundedRectangle(cornerRadius: 6)
                .fill(isHovering ? palette.hoverFill : .clear)
        )
        .onHover { hovering in
            isHovering = hovering
        }
    }
}

private struct PopoverActionRow<Content: View>: View {
    let palette: Palette
    let action: () -> Void
    @ViewBuilder let content: () -> Content
    @State private var isHovering = false

    var body: some View {
        Button(action: action) {
            content()
                .padding(.horizontal, 8)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: 6)
                        .fill(isHovering ? palette.hoverFill : .clear)
                )
        }
        .buttonStyle(.plain)
        .onHover { isHovering = $0 }
    }
}

private struct HoverIconButton: View {
    let systemName: String
    let help: String
    let palette: Palette
    var disabled: Bool = false
    let action: () -> Void
    @State private var isHovering = false

    var body: some View {
        Button(action: action) {
            Image(systemName: systemName)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(disabled ? palette.textTertiary : (isHovering ? palette.textPrimary : palette.textSecondary))
                .frame(width: 22, height: 22)
                .background(
                    RoundedRectangle(cornerRadius: 5)
                        .fill(isHovering && !disabled ? palette.subtleFill : .clear)
                )
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .help(help)
        .onHover { isHovering = $0 }
    }
}

private struct FooterTextButton: View {
    let title: String
    let palette: Palette
    let action: () -> Void
    @State private var isHovering = false

    var body: some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 11, weight: .medium))
                .foregroundStyle(isHovering ? palette.textPrimary : palette.textSecondary)
                .padding(.horizontal, 6)
                .padding(.vertical, 3)
                .background(
                    RoundedRectangle(cornerRadius: 4)
                        .fill(isHovering ? palette.hoverFill : .clear)
                )
        }
        .buttonStyle(.plain)
        .onHover { isHovering = $0 }
    }
}
