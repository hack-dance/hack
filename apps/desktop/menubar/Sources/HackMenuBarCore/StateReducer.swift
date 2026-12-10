import Foundation

public enum ProjectVisualState: String, Sendable, Equatable {
    case running
    case degraded
    case failed
    case starting
    case stopping
    case stopped
    case unknown
}

public struct MenuProject: Identifiable, Sendable, Equatable {
    public let id: String
    public let name: String
    public let subtitle: String
    public let state: ProjectVisualState
    public let repoRoot: String?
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
        self.openURL = openURL
        self.backend = backend
        self.alwaysOn = alwaysOn
        self.canAct = canAct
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
    case failure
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
        projects.filter { $0.state == .running || $0.state == .starting || $0.state == .stopping }
    }

    public var attentionProjects: [MenuProject] {
        projects.filter { $0.state == .failed || $0.state == .degraded }
    }

    public var stoppedProjects: [MenuProject] {
        projects.filter { $0.state == .stopped || $0.state == .unknown }
    }

    public var runningCount: Int {
        projects.filter { $0.state == .running || $0.state == .degraded }.count
    }

    public var failedCount: Int {
        projects.filter { $0.state == .failed }.count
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
            if failedCount > 0 || runtimeOk == false {
                return .failure
            }
            if runningCount > 0 {
                return .running(runningCount)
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
            if runtimeOk == false {
                return "Docker engine down"
            }
            if failedCount > 0 && runningCount > 0 {
                return "\(runningCount) running · \(failedCount) failed"
            }
            if failedCount > 0 {
                return "\(failedCount) failed"
            }
            if runningCount > 0 {
                return "\(runningCount) running"
            }
            return projects.isEmpty ? "No projects yet" : "Idle · \(projects.count) stopped"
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
            if states.allSatisfy({ $0 == "stopped" }) { return .stopped }
        }

        if row.backend != "native" && runtimeOk == false {
            return .unknown
        }

        switch (row.runtimeStatus ?? row.status)?.lowercased() {
        case "running": return .running
        case "stopped", "not_configured": return .stopped
        case "missing": return .failed
        default: return .unknown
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
                return reason
            }
        }

        if let host = row.devHost, !host.isEmpty {
            return host
        }
        if let openUrl = row.openUrl, let parsed = URL(string: openUrl), let host = parsed.host {
            return host
        }
        if state == .unknown {
            return "status unknown"
        }
        return row.backend ?? "project"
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
            let canAct = row.repoRoot != nil && repoExists && (payload.runtimeOk != false || row.backend == "native")
            return MenuProject(
                id: id,
                name: name,
                subtitle: subtitle,
                state: state,
                repoRoot: row.repoRoot,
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
        case .running, .starting, .stopping: return 0
        case .failed, .degraded: return 1
        case .stopped: return 2
        case .unknown: return 3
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
