import Foundation

public enum ProjectVisualState: String, Sendable, Equatable {
    case running
    case degraded
    case failed
    case starting
    case stopping
    case stopped
    case unknown

    public var accessibilityLabel: String {
        switch self {
        case .running: return "running"
        case .degraded: return "degraded"
        case .failed: return "failed"
        case .starting: return "starting"
        case .stopping: return "stopping"
        case .stopped: return "stopped"
        case .unknown: return "status unknown"
        }
    }
}

public struct MenuProject: Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let subtitle: String
    public let state: ProjectVisualState
    public let repoRoot: String?
    public let repoExists: Bool
    public let openURL: URL?
    public let backend: String?
    public let alwaysOn: Bool
    public let canAct: Bool

    public init(
        id: String,
        name: String,
        subtitle: String,
        state: ProjectVisualState,
        repoRoot: String?,
        repoExists: Bool = true,
        openURL: URL?,
        backend: String?,
        alwaysOn: Bool,
        canAct: Bool
    ) {
        self.id = id
        self.name = name
        self.subtitle = subtitle
        self.state = state
        self.repoRoot = repoRoot
        self.repoExists = repoExists
        self.openURL = openURL
        self.backend = backend
        self.alwaysOn = alwaysOn
        self.canAct = canAct
    }

    public var openTargetLabel: String {
        if let host = openURL?.host, !host.isEmpty {
            return host
        }
        return name
    }
}

public enum DaemonVisualState: Sendable, Equatable {
    case loading
    case cliMissing
    case running(version: String)
    case off(stale: Bool)
    case mismatch(daemonVersion: String, cliVersion: String)
    case error(String)
}

public enum StatusIconState: Sendable, Equatable {
    case daemonOff
    case idle
    case running(Int)
    case transitioning
    case unknown
    case failure
}

public struct StatusItemPresentation: Sendable, Equatable {
    public let icon: StatusIconState
    public let toolTip: String
    public let accessibilityLabel: String

    public init(icon: StatusIconState, toolTip: String, accessibilityLabel: String) {
        self.icon = icon
        self.toolTip = toolTip
        self.accessibilityLabel = accessibilityLabel
    }
}

public enum MenuSectionKind: Sendable, Equatable, Hashable {
    case running
    case transitioning
    case attention
    case unknown
    case stopped
}

public struct MenuProjectSection: Sendable, Equatable {
    public let kind: MenuSectionKind
    public let title: String
    public let projects: [MenuProject]
    public let collapsible: Bool

    public init(kind: MenuSectionKind, title: String, projects: [MenuProject], collapsible: Bool) {
        self.kind = kind
        self.title = title
        self.projects = projects
        self.collapsible = collapsible
    }
}

public enum ProjectLifecycleAction: Sendable, Equatable {
    case busy(help: String)
    case stop(enabled: Bool, help: String)
    case start(enabled: Bool, help: String)
    case unavailable(help: String)
}

public struct ProjectActions: Sendable, Equatable {
    public let isBusy: Bool
    public let canOpen: Bool
    public let openHelp: String?
    public let canViewLogs: Bool
    public let logsHelp: String?
    public let lifecycle: ProjectLifecycleAction

    public init(
        isBusy: Bool,
        canOpen: Bool,
        openHelp: String?,
        canViewLogs: Bool,
        logsHelp: String?,
        lifecycle: ProjectLifecycleAction
    ) {
        self.isBusy = isBusy
        self.canOpen = canOpen
        self.openHelp = openHelp
        self.canViewLogs = canViewLogs
        self.logsHelp = logsHelp
        self.lifecycle = lifecycle
    }
}

public enum DaemonBodyAction: Sendable, Equatable {
    case none
    case start(title: String, enabled: Bool)
    case restart(title: String, enabled: Bool)
    case retry(title: String, enabled: Bool)
}

public struct DaemonActions: Sendable, Equatable {
    public let bodyAction: DaemonBodyAction
    public let footerShowLogs: Bool
    public let footerShowStart: Bool
    public let footerShowRestart: Bool
    public let footerShowStop: Bool
    public let footerShowsProgress: Bool

    public init(
        bodyAction: DaemonBodyAction,
        footerShowLogs: Bool,
        footerShowStart: Bool,
        footerShowRestart: Bool,
        footerShowStop: Bool,
        footerShowsProgress: Bool
    ) {
        self.bodyAction = bodyAction
        self.footerShowLogs = footerShowLogs
        self.footerShowStart = footerShowStart
        self.footerShowRestart = footerShowRestart
        self.footerShowStop = footerShowStop
        self.footerShowsProgress = footerShowsProgress
    }
}

public struct MenuSnapshot: Sendable, Equatable {
    public let daemon: DaemonVisualState
    public let cliPath: String?
    public let cliVersion: String?
    public let logPath: String?
    public let runtimeOk: Bool?
    public let runtimeError: String?
    public let projects: [MenuProject]
    public let stateToken: String?
    public let notice: String?

    public init(
        daemon: DaemonVisualState,
        cliPath: String?,
        cliVersion: String?,
        logPath: String?,
        runtimeOk: Bool?,
        runtimeError: String?,
        projects: [MenuProject],
        stateToken: String?,
        notice: String? = nil
    ) {
        self.daemon = daemon
        self.cliPath = cliPath
        self.cliVersion = cliVersion
        self.logPath = logPath
        self.runtimeOk = runtimeOk
        self.runtimeError = runtimeError
        self.projects = projects
        self.stateToken = stateToken
        self.notice = notice
    }

    public var runningProjects: [MenuProject] {
        projects.filter { $0.state == .running }
    }

    public var transitioningProjects: [MenuProject] {
        projects.filter { $0.state == .starting || $0.state == .stopping }
    }

    public var attentionProjects: [MenuProject] {
        projects.filter { $0.state == .failed || $0.state == .degraded }
    }

    public var unknownProjects: [MenuProject] {
        projects.filter { $0.state == .unknown }
    }

    public var stoppedProjects: [MenuProject] {
        projects.filter { $0.state == .stopped }
    }

    public var runningCount: Int {
        runningProjects.count
    }

    public var startingCount: Int {
        projects.filter { $0.state == .starting }.count
    }

    public var stoppingCount: Int {
        projects.filter { $0.state == .stopping }.count
    }

    public var failedCount: Int {
        projects.filter { $0.state == .failed }.count
    }

    public var degradedCount: Int {
        projects.filter { $0.state == .degraded }.count
    }

    public var unknownCount: Int {
        unknownProjects.count
    }

    public var stoppedCount: Int {
        stoppedProjects.count
    }

    public var isTrueIdle: Bool {
        guard case .running = daemon else { return false }
        guard runtimeOk != false else { return false }
        return runningCount == 0
            && startingCount == 0
            && stoppingCount == 0
            && failedCount == 0
            && degradedCount == 0
            && unknownCount == 0
    }

    public var projectSections: [MenuProjectSection] {
        var sections: [MenuProjectSection] = []
        let running = runningProjects
        if !running.isEmpty {
            sections.append(MenuProjectSection(kind: .running, title: "RUNNING", projects: running, collapsible: false))
        }
        let transitioning = transitioningProjects
        if !transitioning.isEmpty {
            let title: String
            if stoppingCount == 0 {
                title = "STARTING"
            } else if startingCount == 0 {
                title = "STOPPING"
            } else {
                title = "IN PROGRESS"
            }
            sections.append(MenuProjectSection(kind: .transitioning, title: title, projects: transitioning, collapsible: false))
        }
        let attention = attentionProjects
        if !attention.isEmpty {
            sections.append(MenuProjectSection(kind: .attention, title: "NEEDS ATTENTION", projects: attention, collapsible: false))
        }
        let unknown = unknownProjects
        if !unknown.isEmpty {
            sections.append(MenuProjectSection(kind: .unknown, title: "UNKNOWN", projects: unknown, collapsible: false))
        }
        let stopped = stoppedProjects
        if !stopped.isEmpty {
            let inlineStopped = running.isEmpty
                && transitioning.isEmpty
                && attention.isEmpty
                && unknown.isEmpty
                && stopped.count <= 5
            sections.append(
                MenuProjectSection(
                    kind: .stopped,
                    title: inlineStopped ? "STOPPED" : "Stopped (\(stopped.count))",
                    projects: stopped,
                    collapsible: !inlineStopped
                )
            )
        }
        return sections
    }

    public var statusIcon: StatusIconState {
        switch daemon {
        case .off, .cliMissing:
            return .daemonOff
        case .error, .mismatch:
            return .failure
        case .loading:
            return .idle
        case .running:
            if failedCount > 0 || degradedCount > 0 || runtimeOk == false {
                return .failure
            }
            if runningCount > 0 {
                return .running(runningCount)
            }
            if startingCount > 0 || stoppingCount > 0 {
                return .transitioning
            }
            if unknownCount > 0 {
                return .unknown
            }
            return .idle
        }
    }

    public var headerSummary: String {
        switch daemon {
        case .loading:
            return "Checking status…"
        case .cliMissing:
            return "hack CLI not found"
        case .off(let stale):
            return stale ? "hackd stopped unexpectedly" : "hackd off"
        case .mismatch:
            return "hackd version mismatch"
        case .error:
            return "Could not read status"
        case .running:
            var parts: [String] = []
            if runtimeOk == false { parts.append("Docker status unavailable") }
            if runningCount > 0 { parts.append("\(runningCount) running") }
            if startingCount > 0 { parts.append("\(startingCount) starting") }
            if stoppingCount > 0 { parts.append("\(stoppingCount) stopping") }
            if failedCount > 0 { parts.append("\(failedCount) failed") }
            if degradedCount > 0 { parts.append("\(degradedCount) degraded") }

            if unknownCount > 0 {
                parts.append("\(unknownCount) unknown")
            }

            if !parts.isEmpty {
                return parts.joined(separator: " · ")
            }

            return projects.isEmpty ? "No projects yet" : "Idle · \(stoppedCount) stopped"
        }
    }

    public var statusItemPresentation: StatusItemPresentation {
        let summary = headerSummary
        let accessibleSummary = summary.replacingOccurrences(of: " · ", with: ", ")
        return StatusItemPresentation(
            icon: statusIcon,
            toolTip: "Hack — \(summary)",
            accessibilityLabel: "Hack, \(accessibleSummary)"
        )
    }

    public func projectActions(
        for project: MenuProject,
        isProjectBusy: Bool,
        isDaemonBusy: Bool
    ) -> ProjectActions {
        let daemonIsRunning: Bool
        if case .running = daemon {
            daemonIsRunning = true
        } else {
            daemonIsRunning = false
        }

        let isBusy = isProjectBusy || project.state == .stopping
        let engineUnavailable = runtimeOk == false && CliRunner.normalizedRuntimeBackend(project.backend) != "native"
        let hasCheckout = project.repoRoot != nil && project.repoExists

        let disabledReason: String?
        if !daemonIsRunning {
            disabledReason = "hackd is not running"
        } else if isDaemonBusy {
            disabledReason = "Waiting for hackd"
        } else if !hasCheckout {
            disabledReason = "Checkout not found"
        } else if engineUnavailable {
            disabledReason = "Docker status unavailable"
        } else if !project.canAct {
            disabledReason = "Action unavailable"
        } else {
            disabledReason = nil
        }

        let canActNow = daemonIsRunning
            && !isBusy
            && !isDaemonBusy
            && hasCheckout
            && !engineUnavailable
            && project.canAct

        let canOpen = daemonIsRunning
            && !isBusy
            && (project.state == .running || project.state == .degraded)
            && project.openURL != nil
        let openHelp = canOpen ? "Open \(project.openTargetLabel)" : nil

        let canViewLogs = daemonIsRunning
            && !isBusy
            && hasCheckout
            && !engineUnavailable
            && project.state != .stopped
        let logsHelp = canViewLogs ? "View logs for \(project.name)" : nil

        let lifecycle: ProjectLifecycleAction
        if isBusy {
            let help = project.state == .stopping ? "Stopping \(project.name)" : "Working on \(project.name)…"
            lifecycle = .busy(help: help)
        } else {
            switch project.state {
            case .running, .degraded, .starting:
                lifecycle = .stop(
                    enabled: canActNow,
                    help: canActNow ? "Stop \(project.name)" : (disabledReason ?? "Stop unavailable")
                )
            case .stopped, .failed:
                lifecycle = .start(
                    enabled: canActNow,
                    help: canActNow ? "Start \(project.name)" : (disabledReason ?? "Start unavailable")
                )
            case .unknown:
                let help = engineUnavailable ? "Docker status unavailable" : "Status unknown — actions disabled"
                lifecycle = .unavailable(help: help)
            case .stopping:
                lifecycle = .busy(help: "Stopping \(project.name)")
            }
        }

        return ProjectActions(
            isBusy: isBusy,
            canOpen: canOpen,
            openHelp: openHelp,
            canViewLogs: canViewLogs,
            logsHelp: logsHelp,
            lifecycle: lifecycle
        )
    }

    public func daemonActions(isDaemonBusy: Bool, isRefreshing: Bool = false) -> DaemonActions {
        let hasCli = cliPath != nil
        let hasLogs = logPath != nil

        switch daemon {
        case .loading:
            return DaemonActions(
                bodyAction: .none,
                footerShowLogs: !isDaemonBusy && hasLogs,
                footerShowStart: false,
                footerShowRestart: false,
                footerShowStop: false,
                footerShowsProgress: isDaemonBusy
            )
        case .cliMissing:
            return DaemonActions(
                bodyAction: .none,
                footerShowLogs: false,
                footerShowStart: false,
                footerShowRestart: false,
                footerShowStop: false,
                footerShowsProgress: false
            )
        case .off:
            return DaemonActions(
                bodyAction: .start(
                    title: isDaemonBusy ? "Starting…" : "Start daemon",
                    enabled: !isDaemonBusy && hasCli
                ),
                footerShowLogs: !isDaemonBusy && hasLogs,
                footerShowStart: false,
                footerShowRestart: false,
                footerShowStop: false,
                footerShowsProgress: isDaemonBusy
            )
        case .mismatch:
            return DaemonActions(
                bodyAction: .restart(
                    title: isDaemonBusy ? "Restarting…" : "Restart daemon",
                    enabled: !isDaemonBusy && hasCli
                ),
                footerShowLogs: !isDaemonBusy && hasLogs,
                footerShowStart: false,
                footerShowRestart: false,
                footerShowStop: false,
                footerShowsProgress: isDaemonBusy
            )
        case .error:
            return DaemonActions(
                bodyAction: .retry(
                    title: isRefreshing ? "Retrying…" : "Retry",
                    enabled: !isRefreshing
                ),
                footerShowLogs: !isDaemonBusy && hasLogs,
                footerShowStart: false,
                footerShowRestart: false,
                footerShowStop: false,
                footerShowsProgress: isDaemonBusy
            )
        case .running:
            return DaemonActions(
                bodyAction: .none,
                footerShowLogs: !isDaemonBusy && hasLogs,
                footerShowStart: false,
                footerShowRestart: !isDaemonBusy && hasCli,
                footerShowStop: !isDaemonBusy && hasCli,
                footerShowsProgress: isDaemonBusy
            )
        }
    }
}

public enum StateReducer {
    public static func projectState(from row: ProjectRowPayload, runtimeOk: Bool?) -> ProjectVisualState {
        if let state = row.state?.lowercased() {
            switch state {
            case "running": return .running
            case "degraded": return .degraded
            case "failed": return .failed
            case "starting": return .starting
            case "stopping": return .stopping
            case "stopped": return .stopped
            case "unknown": return .unknown
            default: break
            }
        }

        // Fall back to service/container inspection or legacy status fields when `state` is absent.
        if let services = row.services, !services.isEmpty {
            let states = services.compactMap { $0.state?.lowercased() }
            if states.contains("failed") { return .failed }
            if states.contains("degraded") { return .degraded }
            if states.contains("starting") { return .starting }
            if states.contains("stopping") { return .stopping }
            if states.contains("running") { return .running }
            if !states.isEmpty && states.count == services.count && states.allSatisfy({ $0 == "stopped" }) {
                return .stopped
            }
        }

        if CliRunner.normalizedRuntimeBackend(row.backend) != "native" && runtimeOk == false {
            return .unknown
        }

        switch (row.runtimeStatus ?? row.status)?.lowercased() {
        case "running": return .running
        case "stopped", "not_configured": return .stopped
        case "missing": return .failed
        default: return .unknown
        }
    }

    private static func statusReason(_ reason: String) -> String {
        switch reason {
        case "observation-unavailable": return "Status unavailable"
        case "native-observer-required": return "Native status unavailable"
        case "native-runtime-degraded": return "Native runtime degraded"
        default: return reason
        }
    }

    public static func projectSubtitle(from row: ProjectRowPayload, state: ProjectVisualState) -> String {
        if state == .failed || state == .degraded {
            if let bad = row.services?.first(where: { s in
                let st = s.state?.lowercased()
                return st == "failed" || st == "degraded" || s.health?.lowercased() == "unhealthy"
            }), let name = bad.name {
                if let code = bad.exitCode, code != 0 {
                    return "\(name) exited (\(code))"
                }
                if bad.health?.lowercased() == "unhealthy" {
                    return "\(name) unhealthy"
                }
                return "\(name) down"
            }
            if let reason = row.stateReason, !reason.isEmpty {
                return statusReason(reason)
            }
        }

        let resolvedHost: String? = {
            if let host = row.devHost, !host.isEmpty {
                return host
            }
            if let openUrl = row.openUrl, let parsed = URL(string: openUrl), let host = parsed.host, !host.isEmpty {
                return host
            }
            return nil
        }()

        switch state {
        case .starting:
            return resolvedHost.map { "starting · \($0)" } ?? "starting…"
        case .stopping:
            return resolvedHost.map { "stopping · \($0)" } ?? "stopping…"
        case .unknown:
            if let reason = row.stateReason, !reason.isEmpty {
                return statusReason(reason)
            }
            return resolvedHost.map { "status unknown · \($0)" } ?? "status unknown"
        case .running, .degraded, .failed, .stopped:
            if let resolvedHost {
                return resolvedHost
            }
            return row.backend ?? "project"
        }
    }

    public static func resolveOpenURL(from row: ProjectRowPayload) -> URL? {
        if let raw = row.openUrl, let url = URL(string: raw),
           let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https"
        {
            return url
        }
        if let host = row.devHost, !host.isEmpty {
            if host.contains("://") {
                if let url = URL(string: host),
                   let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https"
                {
                    return url
                }
                return nil
            }
            return URL(string: "https://\(host)")
        }
        return nil
    }

    public static func projectRows(from payload: ProjectsPayload) -> [MenuProject] {
        let rows = payload.projects ?? []
        let mapped: [MenuProject] = rows.compactMap { row in
            guard let name = row.name, !name.isEmpty else { return nil }
            let state = projectState(from: row, runtimeOk: payload.runtimeOk)
            let subtitle = projectSubtitle(from: row, state: state)
            let id = row.projectId ?? row.repoRoot ?? name
            let repoExists = row.repoRoot.map { FileManager.default.fileExists(atPath: $0) } ?? false
            // Hide missing/archived checkouts that are stopped so the menu stays quiet.
            if (row.status == "missing" || !repoExists) && state == .stopped {
                return nil
            }
            let canAct = row.repoRoot != nil && repoExists && (payload.runtimeOk != false || CliRunner.normalizedRuntimeBackend(row.backend) == "native")
            return MenuProject(
                id: id,
                name: name,
                subtitle: subtitle,
                state: state,
                repoRoot: row.repoRoot,
                repoExists: repoExists,
                openURL: resolveOpenURL(from: row),
                backend: row.backend,
                alwaysOn: row.autostart?.enabled == true,
                canAct: canAct
            )
        }

        return mapped.sorted { lhs, rhs in
            let lRank = sortRank(lhs.state)
            let rRank = sortRank(rhs.state)
            if lRank != rRank { return lRank < rRank }
            return lhs.name.localizedCaseInsensitiveCompare(rhs.name) == .orderedAscending
        }
    }

    private static func sortRank(_ state: ProjectVisualState) -> Int {
        switch state {
        case .running: return 0
        case .starting: return 1
        case .stopping: return 2
        case .failed: return 3
        case .degraded: return 4
        case .unknown: return 5
        case .stopped: return 6
        }
    }

    public static func fixture(_ name: String) -> MenuSnapshot? {
        switch name {
        case "active":
            return MenuSnapshot(
                daemon: .running(version: "5.0.0"),
                cliPath: "/usr/local/bin/hack",
                cliVersion: "5.0.0",
                logPath: nil,
                runtimeOk: true,
                runtimeError: nil,
                projects: [
                    MenuProject(
                        id: "storefront",
                        name: "storefront",
                        subtitle: "storefront.hack",
                        state: .running,
                        repoRoot: "/tmp/storefront",
                        openURL: URL(string: "https://storefront.hack"),
                        backend: "compose",
                        alwaysOn: false,
                        canAct: true
                    ),
                    MenuProject(
                        id: "docs-site",
                        name: "docs-site",
                        subtitle: "docs-site.hack",
                        state: .running,
                        repoRoot: "/tmp/docs-site",
                        openURL: URL(string: "https://docs-site.hack"),
                        backend: "compose",
                        alwaysOn: true,
                        canAct: true
                    ),
                    MenuProject(
                        id: "billing-api",
                        name: "billing-api",
                        subtitle: "worker exited (1)",
                        state: .failed,
                        repoRoot: "/tmp/billing-api",
                        openURL: URL(string: "https://billing-api.hack"),
                        backend: "compose",
                        alwaysOn: false,
                        canAct: true
                    ),
                    MenuProject(
                        id: "notes",
                        name: "notes",
                        subtitle: "notes.hack",
                        state: .stopped,
                        repoRoot: "/tmp/notes",
                        openURL: URL(string: "https://notes.hack"),
                        backend: "compose",
                        alwaysOn: false,
                        canAct: true
                    ),
                ],
                stateToken: "fixture-active"
            )
        case "daemon-off":
            return MenuSnapshot(
                daemon: .off(stale: false),
                cliPath: "/usr/local/bin/hack",
                cliVersion: "5.0.0",
                logPath: nil,
                runtimeOk: nil,
                runtimeError: nil,
                projects: [],
                stateToken: nil
            )
        case "idle":
            return MenuSnapshot(
                daemon: .running(version: "5.0.0"),
                cliPath: "/usr/local/bin/hack",
                cliVersion: "5.0.0",
                logPath: nil,
                runtimeOk: true,
                runtimeError: nil,
                projects: [
                    MenuProject(
                        id: "notes",
                        name: "notes",
                        subtitle: "notes.hack",
                        state: .stopped,
                        repoRoot: "/tmp/notes",
                        openURL: URL(string: "https://notes.hack"),
                        backend: "compose",
                        alwaysOn: false,
                        canAct: true
                    ),
                ],
                stateToken: "fixture-idle"
            )
        default:
            return nil
        }
    }
}
