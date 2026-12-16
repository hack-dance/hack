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
            MenuPopoverHeader(
                snapshot: controller.snapshot,
                palette: palette,
                isRefreshing: controller.isRefreshing,
                refresh: { controller.refreshNow() }
            )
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

    // MARK: - Open Hack Desktop

    private var openDesktopRow: some View {
        PopoverActionRow(palette: palette, action: { controller.openDesktop() }) {
            HStack(spacing: 8) {
                Image(systemName: "macwindow")
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(palette.textSecondary)
                    .frame(width: 16)
                    .accessibilityHidden(true)
                Text("Open Hack Desktop")
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(palette.textPrimary)
                Spacer()
                Text("⌘O")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(palette.textTertiary)
                    .accessibilityHidden(true)
            }
        }
        .accessibilityLabel("Open Hack Desktop")
        .accessibilityHint("Opens the Hack Desktop window")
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
            return (controller.snapshot.runtimeError ?? "Check the Docker connection and refresh.", false)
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
                .accessibilityHidden(true)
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
                .help("Dismiss error")
                .accessibilityLabel("Dismiss error")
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
        let actions = controller.snapshot.daemonActions(
            isDaemonBusy: controller.daemonBusy,
            isRefreshing: controller.isRefreshing
        )
        switch controller.snapshot.daemon {
        case .loading:
            HStack(spacing: 8) {
                ProgressView()
                    .controlSize(.small)
                    .accessibilityHidden(true)
                Text("Connecting to hackd…")
                    .font(.system(size: 12))
                    .foregroundStyle(palette.textSecondary)
                Spacer()
            }
            .accessibilityElement(children: .combine)
            .padding(.horizontal, 14)
            .padding(.vertical, 16)

        case .cliMissing:
            emptyCard(
                title: "hack CLI not found",
                detail: "Install hack or select a CLI in Hack Desktop settings.",
                buttonTitle: nil,
                buttonEnabled: false,
                buttonAction: nil
            )

        case .off(let stale):
            let button: (String, Bool) = {
                if case .start(let title, let enabled) = actions.bodyAction {
                    return (title, enabled)
                }
                return ("Start daemon", false)
            }()
            emptyCard(
                title: stale ? "hackd stopped unexpectedly" : "hackd is off",
                detail: "Start the local daemon to view and control projects.",
                buttonTitle: button.0,
                buttonEnabled: button.1,
                buttonAction: button.1 ? { controller.startDaemon() } : nil
            )

        case .mismatch:
            let button: (String, Bool) = {
                if case .restart(let title, let enabled) = actions.bodyAction {
                    return (title, enabled)
                }
                return ("Restart daemon", false)
            }()
            emptyCard(
                title: "Daemon version mismatch",
                detail: "Restart hackd so it matches your installed hack CLI.",
                buttonTitle: button.0,
                buttonEnabled: button.1,
                buttonAction: button.1 ? { controller.restartDaemon() } : nil
            )

        case .error:
            let button: (String, Bool) = {
                if case .retry(let title, let enabled) = actions.bodyAction {
                    return (title, enabled)
                }
                return ("Retry", true)
            }()
            emptyCard(
                title: "Daemon unavailable",
                detail: "Could not read project state from hackd.",
                buttonTitle: button.0,
                buttonEnabled: button.1,
                buttonAction: button.1 ? { controller.refreshNow() } : nil
            )

        case .running:
            projectsListSection
        }
    }

    private func emptyCard(
        title: String,
        detail: String,
        buttonTitle: String?,
        buttonEnabled: Bool,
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
                        .background(
                            (buttonEnabled ? palette.textPrimary : palette.textTertiary),
                            in: RoundedRectangle(cornerRadius: 6)
                        )
                }
                .buttonStyle(.plain)
                .disabled(!buttonEnabled || buttonAction == nil)
                .accessibilityLabel(buttonTitle)
                .padding(.top, 2)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 14)
    }

    private var projectsListSection: some View {
        let sections = controller.snapshot.projectSections
        let visibleCount = sections.reduce(0) { count, section in
            if section.collapsible {
                return count + (showStopped ? section.projects.count : 1)
            }
            return count + section.projects.count
        }

        let listContent = VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(sections.enumerated()), id: \.element.kind) { index, section in
                if section.collapsible {
                    stoppedDisclosure(section.projects, title: section.title)
                        .padding(.top, index == 0 ? 0 : 2)
                } else {
                    sectionLabel(section.title)
                        .padding(.top, index == 0 ? 0 : 4)
                    ForEach(section.projects) { project in
                        projectRow(project)
                    }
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
                    buttonEnabled: false,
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
            .accessibilityAddTraits(.isHeader)
    }

    private func stoppedDisclosure(_ stopped: [MenuProject], title: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            PopoverActionRow(palette: palette, action: { showStopped.toggle() }) {
                HStack(spacing: 6) {
                    Image(systemName: showStopped ? "chevron.down" : "chevron.right")
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(palette.textTertiary)
                        .frame(width: 12)
                        .accessibilityHidden(true)
                    Text(title)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(palette.textSecondary)
                    Spacer()
                }
            }
            .accessibilityLabel("Stopped projects, \(stopped.count)")
            .accessibilityValue(showStopped ? "Expanded" : "Collapsed")
            .accessibilityHint(showStopped ? "Hides stopped projects" : "Shows stopped projects")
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
        let actions = controller.snapshot.projectActions(
            for: project,
            isProjectBusy: isBusy,
            isDaemonBusy: controller.daemonBusy
        )
        return ProjectRowView(
            project: project,
            actions: actions,
            palette: palette,
            onOpen: { controller.openProjectURL(project) },
            onLogs: { controller.openProjectLogs(project) },
            onStart: { controller.startProject(project) },
            onStop: { controller.stopProject(project) }
        )
    }

    // MARK: - Daemon footer

    private var daemonFooterRow: some View {
        let actions = controller.snapshot.daemonActions(
            isDaemonBusy: controller.daemonBusy,
            isRefreshing: controller.isRefreshing
        )
        return HStack(spacing: 8) {
            Circle()
                .fill(daemonDotColor)
                .frame(width: 7, height: 7)
                .accessibilityHidden(true)
            Text(daemonLabel)
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(palette.textSecondary)
                .lineLimit(1)
            Spacer()
            if actions.footerShowsProgress {
                ProgressView()
                    .controlSize(.mini)
                    .accessibilityLabel("Updating hackd")
            } else {
                if actions.footerShowLogs {
                    FooterTextButton(
                        title: "Logs",
                        accessibilityLabel: "Open hackd logs",
                        palette: palette
                    ) {
                        controller.openDaemonLogs()
                    }
                }
                if actions.footerShowStart {
                    FooterTextButton(
                        title: "Start",
                        accessibilityLabel: "Start hackd",
                        palette: palette
                    ) {
                        controller.startDaemon()
                    }
                }
                if actions.footerShowRestart {
                    FooterTextButton(
                        title: "Restart",
                        accessibilityLabel: "Restart hackd",
                        palette: palette
                    ) {
                        controller.restartDaemon()
                    }
                }
                if actions.footerShowStop {
                    FooterTextButton(
                        title: "Stop",
                        accessibilityLabel: "Stop hackd",
                        palette: palette
                    ) {
                        controller.stopDaemon()
                    }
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
                    "Start at login",
                    isOn: Binding(
                        get: { controller.startAtLogin },
                        set: { controller.setStartAtLogin($0) }
                    )
                )
                .labelsHidden()
                .toggleStyle(.switch)
                .controlSize(.mini)
                .disabled(!controller.startAtLoginAvailable)
                .accessibilityLabel("Start at login")
                .accessibilityHint(controller.startAtLoginNote ?? "Launches Hack Menu Bar when you sign in")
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
                        .accessibilityHidden(true)
                }
            }
            .accessibilityLabel("Quit Hack Menu Bar")
            .accessibilityHint("Closes the menu bar helper without stopping hackd or running projects")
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

struct MenuPopoverHeader: View {
    let snapshot: MenuSnapshot
    let palette: Palette
    let isRefreshing: Bool
    let refresh: () -> Void

    var body: some View {
        HStack(spacing: 9) {
            HackMarkView(size: 18, color: palette.textPrimary)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text("Hack")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(palette.textPrimary)
                        .fixedSize()
                        .accessibilityLabel(snapshot.statusItemPresentation.accessibilityLabel)
                    if let version = displayVersion {
                        Text(version)
                            .font(.system(size: 10, weight: .medium, design: .monospaced))
                            .foregroundStyle(palette.textTertiary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .padding(.horizontal, 6)
                            .padding(.vertical, 1)
                            .background(palette.subtleFill, in: RoundedRectangle(cornerRadius: 4))
                            .help(version)
                            .accessibilityLabel("Version \(version)")
                    }
                }
                Text(snapshot.headerSummary)
                    .font(.system(size: 11))
                    .foregroundStyle(headerSummaryColor)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityHidden(true) // The title already announces the full summary.
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            HoverIconButton(
                systemName: "arrow.clockwise",
                help: "Refresh status",
                accessibilityHint: "Checks hackd and project status now",
                palette: palette,
                disabled: isRefreshing,
                action: refresh
            )
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
    }

    private var headerSummaryColor: Color {
        switch snapshot.statusIcon {
        case .failure: return palette.statusFailed
        case .transitioning: return palette.statusWarning
        case .daemonOff, .unknown: return palette.textTertiary
        case .idle, .running: return palette.textSecondary
        }
    }

    private var displayVersion: String? {
        switch snapshot.daemon {
        case .running(let v) where !v.isEmpty:
            return "v\(v)"
        default:
            if let v = snapshot.cliVersion, !v.isEmpty {
                return "v\(v)"
            }
            return nil
        }
    }
}

private struct ProjectRowView: View {
    let project: MenuProject
    let actions: ProjectActions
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
                .accessibilityHidden(true)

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
            .help("\(project.name)\n\(project.subtitle)")
            .onTapGesture {
                if actions.canOpen {
                    onOpen()
                }
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel("\(project.name), \(project.state.accessibilityLabel), \(project.subtitle)")
            .accessibilityHint(actions.openHelp ?? "")
            .accessibilityAddTraits(actions.canOpen ? .isButton : [])
            .accessibilityAction {
                if actions.canOpen {
                    onOpen()
                }
            }

            Spacer(minLength: 6)

            switch actions.lifecycle {
            case .busy(let help):
                ProgressView()
                    .controlSize(.mini)
                    .help(help)
                    .accessibilityLabel(help)
                    .padding(.trailing, 4)
            case .stop(let enabled, let help):
                actionButtons {
                    HoverIconButton(
                        systemName: "stop.fill",
                        help: help,
                        palette: palette,
                        disabled: !enabled,
                        action: onStop
                    )
                }
            case .start(let enabled, let help):
                actionButtons {
                    HoverIconButton(
                        systemName: "play.fill",
                        help: help,
                        palette: palette,
                        disabled: !enabled,
                        action: onStart
                    )
                }
            case .unavailable(let help):
                actionButtons {
                    HoverIconButton(
                        systemName: "questionmark.circle",
                        help: help,
                        palette: palette,
                        disabled: true,
                        action: {}
                    )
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

    @ViewBuilder
    private func actionButtons<Trailing: View>(@ViewBuilder trailing: () -> Trailing) -> some View {
        HStack(spacing: 2) {
            if actions.canOpen, let openHelp = actions.openHelp {
                HoverIconButton(
                    systemName: "arrow.up.right",
                    help: openHelp,
                    palette: palette,
                    action: onOpen
                )
            }
            if actions.canViewLogs, let logsHelp = actions.logsHelp {
                HoverIconButton(
                    systemName: "doc.text",
                    help: logsHelp,
                    palette: palette,
                    action: onLogs
                )
            }
            trailing()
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
    var accessibilityHint: String? = nil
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
        .accessibilityLabel(help)
        .accessibilityHint(accessibilityHint ?? "")
        .onHover { isHovering = $0 }
    }
}

private struct FooterTextButton: View {
    let title: String
    var accessibilityLabel: String? = nil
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
        .accessibilityLabel(accessibilityLabel ?? title)
        .onHover { isHovering = $0 }
    }
}
