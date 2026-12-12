import AppKit
import Foundation
import HackMenuBarCore
import Observation
import ServiceManagement

@MainActor
@Observable
final class AppController {
    private(set) var snapshot: MenuSnapshot
    private(set) var busyProjects: Set<String> = []
    private(set) var daemonBusy: Bool = false
    private(set) var isRefreshing: Bool = false
    private(set) var startAtLogin: Bool = false
    private(set) var startAtLoginAvailable: Bool = false
    private(set) var startAtLoginNote: String? = nil
    var errorBanner: String? = nil

    let appearanceOverride: AppearanceMode?
    let fixtureName: String?

    var onStatusItemChanged: ((StatusItemPresentation) -> Void)?
    var onClosePopover: (() -> Void)?

    private var watchTask: Task<Void, Never>?
    private var watchGeneration: UInt64 = 0
    private var snapshotRevision: UInt64 = 0
    private var inflightRefresh: Task<Bool, Never>?
    private var lastSocketPath: String?
    private var wakeContinuation: CheckedContinuation<Void, Never>?
    private var sleepTimerTask: Task<Void, Never>?

    init(appearanceOverride: AppearanceMode? = nil, fixtureName: String? = nil) {
        self.appearanceOverride = appearanceOverride
        self.fixtureName = fixtureName
        if let fixtureName, let fixed = StateReducer.fixture(fixtureName) {
            self.snapshot = fixed
        } else {
            self.snapshot = MenuSnapshot(
                daemon: .loading,
                cliPath: nil,
                cliVersion: nil,
                logPath: nil,
                runtimeOk: nil,
                runtimeError: nil,
                projects: [],
                stateToken: nil
            )
        }
        refreshLoginItemStatus()
    }

    func start() {
        onStatusItemChanged?(snapshot.statusItemPresentation)
        guard fixtureName == nil else { return }
        guard watchTask == nil else { return }
        startWatchTask()
    }

    func stop() {
        watchGeneration &+= 1
        watchTask?.cancel()
        watchTask = nil
        resumeSleep()
    }

    func refreshNow() {
        refreshLoginItemStatus()
        guard fixtureName == nil else { return }
        resumeSleep()
        Task { [weak self] in
            guard let self else { return }
            let previousSocket = self.lastSocketPath
            let previousCli = self.snapshot.cliPath
            _ = await self.fetchFullSnapshot(allowLongPoll: false)
            if self.watchTask != nil &&
                (self.lastSocketPath != previousSocket || self.snapshot.cliPath != previousCli)
            {
                self.restartWatchLoop()
            }
        }
    }

    // MARK: - Watch loop (R9 long-poll when daemon is running, 10s poll when off)

    private func startWatchTask() {
        watchGeneration &+= 1
        let generation = watchGeneration
        watchTask = Task { [weak self] in
            await self?.runWatchLoop(generation: generation)
        }
    }

    private func restartWatchLoop() {
        watchTask?.cancel()
        watchTask = nil
        resumeSleep()
        startWatchTask()
    }

    private func runWatchLoop(generation: UInt64) async {
        while !Task.isCancelled && generation == watchGeneration {
            let canLongPoll = await fetchFullSnapshot(allowLongPoll: false)
            if Task.isCancelled || generation != watchGeneration { break }

            if canLongPoll,
               let socketPath = lastSocketPath,
               let cliPath = snapshot.cliPath,
               let token = snapshot.stateToken
            {
                await runLongPollUntilError(
                    socketPath: socketPath,
                    cliPath: cliPath,
                    generation: generation,
                    initialToken: token
                )
            } else {
                await interruptibleSleep(seconds: 10.0)
            }
        }
    }

    private func runLongPollUntilError(
        socketPath: String,
        cliPath: String,
        generation: UInt64,
        initialToken: String
    ) async {
        var token = initialToken
        let clock = ContinuousClock()
        while !Task.isCancelled && generation == watchGeneration {
            let encoded = token.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? token
            let path = "/v1/projects?wait=\(encoded)&wait_timeout_ms=25000"
            let startedAt = clock.now
            let result: Result<ProjectsPayload, Error> = await Task.detached(priority: .utility) {
                let client = UnixHttpClient(socketPath: socketPath)
                return Result { try client.getJSON(ProjectsPayload.self, pathAndQuery: path, timeoutSeconds: 30.0) }
            }.value
            let elapsed = startedAt.duration(to: clock.now)

            if Task.isCancelled || generation != watchGeneration { break }
            // Reject responses belonging to a previously selected CLI or hackd socket.
            guard socketPath == lastSocketPath, cliPath == snapshot.cliPath else {
                return
            }

            switch result {
            case .success(let payload):
                let projects = StateReducer.projectRows(from: payload)
                let nextToken = payload.stateToken
                updateSnapshot(MenuSnapshot(
                    daemon: snapshot.daemon,
                    cliPath: cliPath,
                    cliVersion: snapshot.cliVersion,
                    logPath: snapshot.logPath,
                    runtimeOk: payload.runtimeOk,
                    runtimeError: payload.runtimeError,
                    projects: projects,
                    stateToken: nextToken,
                    notice: snapshot.notice
                ))
                if let nextToken, !nextToken.isEmpty {
                    let unchangedImmediate = (nextToken == token && elapsed < .seconds(1))
                    token = nextToken
                    if unchangedImmediate {
                        // hackd replies immediately when its wait cap (PROJECTS_WAIT_MAX_WAITERS) is full;
                        // back off to avoid spinning CPU on both client and daemon.
                        await interruptibleSleep(seconds: 3.0)
                    }
                } else {
                    // Older daemon without R9 state_token: modest 5s poll before rechecking.
                    await interruptibleSleep(seconds: 5.0)
                    return
                }
            case .failure:
                // Daemon stopped, restarted, or socket closed: drop back to full status check.
                await interruptibleSleep(seconds: 1.5)
                return
            }
        }
    }

    func fetchOnce() async {
        guard fixtureName == nil else { return }
        await fetchFullSnapshot(allowLongPoll: false)
    }

    @discardableResult
    private func fetchFullSnapshot(allowLongPoll: Bool) async -> Bool {
        if let existing = inflightRefresh {
            let canLongPoll = await existing.value
            return canLongPoll || allowLongPoll
        }
        isRefreshing = true
        let startedRevision = snapshotRevision
        let task = Task<Bool, Never> { @MainActor [weak self] in
            guard let self else { return false }
            defer {
                self.isRefreshing = false
                self.inflightRefresh = nil
            }
            return await self.performFullSnapshotFetch(startedRevision: startedRevision)
        }
        inflightRefresh = task
        let canLongPoll = await task.value
        return canLongPoll || allowLongPoll
    }

    private func performFullSnapshotFetch(startedRevision: UInt64) async -> Bool {
        let result = await Task.detached(priority: .userInitiated) { () -> (MenuSnapshot, String?, Bool) in
            let discovery = CliDiscovery.discover()
            guard let cli = discovery.selected else {
                return (
                    MenuSnapshot(
                        daemon: .cliMissing,
                        cliPath: nil,
                        cliVersion: nil,
                        logPath: nil,
                        runtimeOk: nil,
                        runtimeError: nil,
                        projects: [],
                        stateToken: nil
                    ),
                    nil,
                    false
                )
            }

            let runner = CliRunner(cliPath: cli.path)

            let daemonStatus: DaemonStatusPayload
            do {
                daemonStatus = try runner.daemonStatus(timeoutSeconds: 8.0)
            } catch {
                let fallbackVersion = try? runner.cliVersion(timeoutSeconds: 4.0)
                return (
                    MenuSnapshot(
                        daemon: .error(error.localizedDescription),
                        cliPath: cli.path,
                        cliVersion: fallbackVersion,
                        logPath: nil,
                        runtimeOk: nil,
                        runtimeError: nil,
                        projects: [],
                        stateToken: nil
                    ),
                    nil,
                    false
                )
            }

            let effectiveCliVersion = daemonStatus.cliVersion ?? (try? runner.cliVersion(timeoutSeconds: 4.0))

            if !daemonStatus.isRunning {
                return (
                    MenuSnapshot(
                        daemon: .off(stale: daemonStatus.stale == true),
                        cliPath: cli.path,
                        cliVersion: effectiveCliVersion,
                        logPath: daemonStatus.logPath,
                        runtimeOk: nil,
                        runtimeError: nil,
                        projects: [],
                        stateToken: nil
                    ),
                    daemonStatus.socketPath,
                    false
                )
            }

            if daemonStatus.isVersionMismatch {
                return (
                    MenuSnapshot(
                        daemon: .mismatch(
                            daemonVersion: daemonStatus.version ?? "unknown",
                            cliVersion: effectiveCliVersion ?? "unknown"
                        ),
                        cliPath: cli.path,
                        cliVersion: effectiveCliVersion,
                        logPath: daemonStatus.logPath,
                        runtimeOk: nil,
                        runtimeError: nil,
                        projects: [],
                        stateToken: nil
                    ),
                    daemonStatus.socketPath,
                    false
                )
            }

            guard let socketPath = daemonStatus.socketPath, !socketPath.isEmpty else {
                return (
                    MenuSnapshot(
                        daemon: .error("hackd socket path unavailable"),
                        cliPath: cli.path,
                        cliVersion: effectiveCliVersion,
                        logPath: daemonStatus.logPath,
                        runtimeOk: nil,
                        runtimeError: nil,
                        projects: [],
                        stateToken: nil
                    ),
                    nil,
                    false
                )
            }

            let client = UnixHttpClient(socketPath: socketPath)
            do {
                let payload = try client.getJSON(ProjectsPayload.self, pathAndQuery: "/v1/projects", timeoutSeconds: 4.0)
                let projects = StateReducer.projectRows(from: payload)
                let version = daemonStatus.version ?? effectiveCliVersion ?? ""
                return (
                    MenuSnapshot(
                        daemon: .running(version: version),
                        cliPath: cli.path,
                        cliVersion: effectiveCliVersion,
                        logPath: daemonStatus.logPath,
                        runtimeOk: payload.runtimeOk,
                        runtimeError: payload.runtimeError,
                        projects: projects,
                        stateToken: payload.stateToken
                    ),
                    socketPath,
                    payload.stateToken != nil
                )
            } catch {
                return (
                    MenuSnapshot(
                        daemon: .error(error.localizedDescription),
                        cliPath: cli.path,
                        cliVersion: effectiveCliVersion,
                        logPath: daemonStatus.logPath,
                        runtimeOk: nil,
                        runtimeError: nil,
                        projects: [],
                        stateToken: nil
                    ),
                    socketPath,
                    false
                )
            }
        }.value

        let sameTarget = (result.1 == lastSocketPath && result.0.cliPath == snapshot.cliPath)
        let longPollSuperceded = sameTarget && snapshotRevision != startedRevision && result.0.daemon == snapshot.daemon
        lastSocketPath = result.1
        if !longPollSuperceded {
            updateSnapshot(result.0)
        }
        return result.2
    }

    private func updateSnapshot(_ next: MenuSnapshot) {
        snapshotRevision &+= 1
        let oldPresentation = snapshot.statusItemPresentation
        snapshot = next
        let nextPresentation = next.statusItemPresentation
        if oldPresentation != nextPresentation {
            onStatusItemChanged?(nextPresentation)
        }
    }

    private func interruptibleSleep(seconds: TimeInterval) async {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            sleepTimerTask?.cancel()
            wakeContinuation = continuation
            sleepTimerTask = Task { [weak self] in
                do {
                    try await Task.sleep(for: .seconds(seconds))
                } catch {
                    return
                }
                await MainActor.run {
                    self?.resumeSleep()
                }
            }
        }
    }

    private func resumeSleep() {
        sleepTimerTask?.cancel()
        sleepTimerTask = nil
        if let continuation = wakeContinuation {
            wakeContinuation = nil
            continuation.resume()
        }
    }

    // MARK: - Actions

    func openDesktop() {
        errorBanner = nil
        guard let appURL = resolveDesktopAppURL() else {
            errorBanner = "Hack Desktop is not installed. Run `hack desktop` to install it."
            return
        }
        onClosePopover?()
        let config = NSWorkspace.OpenConfiguration()
        config.activates = true
        NSWorkspace.shared.openApplication(at: appURL, configuration: config) { [weak self] _, error in
            if let error {
                Task { @MainActor [weak self] in
                    self?.errorBanner = "Could not open Hack Desktop: \(error.localizedDescription)"
                }
            }
        }
    }

    func resolveDesktopAppURL() -> URL? {
        let fm = FileManager.default

        if let overridePath = ProcessInfo.processInfo.environment["HACK_DESKTOP_APP_PATH"],
           overridePath.hasPrefix("/"),
           overridePath.hasSuffix(".app"),
           fm.fileExists(atPath: overridePath)
        {
            return URL(fileURLWithPath: overridePath)
        }

        // When embedded inside `Hack Desktop.app/Contents/Library/LoginItems/HackMenuBar.app`,
        // walk up 4 path components to reach the host `Hack Desktop.app` bundle.
        let bundleURL = Bundle.main.bundleURL.standardizedFileURL
        if bundleURL.pathExtension == "app" {
            let parent = bundleURL
                .deletingLastPathComponent() // LoginItems
                .deletingLastPathComponent() // Library
                .deletingLastPathComponent() // Contents
                .deletingLastPathComponent() // Hack Desktop.app
            if parent.pathExtension == "app" && fm.fileExists(atPath: parent.path) {
                return parent
            }
        }

        let standardPaths = [
            (NSHomeDirectory() as NSString).appendingPathComponent("Applications/Hack Desktop.app"),
            "/Applications/Hack Desktop.app",
        ]
        for path in standardPaths where fm.fileExists(atPath: path) {
            return URL(fileURLWithPath: path)
        }

        if let workspaceURL = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "dance.hack.desktop") {
            return workspaceURL
        }
        return nil
    }

    func startProject(_ project: MenuProject) {
        guard let cliPath = snapshot.cliPath, let repoRoot = project.repoRoot else { return }
        guard !busyProjects.contains(project.id) else { return }
        errorBanner = nil
        busyProjects.insert(project.id)

        Task {
            let output: Result<CliRunOutput, Error> = await Task.detached(priority: .userInitiated) {
                let runner = CliRunner(cliPath: cliPath)
                return Result { try runner.startProject(repoRoot: repoRoot, backend: project.backend) }
            }.value

            busyProjects.remove(project.id)
            handleCliActionResult(output, label: "start \(project.name)")
            await fetchFullSnapshot(allowLongPoll: false)
        }
    }

    func stopProject(_ project: MenuProject) {
        guard let cliPath = snapshot.cliPath, let repoRoot = project.repoRoot else { return }
        guard !busyProjects.contains(project.id) else { return }
        errorBanner = nil
        busyProjects.insert(project.id)

        Task {
            let output: Result<CliRunOutput, Error> = await Task.detached(priority: .userInitiated) {
                let runner = CliRunner(cliPath: cliPath)
                return Result { try runner.stopProject(repoRoot: repoRoot, backend: project.backend) }
            }.value

            busyProjects.remove(project.id)
            handleCliActionResult(output, label: "stop \(project.name)")
            await fetchFullSnapshot(allowLongPoll: false)
        }
    }

    func openProjectURL(_ project: MenuProject) {
        guard let url = project.openURL else { return }
        guard let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https" else { return }
        onClosePopover?()
        NSWorkspace.shared.open(url)
    }

    func openProjectLogs(_ project: MenuProject) {
        guard let cliPath = snapshot.cliPath, let repoRoot = project.repoRoot else { return }
        errorBanner = nil
        do {
            let scriptURL = try writeTerminalLogsCommand(cliPath: cliPath, repoRoot: repoRoot)
            onClosePopover?()
            NSWorkspace.shared.open(scriptURL)
        } catch {
            errorBanner = "Could not open logs: \(error.localizedDescription)"
        }
    }

    func openDaemonLogs() {
        errorBanner = nil
        if let logPath = snapshot.logPath, FileManager.default.fileExists(atPath: logPath) {
            onClosePopover?()
            NSWorkspace.shared.open(URL(fileURLWithPath: logPath))
            return
        }
        errorBanner = "Daemon log file not found yet."
    }

    func startDaemon() {
        runDaemonAction(label: "start daemon") { runner in
            try runner.startDaemon()
        }
    }

    func stopDaemon() {
        runDaemonAction(label: "stop daemon") { runner in
            try runner.stopDaemon()
        }
    }

    func restartDaemon() {
        runDaemonAction(label: "restart daemon") { runner in
            try runner.restartDaemon()
        }
    }

    private func runDaemonAction(label: String, action: @escaping @Sendable (CliRunner) throws -> CliRunOutput) {
        guard let cliPath = snapshot.cliPath else { return }
        guard !daemonBusy else { return }
        errorBanner = nil
        daemonBusy = true

        Task {
            let output: Result<CliRunOutput, Error> = await Task.detached(priority: .userInitiated) {
                let runner = CliRunner(cliPath: cliPath)
                return Result { try action(runner) }
            }.value

            daemonBusy = false
            handleCliActionResult(output, label: label)
            await fetchFullSnapshot(allowLongPoll: false)
            resumeSleep()
        }
    }

    private func handleCliActionResult(_ result: Result<CliRunOutput, Error>, label: String) {
        switch result {
        case .success(let output):
            if output.timedOut {
                errorBanner = "Timed out trying to \(label)."
            } else if output.exitCode != 0 {
                let msg = output.stderrText.isEmpty ? "exit \(output.exitCode)" : output.stderrText
                errorBanner = "Could not \(label): \(String(msg.prefix(140)))"
            }
        case .failure(let error):
            errorBanner = "Could not \(label): \(error.localizedDescription)"
        }
    }

    // MARK: - Start at login (opt-in via SMAppService)

    func refreshLoginItemStatus() {
        if fixtureName != nil {
            startAtLoginAvailable = true
            startAtLogin = false
            startAtLoginNote = nil
            return
        }
        let isBundled = Bundle.main.bundleURL.pathExtension == "app"
        startAtLoginAvailable = isBundled
        guard isBundled else {
            startAtLogin = false
            startAtLoginNote = "Available in packaged app"
            return
        }

        let status = SMAppService.mainApp.status
        switch status {
        case .enabled:
            startAtLogin = true
            startAtLoginNote = nil
        case .requiresApproval:
            startAtLogin = true
            startAtLoginNote = "Approve in System Settings → Login Items"
        case .notRegistered, .notFound:
            startAtLogin = false
            startAtLoginNote = nil
        @unknown default:
            startAtLogin = false
            startAtLoginNote = nil
        }
    }

    func setStartAtLogin(_ enabled: Bool) {
        errorBanner = nil
        guard startAtLoginAvailable else {
            startAtLogin = false
            return
        }
        do {
            if enabled {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
        } catch {
            errorBanner = "Could not update Start at login: \(error.localizedDescription)"
        }
        refreshLoginItemStatus()
    }

    func quit() {
        stop()
        NSApp.terminate(nil)
    }

    // MARK: - Terminal handoff script

    private func writeTerminalLogsCommand(cliPath: String, repoRoot: String) throws -> URL {
        let fm = FileManager.default
        let cacheRoot = fm.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Caches/dance.hack.menubar", isDirectory: true)
        try fm.createDirectory(at: cacheRoot, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let scriptURL = cacheRoot.appendingPathComponent("logs-\(UUID().uuidString).command")
        let quotedCli = shellQuote(cliPath)
        let quotedRepo = shellQuote(repoRoot)
        let body = """
        #!/bin/sh
        rm -f "$0"
        exec \(quotedCli) logs --path \(quotedRepo)
        """
        try body.write(to: scriptURL, atomically: true, encoding: .utf8)
        try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)
        return scriptURL
    }

    private func shellQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }
}
