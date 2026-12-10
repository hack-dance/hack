import Foundation

public enum CliChannel: String, Codable, Sendable, Equatable {
    case stable
    case prerelease
}

public struct CliInstall: Codable, Sendable, Equatable {
    public let name: String
    public let channel: CliChannel
    public let path: String

    public init(name: String, channel: CliChannel, path: String) {
        self.name = name
        self.channel = channel
        self.path = path
    }
}

public struct DaemonServiceStatus: Decodable, Sendable, Equatable {
    public let manager: String?
    public let available: Bool?
    public let installed: Bool?
    public let enabled: Bool?
    public let active: Bool?
    public let summary: String?
    public let nextStep: String?

    enum CodingKeys: String, CodingKey {
        case manager, available, installed, enabled, active, summary
        case nextStep = "next_step"
    }
}

public struct DaemonStatusPayload: Decodable, Sendable, Equatable {
    public let status: String?
    public let running: Bool?
    public let apiOk: Bool?
    public let apiReachable: Bool?
    public let apiCompatible: Bool?
    public let version: String?
    public let cliVersion: String?
    public let stale: Bool?
    public let staleReason: String?
    public let issue: String?
    public let nextStep: String?
    public let socketPath: String?
    public let logPath: String?
    public let service: DaemonServiceStatus?

    enum CodingKeys: String, CodingKey {
        case status, running, version, stale, issue, service
        case apiOk = "api_ok"
        case apiReachable = "api_reachable"
        case apiCompatible = "api_compatible"
        case cliVersion = "cli_version"
        case staleReason = "stale_reason"
        case nextStep = "next_step"
        case socketPath = "socket_path"
        case logPath = "log_path"
    }

    public var isRunning: Bool {
        if let running { return running }
        return status == "running"
    }

    public var isUsable: Bool {
        guard isRunning else { return false }
        if apiOk == false || apiReachable == false { return false }
        if let apiCompatible { return apiCompatible }
        if let v = version, let cv = cliVersion, !v.isEmpty, !cv.isEmpty {
            return v == cv
        }
        return true
    }

    public var isVersionMismatch: Bool {
        guard isRunning else { return false }
        if apiCompatible == false { return true }
        if let v = version, let cv = cliVersion, !v.isEmpty, !cv.isEmpty, v != cv, apiCompatible == nil {
            return true
        }
        return false
    }
}

public struct DaemonApiStatus: Decodable, Sendable, Equatable {
    public let status: String?
    public let version: String?
}

public struct ProjectServiceSummary: Decodable, Sendable, Equatable {
    public let name: String?
    public let state: String?
    public let health: String?
    public let exitCode: Int?

    enum CodingKeys: String, CodingKey {
        case name, state, health
        case exitCode = "exit_code"
    }
}

public struct ProjectContainerSummary: Decodable, Sendable, Equatable {
    public let service: String?
    public let state: String?
    public let status: String?
}

public struct ProjectRuntimeService: Decodable, Sendable, Equatable {
    public let service: String?
    public let containers: [ProjectContainerSummary]?
}

public struct ProjectRuntimePayload: Decodable, Sendable, Equatable {
    public let services: [ProjectRuntimeService]?
}

public struct ProjectAutostartPayload: Decodable, Sendable, Equatable {
    public let enabled: Bool?
    public let state: String?
}

public struct ProjectRowPayload: Decodable, Sendable, Equatable {
    public let projectId: String?
    public let name: String?
    public let devHost: String?
    public let openUrl: String?
    public let repoRoot: String?
    public let status: String?
    public let runtimeStatus: String?
    public let state: String?
    public let stateReason: String?
    public let backend: String?
    public let services: [ProjectServiceSummary]?
    public let runtime: ProjectRuntimePayload?
    public let autostart: ProjectAutostartPayload?

    enum CodingKeys: String, CodingKey {
        case name, status, state, backend, services, runtime, autostart
        case projectId = "project_id"
        case devHost = "dev_host"
        case openUrl = "open_url"
        case repoRoot = "repo_root"
        case runtimeStatus = "runtime_status"
        case stateReason = "state_reason"
    }
}

public struct ProjectsPayload: Decodable, Sendable, Equatable {
    public let generatedAt: String?
    public let stateToken: String?
    public let runtimeOk: Bool?
    public let runtimeError: String?
    public let projects: [ProjectRowPayload]?

    enum CodingKeys: String, CodingKey {
        case projects
        case generatedAt = "generated_at"
        case stateToken = "state_token"
        case runtimeOk = "runtime_ok"
        case runtimeError = "runtime_error"
    }
}

public struct VersionEnvelopeData: Decodable, Sendable, Equatable {
    public let version: String?
    public let channel: String?
}

public struct VersionEnvelope: Decodable, Sendable, Equatable {
    public let ok: Bool?
    public let data: VersionEnvelopeData?
}
