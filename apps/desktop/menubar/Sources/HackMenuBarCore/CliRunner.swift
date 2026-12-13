import Darwin
import Foundation

public struct CliRunOutput: Sendable, Equatable {
    public let exitCode: Int32
    public let stdout: Data
    public let stderr: Data
    public let timedOut: Bool

    public init(exitCode: Int32, stdout: Data, stderr: Data, timedOut: Bool) {
        self.exitCode = exitCode
        self.stdout = stdout
        self.stderr = stderr
        self.timedOut = timedOut
    }

    public var stderrText: String {
        String(data: stderr, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }

    public var stdoutText: String {
        String(data: stdout, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }
}

public enum CliRunnerError: Error, LocalizedError, Sendable {
    case launchFailed(String)
    case timedOut
    case badJson(String)

    public var errorDescription: String? {
        switch self {
        case .launchFailed(let msg): return "Could not run hack CLI: \(msg)"
        case .timedOut: return "hack command timed out"
        case .badJson(let msg): return "Could not parse hack output: \(msg)"
        }
    }
}

/// Runs the selected `hack` CLI by absolute path in a bounded, allowlisted environment.
public struct CliRunner: Sendable {
    public let cliPath: String

    private static let allowedEnvKeys: [String] = [
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TERM",
        "HACK_HOME",
        "HACK_GLOBAL_CONFIG_PATH",
        "HACK_RUNTIME_BACKEND",
        "HACK_LAUNCHD_DISABLE",
        "HACK_SYSTEMD_DISABLE",
        "HACK_NATIVE_HOME",
        "HACK_NATIVE_BINARY",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
    ]

    private static let absolutePathEnvKeys: Set<String> = [
        "HOME",
        "HACK_HOME",
        "HACK_GLOBAL_CONFIG_PATH",
        "HACK_NATIVE_HOME",
        "HACK_NATIVE_BINARY",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ]

    public init(cliPath: String) {
        self.cliPath = cliPath
    }

    public func run(
        args: [String],
        extraEnv: [String: String] = [:],
        timeoutSeconds: TimeInterval = 15.0
    ) throws -> CliRunOutput {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: cliPath)
        process.arguments = args

        let parentEnv = ProcessInfo.processInfo.environment
        var env: [String: String] = [:]
        for key in Self.allowedEnvKeys {
            guard let raw = parentEnv[key], !raw.isEmpty else { continue }
            if raw.unicodeScalars.contains(where: { CharacterSet.controlCharacters.contains($0) }) {
                continue
            }
            if Self.absolutePathEnvKeys.contains(key), !raw.hasPrefix("/") {
                continue
            }
            if key == "HACK_RUNTIME_BACKEND", raw != "compose" && raw != "native" {
                continue
            }
            env[key] = raw
        }
        env["PATH"] = CliDiscovery.buildSafePath(for: cliPath, basePath: parentEnv["PATH"])
        env["HACK_NO_INTERACTIVE"] = "1"
        env["NO_COLOR"] = "1"
        for (k, v) in extraEnv {
            env[k] = v
        }
        process.environment = env

        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe

        let stdoutBox = LockedDataBox()
        let stderrBox = LockedDataBox()
        let group = DispatchGroup()

        do {
            try process.run()
        } catch {
            throw CliRunnerError.launchFailed(error.localizedDescription)
        }

        group.enter()
        DispatchQueue.global(qos: .utility).async {
            let data = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
            stdoutBox.set(data)
            group.leave()
        }

        group.enter()
        DispatchQueue.global(qos: .utility).async {
            let data = stderrPipe.fileHandleForReading.readDataToEndOfFile()
            stderrBox.set(data)
            group.leave()
        }

        let exited = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in
            exited.signal()
        }

        let waitResult = exited.wait(timeout: .now() + max(0.5, timeoutSeconds))
        var timedOut = false
        if waitResult == .timedOut {
            timedOut = true
            process.terminate()
            if exited.wait(timeout: .now() + 2.0) == .timedOut {
                kill(process.processIdentifier, SIGKILL)
                _ = exited.wait(timeout: .now() + 1.0)
            }
        }

        _ = group.wait(timeout: .now() + 2.0)

        return CliRunOutput(
            exitCode: process.terminationStatus,
            stdout: stdoutBox.get(),
            stderr: stderrBox.get(),
            timedOut: timedOut
        )
    }

    public func daemonStatus(timeoutSeconds: TimeInterval = 5.0) throws -> DaemonStatusPayload {
        let output = try run(
            args: ["daemon", "status", "--json", "--no-interactive"],
            extraEnv: ["HACK_DAEMON_AUTOSTART_DISABLE": "1"],
            timeoutSeconds: timeoutSeconds
        )
        if output.timedOut {
            throw CliRunnerError.timedOut
        }
        // `hack daemon status --json` exits 1 when the daemon is off while still emitting valid JSON.
        do {
            return try JSONDecoder().decode(DaemonStatusPayload.self, from: output.stdout)
        } catch {
            let detail = output.stderrText.isEmpty ? error.localizedDescription : output.stderrText
            throw CliRunnerError.badJson(detail)
        }
    }

    public func cliVersion(timeoutSeconds: TimeInterval = 5.0) throws -> String {
        let output = try run(
            args: ["version", "--json", "--no-interactive"],
            extraEnv: ["HACK_DAEMON_AUTOSTART_DISABLE": "1"],
            timeoutSeconds: timeoutSeconds
        )
        if output.timedOut {
            throw CliRunnerError.timedOut
        }
        if let envelope = try? JSONDecoder().decode(VersionEnvelope.self, from: output.stdout),
           let v = envelope.data?.version, !v.isEmpty
        {
            return v
        }
        throw CliRunnerError.badJson(output.stderrText)
    }

    public func startDaemon(timeoutSeconds: TimeInterval = 60.0) throws -> CliRunOutput {
        try run(
            args: ["daemon", "start", "--json", "--no-interactive"],
            extraEnv: ["HACK_MCP_COMMAND": cliPath],
            timeoutSeconds: timeoutSeconds
        )
    }

    public func stopDaemon(timeoutSeconds: TimeInterval = 30.0) throws -> CliRunOutput {
        try run(
            args: ["daemon", "stop", "--json", "--no-interactive"],
            extraEnv: ["HACK_DAEMON_AUTOSTART_DISABLE": "1"],
            timeoutSeconds: timeoutSeconds
        )
    }

    public func restartDaemon(timeoutSeconds: TimeInterval = 60.0) throws -> CliRunOutput {
        try run(
            args: ["daemon", "restart", "--json", "--no-interactive"],
            extraEnv: ["HACK_MCP_COMMAND": cliPath],
            timeoutSeconds: timeoutSeconds
        )
    }

    /// Normalizes a known project runtime backend (`compose` or `native`).
    /// Returns `nil` when unknown so the CLI preserves its own backend inference.
    public static func normalizedRuntimeBackend(_ backend: String?) -> String? {
        guard let normalized = backend?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased(),
            normalized == "compose" || normalized == "native"
        else {
            return nil
        }
        return normalized
    }

    /// Builds the extra environment passed to project start/stop CLI invocations.
    public static func projectActionEnvironment(backend: String?) -> [String: String] {
        var extra: [String: String] = ["HACK_ORIGIN": "app"]
        if let resolved = normalizedRuntimeBackend(backend) {
            extra["HACK_RUNTIME_BACKEND"] = resolved
        }
        return extra
    }

    /// Quotes an arbitrary string as a single POSIX `/bin/sh` word.
    public static func shellQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    /// Builds the self-cleaning `/bin/sh` `.command` script used to open project logs in Terminal.
    /// Carries `HACK_RUNTIME_BACKEND` when known (`compose` or `native`) and adds no override
    /// when unknown so `hack logs` preserves normal CLI backend inference.
    public static func terminalLogsCommandScript(
        cliPath: String,
        repoRoot: String,
        backend: String?
    ) -> String {
        var lines: [String] = [
            "#!/bin/sh",
            "rm -f \"$0\"",
        ]
        if let resolved = normalizedRuntimeBackend(backend) {
            lines.append("export HACK_RUNTIME_BACKEND=\(shellQuote(resolved))")
        }
        lines.append("exec \(shellQuote(cliPath)) logs --path \(shellQuote(repoRoot))")
        return lines.joined(separator: "\n") + "\n"
    }

    public func startProject(repoRoot: String, backend: String?, timeoutSeconds: TimeInterval = 300.0) throws -> CliRunOutput {
        return try run(
            args: ["up", "-d", "--json", "--no-interactive", "--path", repoRoot],
            extraEnv: Self.projectActionEnvironment(backend: backend),
            timeoutSeconds: timeoutSeconds
        )
    }

    public func stopProject(repoRoot: String, backend: String?, timeoutSeconds: TimeInterval = 180.0) throws -> CliRunOutput {
        return try run(
            args: ["down", "--json", "--no-interactive", "--path", repoRoot],
            extraEnv: Self.projectActionEnvironment(backend: backend),
            timeoutSeconds: timeoutSeconds
        )
    }
}

private final class LockedDataBox: @unchecked Sendable {
    private let lock = NSLock()
    private var data = Data()

    func set(_ newData: Data) {
        lock.lock()
        data = newData
        lock.unlock()
    }

    func get() -> Data {
        lock.lock()
        defer { lock.unlock() }
        return data
    }
}
