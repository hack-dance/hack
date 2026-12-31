import Darwin
import Foundation
import SwiftUI
import Testing
@testable import HackMenuBar
@testable import HackMenuBarCore

private func makePrivateTempDir(prefix: String) throws -> URL {
    let base = URL(fileURLWithPath: "/tmp", isDirectory: true)
    let dir = base.appendingPathComponent("\(prefix)-\(UUID().uuidString.prefix(8))", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
    return dir
}

private func makeExecutable(at url: URL, body: String = "#!/bin/sh\nexit 0\n") throws {
    try body.write(to: url, atomically: true, encoding: .utf8)
    try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
}

@Suite("StateReducer")
struct StateReducerTests {
    @Test("Status icon transitions cover daemon off, idle, N running, and failure")
    func statusIconStates() {
        let off = StateReducer.fixture("daemon-off")!
        #expect(off.statusIcon == .daemonOff)
        #expect(off.headerSummary == "hackd off")

        let idle = StateReducer.fixture("idle")!
        #expect(idle.statusIcon == .idle)
        #expect(idle.headerSummary == "Idle · 1 stopped")

        let active = StateReducer.fixture("active")!
        #expect(active.runningCount == 2)
        #expect(active.failedCount == 1)
        #expect(active.statusIcon == .failure)
        #expect(active.headerSummary == "2 running · 1 failed")

        let healthyRunning = MenuSnapshot(
            daemon: .running(version: "5.0.0"),
            cliPath: "/usr/local/bin/hack",
            cliVersion: "5.0.0",
            logPath: nil,
            runtimeOk: true,
            runtimeError: nil,
            projects: active.runningProjects,
            stateToken: "tok-1"
        )
        #expect(healthyRunning.statusIcon == .running(2))
        #expect(healthyRunning.headerSummary == "2 running")
    }

    @Test("Project rows decode, sort, format failure subtitles, and reject unsafe URL schemes")
    func projectDecodingAndSorting() throws {
        let dir = try makePrivateTempDir(prefix: "hack-mb-proj")
        defer { try? FileManager.default.removeItem(at: dir) }

        let json = """
        {
          "generated_at": "2026-01-01T00:00:00Z",
          "state_token": "tok-42",
          "runtime_ok": true,
          "projects": [
            {
              "project_id": "p-notes",
              "name": "notes",
              "dev_host": "notes.hack",
              "repo_root": "\(dir.path)",
              "state": "stopped"
            },
            {
              "project_id": "p-billing",
              "name": "billing-api",
              "dev_host": "billing-api.hack",
              "open_url": "javascript:alert(1)",
              "repo_root": "\(dir.path)",
              "state": "failed",
              "services": [
                { "name": "worker", "state": "failed", "exit_code": 1 }
              ]
            },
            {
              "project_id": "p-storefront",
              "name": "storefront",
              "dev_host": "storefront.hack",
              "open_url": "https://storefront.hack",
              "repo_root": "\(dir.path)",
              "state": "running"
            },
            {
              "project_id": "p-gone",
              "name": "archived-checkout",
              "repo_root": "\(dir.path)/does-not-exist",
              "status": "missing",
              "state": "stopped"
            }
          ]
        }
        """

        let payload = try JSONDecoder().decode(ProjectsPayload.self, from: Data(json.utf8))
        #expect(payload.stateToken == "tok-42")

        let rows = StateReducer.projectRows(from: payload)
        #expect(rows.map(\.name) == ["storefront", "billing-api", "notes"])
        #expect(rows[0].openURL?.absoluteString == "https://storefront.hack")
        #expect(rows[1].subtitle == "worker exited (1)")
        // javascript: open_url rejected; falls back safely to https://billing-api.hack
        #expect(rows[1].openURL?.absoluteString == "https://billing-api.hack")
    }

    private func makeProject(
        id: String,
        name: String? = nil,
        state: ProjectVisualState,
        subtitle: String? = nil,
        repoRoot: String? = "/tmp/repo",
        repoExists: Bool = true,
        openURL: URL? = URL(string: "https://example.hack"),
        backend: String? = "compose",
        canAct: Bool = true
    ) -> MenuProject {
        let projectName = name ?? id
        return MenuProject(
            id: id,
            name: projectName,
            subtitle: subtitle ?? "\(projectName).hack",
            state: state,
            repoRoot: repoRoot,
            repoExists: repoExists,
            openURL: openURL,
            backend: backend,
            alwaysOn: false,
            canAct: canAct
        )
    }

    private func makeSnapshot(
        daemon: DaemonVisualState = .running(version: "5.0.0"),
        cliPath: String? = "/usr/local/bin/hack",
        logPath: String? = "/tmp/hackd.log",
        runtimeOk: Bool? = true,
        projects: [MenuProject] = []
    ) -> MenuSnapshot {
        MenuSnapshot(
            daemon: daemon,
            cliPath: cliPath,
            cliVersion: "5.0.0",
            logPath: logPath,
            runtimeOk: runtimeOk,
            runtimeError: runtimeOk == false ? "Docker engine is not running." : nil,
            projects: projects,
            stateToken: "tok"
        )
    }

    @MainActor
    @Test("Long status summaries wrap at the proposed width", arguments: [304, 260])
    func menuHeaderWraps(width: Int) {
        let proposal = CGSize(width: CGFloat(width), height: .greatestFiniteMagnitude)
        func measure(_ states: [ProjectVisualState]) -> CGSize {
            let projects = states.map { makeProject(id: $0.rawValue, state: $0) }
            let header = MenuPopoverHeader(
                snapshot: makeSnapshot(daemon: .running(version: "5.0.0-next.38"), projects: projects),
                palette: .forScheme(.light),
                isRefreshing: false,
                refresh: {}
            )
            // Ask SwiftUI for layout without rasterizing on a headless runner.
            return NSHostingController(rootView: header).sizeThatFits(in: proposal)
        }

        let short = measure([.running])
        let mixed = measure([.running, .starting, .stopping, .failed, .degraded, .unknown])
        #expect(short.width == proposal.width)
        #expect(mixed.width == proposal.width)
        #expect(short.height > 0)
        #expect(mixed.height > short.height)
        #expect(mixed.height < proposal.height)
    }

    @Test("Status text and indicators stay legible in both themes", arguments: [ColorScheme.light, .dark])
    func menuContrast(scheme: ColorScheme) {
        let palette = Palette.forScheme(scheme)
        func luminance(_ color: Color) -> Double {
            let rgb = color.resolve(in: EnvironmentValues())
            return 0.2126 * Double(rgb.linearRed) + 0.7152 * Double(rgb.linearGreen) + 0.0722 * Double(rgb.linearBlue)
        }
        func contrast(_ foreground: Color, _ background: Color) -> Double {
            let first = luminance(foreground)
            let second = luminance(background)
            return (max(first, second) + 0.05) / (min(first, second) + 0.05)
        }

        for background in [palette.surface, palette.hoverFill] {
            for text in [palette.textSecondary, palette.textTertiary, palette.statusFailed] {
                #expect(contrast(text, background) >= 4.5)
            }
            for dot in [palette.statusStopped, palette.statusRunning, palette.statusWarning] {
                #expect(contrast(dot, background) >= 3)
            }
        }
        #expect(contrast(palette.textTertiary, palette.subtleFill) >= 4.5)
        #expect(contrast(palette.statusWarning, palette.surface) >= 4.5)
    }

    @Test("Preserves true idle for empty and stopped-only snapshots")
    func preservesTrueIdle() {
        let empty = makeSnapshot(projects: [])
        #expect(empty.isTrueIdle)
        #expect(empty.statusIcon == .idle)
        #expect(empty.headerSummary == "No projects yet")
        #expect(empty.statusItemPresentation.toolTip == "Hack — No projects yet")
        #expect(empty.statusItemPresentation.accessibilityLabel == "Hack, No projects yet")
        #expect(empty.projectSections.isEmpty)

        let threeStopped = makeSnapshot(projects: [
            makeProject(id: "a", state: .stopped),
            makeProject(id: "b", state: .stopped),
            makeProject(id: "c", state: .stopped),
        ])
        #expect(threeStopped.isTrueIdle)
        #expect(threeStopped.statusIcon == .idle)
        #expect(threeStopped.headerSummary == "Idle · 3 stopped")
        #expect(threeStopped.statusItemPresentation.toolTip == "Hack — Idle · 3 stopped")
        #expect(threeStopped.statusItemPresentation.accessibilityLabel == "Hack, Idle, 3 stopped")
        #expect(threeStopped.projectSections.count == 1)
        #expect(threeStopped.projectSections[0].kind == .stopped)
        #expect(threeStopped.projectSections[0].title == "STOPPED")
        #expect(threeStopped.projectSections[0].collapsible == false)

        let sixStopped = makeSnapshot(projects: (1...6).map { makeProject(id: "s\($0)", state: .stopped) })
        #expect(sixStopped.isTrueIdle)
        #expect(sixStopped.statusIcon == .idle)
        #expect(sixStopped.headerSummary == "Idle · 6 stopped")
        #expect(sixStopped.projectSections.count == 1)
        #expect(sixStopped.projectSections[0].title == "Stopped (6)")
        #expect(sixStopped.projectSections[0].collapsible == true)
    }

    @Test("Transitions and unknown never report as idle or stopped")
    func transitionsAndUnknownNeverReportIdle() {
        let startingOnly = makeSnapshot(projects: [
            makeProject(id: "api", state: .starting),
            makeProject(id: "notes", state: .stopped),
        ])
        #expect(!startingOnly.isTrueIdle)
        #expect(startingOnly.statusIcon == .transitioning)
        #expect(startingOnly.headerSummary == "1 starting")
        #expect(startingOnly.statusItemPresentation.accessibilityLabel == "Hack, 1 starting")
        #expect(startingOnly.runningProjects.isEmpty)
        #expect(startingOnly.transitioningProjects.map(\.id) == ["api"])
        #expect(startingOnly.stoppedProjects.map(\.id) == ["notes"])
        #expect(startingOnly.projectSections.map(\.title) == ["STARTING", "Stopped (1)"])
        #expect(startingOnly.projectSections[1].collapsible == true)

        let stoppingOnly = makeSnapshot(projects: [
            makeProject(id: "api", state: .stopping),
        ])
        #expect(!stoppingOnly.isTrueIdle)
        #expect(stoppingOnly.statusIcon == .transitioning)
        #expect(stoppingOnly.headerSummary == "1 stopping")
        #expect(stoppingOnly.projectSections.map(\.title) == ["STOPPING"])

        let bothTransitions = makeSnapshot(projects: [
            makeProject(id: "a", state: .starting),
            makeProject(id: "b", state: .stopping),
        ])
        #expect(!bothTransitions.isTrueIdle)
        #expect(bothTransitions.statusIcon == .transitioning)
        #expect(bothTransitions.headerSummary == "1 starting · 1 stopping")
        #expect(bothTransitions.projectSections.map(\.title) == ["IN PROGRESS"])

        let unknownWithStopped = makeSnapshot(projects: [
            makeProject(id: "mystery", state: .unknown),
            makeProject(id: "notes", state: .stopped),
        ])
        #expect(!unknownWithStopped.isTrueIdle)
        #expect(unknownWithStopped.statusIcon == .unknown)
        #expect(unknownWithStopped.headerSummary == "1 unknown")
        #expect(unknownWithStopped.statusItemPresentation.toolTip == "Hack — 1 unknown")
        #expect(unknownWithStopped.statusItemPresentation.accessibilityLabel == "Hack, 1 unknown")
        #expect(unknownWithStopped.unknownProjects.map(\.id) == ["mystery"])
        #expect(unknownWithStopped.stoppedProjects.map(\.id) == ["notes"])
        #expect(unknownWithStopped.projectSections.map(\.kind) == [.unknown, .stopped])
        #expect(unknownWithStopped.projectSections[0].title == "UNKNOWN")
        #expect(unknownWithStopped.projectSections[0].collapsible == false)
        #expect(unknownWithStopped.projectSections[1].title == "Stopped (1)")
        #expect(unknownWithStopped.projectSections[1].collapsible == true)
    }

    @Test("Degraded projects trigger attention state and mixed summaries align across all 7 states")
    func degradedAndMixedCases() {
        let degradedOnly = makeSnapshot(projects: [
            makeProject(id: "web", state: .degraded, subtitle: "worker unhealthy"),
            makeProject(id: "notes", state: .stopped),
        ])
        #expect(!degradedOnly.isTrueIdle)
        #expect(degradedOnly.runningCount == 0)
        #expect(degradedOnly.degradedCount == 1)
        #expect(degradedOnly.statusIcon == .failure)
        #expect(degradedOnly.headerSummary == "1 degraded")
        #expect(degradedOnly.statusItemPresentation.accessibilityLabel == "Hack, 1 degraded")
        #expect(degradedOnly.attentionProjects.map(\.id) == ["web"])

        let runningAndStarting = makeSnapshot(projects: [
            makeProject(id: "web", state: .running),
            makeProject(id: "api", state: .starting),
        ])
        #expect(runningAndStarting.statusIcon == .running(1))
        #expect(runningAndStarting.headerSummary == "1 running · 1 starting")
        #expect(runningAndStarting.statusItemPresentation.toolTip == "Hack — 1 running · 1 starting")

        let runningAndDegraded = makeSnapshot(projects: [
            makeProject(id: "web", state: .running),
            makeProject(id: "api", state: .degraded),
        ])
        #expect(runningAndDegraded.statusIcon == .failure)
        #expect(runningAndDegraded.headerSummary == "1 running · 1 degraded")

        let startingAndUnknown = makeSnapshot(projects: [
            makeProject(id: "api", state: .starting),
            makeProject(id: "mystery", state: .unknown),
        ])
        #expect(startingAndUnknown.statusIcon == .transitioning)
        #expect(startingAndUnknown.headerSummary == "1 starting · 1 unknown")

        let allSeven = makeSnapshot(projects: [
            makeProject(id: "r", state: .running),
            makeProject(id: "st", state: .starting),
            makeProject(id: "sp", state: .stopping),
            makeProject(id: "f", state: .failed),
            makeProject(id: "d", state: .degraded),
            makeProject(id: "u", state: .unknown),
            makeProject(id: "x", state: .stopped),
        ])
        #expect(allSeven.statusIcon == .failure)
        #expect(allSeven.headerSummary == "1 running · 1 starting · 1 stopping · 1 failed · 1 degraded · 1 unknown")
        #expect(allSeven.projectSections.map(\.kind) == [.running, .transitioning, .attention, .unknown, .stopped])
        let groupedCount = allSeven.projectSections.reduce(0) { $0 + $1.projects.count }
        #expect(groupedCount == allSeven.projects.count)
    }

    @Test("Unavailable observations explain the state without exposing daemon codes")
    func unavailableStatusReasons() throws {
        for (reason, state, subtitle) in [
            ("observation-unavailable", "unknown", "Status unavailable"),
            ("native-observer-required", "unknown", "Native status unavailable"),
            ("native-runtime-degraded", "degraded", "Native runtime degraded"),
        ] {
            let json = """
            {"runtime_ok":false,"projects":[{"name":"web","state":"\(state)","state_reason":"\(reason)"}]}
            """
            let payload = try JSONDecoder().decode(ProjectsPayload.self, from: Data(json.utf8))
            let project = try #require(StateReducer.projectRows(from: payload).first)
            #expect(project.subtitle == subtitle)
        }
    }

    @Test("Unavailable Docker status preserves native counts and unknown projects")
    func dockerStatusUnavailableWithNativeProject() {
        let empty = makeSnapshot(runtimeOk: false, projects: [])
        #expect(empty.headerSummary == "Docker status unavailable")
        let composeUnavailable = makeSnapshot(
            runtimeOk: false,
            projects: [makeProject(id: "web", state: .unknown, backend: "compose", canAct: false)]
        )
        #expect(composeUnavailable.statusIcon == .failure)
        #expect(composeUnavailable.headerSummary == "Docker status unavailable · 1 unknown")

        let nativeRunning = makeProject(id: "native-app", state: .running, backend: "native", canAct: true)
        let composeUnknown = makeProject(id: "web", state: .unknown, backend: "compose", canAct: false)
        let mixedUnavailable = makeSnapshot(runtimeOk: false, projects: [nativeRunning, composeUnknown])
        #expect(mixedUnavailable.statusIcon == .failure)
        #expect(mixedUnavailable.headerSummary == "Docker status unavailable · 1 running · 1 unknown")
        #expect(mixedUnavailable.statusItemPresentation.accessibilityLabel == "Hack, Docker status unavailable, 1 running, 1 unknown")

        let nativeActions = mixedUnavailable.projectActions(for: nativeRunning, isProjectBusy: false, isDaemonBusy: false)
        #expect(nativeActions.canOpen == true)
        #expect(nativeActions.canViewLogs == true)
        #expect(nativeActions.lifecycle == .stop(enabled: true, help: "Stop native-app"))

        let composeActions = mixedUnavailable.projectActions(for: composeUnknown, isProjectBusy: false, isDaemonBusy: false)
        #expect(composeActions.canOpen == false)
        #expect(composeActions.canViewLogs == false)
        #expect(composeActions.lifecycle == .unavailable(help: "Docker status unavailable"))
    }

    @Test("Daemon actions never duplicate Start or Restart when daemon is unavailable")
    func daemonActionsAvoidDuplicates() {
        let off = makeSnapshot(daemon: .off(stale: false))
        let offActions = off.daemonActions(isDaemonBusy: false)
        #expect(offActions.bodyAction == .start(title: "Start daemon", enabled: true))
        #expect(offActions.footerShowStart == false)
        #expect(offActions.footerShowRestart == false)
        #expect(offActions.footerShowStop == false)
        #expect(offActions.footerShowLogs == true)
        #expect(off.statusItemPresentation == StatusItemPresentation(
            icon: .daemonOff,
            toolTip: "Hack — hackd off",
            accessibilityLabel: "Hack, hackd off"
        ))

        let offStaleBusy = makeSnapshot(daemon: .off(stale: true))
        let offStaleActions = offStaleBusy.daemonActions(isDaemonBusy: true)
        #expect(offStaleActions.bodyAction == .start(title: "Starting…", enabled: false))
        #expect(offStaleActions.footerShowStart == false)
        #expect(offStaleActions.footerShowsProgress == true)
        #expect(offStaleBusy.headerSummary == "hackd stopped unexpectedly")

        let mismatch = makeSnapshot(daemon: .mismatch(daemonVersion: "4.9.0", cliVersion: "5.0.0"))
        let mismatchActions = mismatch.daemonActions(isDaemonBusy: false)
        #expect(mismatchActions.bodyAction == .restart(title: "Restart daemon", enabled: true))
        #expect(mismatchActions.footerShowRestart == false)
        #expect(mismatchActions.footerShowStart == false)
        #expect(mismatchActions.footerShowStop == false)
        #expect(mismatch.statusIcon == .failure)

        let errorSnap = makeSnapshot(daemon: .error("socket refused"))
        let errorActions = errorSnap.daemonActions(isDaemonBusy: false, isRefreshing: false)
        #expect(errorActions.bodyAction == .retry(title: "Retry", enabled: true))
        #expect(errorActions.footerShowStart == false)
        #expect(errorActions.footerShowRestart == false)
        #expect(errorActions.footerShowStop == false)

        let missingCli = makeSnapshot(daemon: .cliMissing, cliPath: nil, logPath: nil)
        let missingActions = missingCli.daemonActions(isDaemonBusy: false)
        #expect(missingActions.bodyAction == .none)
        #expect(missingActions.footerShowLogs == false)
        #expect(missingActions.footerShowStart == false)

        let loading = makeSnapshot(daemon: .loading)
        #expect(loading.statusIcon == .idle)
        #expect(loading.statusItemPresentation.toolTip == "Hack — Checking status…")
        let loadingActions = loading.daemonActions(isDaemonBusy: false)
        #expect(loadingActions.bodyAction == .none)
        #expect(loadingActions.footerShowStart == false)

        let running = makeSnapshot(daemon: .running(version: "5.0.0"))
        let runningActions = running.daemonActions(isDaemonBusy: false)
        #expect(runningActions.bodyAction == .none)
        #expect(runningActions.footerShowStart == false)
        #expect(runningActions.footerShowRestart == true)
        #expect(runningActions.footerShowStop == true)
        #expect(runningActions.footerShowLogs == true)
    }

    @Test("Project action enablement and open labels respect state, missing checkout, and busy flags")
    func projectActionEnablement() {
        let degraded = makeProject(
            id: "billing",
            state: .degraded,
            subtitle: "worker unhealthy",
            openURL: URL(string: "https://billing.hack")
        )
        let missingCheckout = makeProject(
            id: "gone",
            state: .failed,
            subtitle: "api exited (1)",
            repoRoot: "/tmp/nonexistent",
            repoExists: false,
            canAct: false
        )
        let starting = makeProject(id: "booting", state: .starting, subtitle: "starting · booting.hack")
        let stopping = makeProject(id: "halting", state: .stopping, subtitle: "stopping · halting.hack")
        let unknown = makeProject(id: "mystery", state: .unknown, subtitle: "status unknown")
        let stopped = makeProject(id: "notes", state: .stopped, subtitle: "notes.hack")

        let snap = makeSnapshot(projects: [degraded, missingCheckout, starting, stopping, unknown, stopped])

        // Degraded project opens its host URL (never its error subtitle), allows logs and Stop.
        let degradedActions = snap.projectActions(for: degraded, isProjectBusy: false, isDaemonBusy: false)
        #expect(degradedActions.canOpen == true)
        #expect(degradedActions.openHelp == "Open billing.hack")
        #expect(degradedActions.canViewLogs == true)
        #expect(degradedActions.logsHelp == "View logs for billing")
        #expect(degradedActions.lifecycle == .stop(enabled: true, help: "Stop billing"))

        // Missing checkout disables both Start and Logs.
        let missingActions = snap.projectActions(for: missingCheckout, isProjectBusy: false, isDaemonBusy: false)
        #expect(missingActions.canOpen == false)
        #expect(missingActions.canViewLogs == false)
        #expect(missingActions.lifecycle == .start(enabled: false, help: "Checkout not found"))

        // Starting allows Stop and Logs, does not allow Open yet.
        let startingActions = snap.projectActions(for: starting, isProjectBusy: false, isDaemonBusy: false)
        #expect(startingActions.canOpen == false)
        #expect(startingActions.canViewLogs == true)
        #expect(startingActions.lifecycle == .stop(enabled: true, help: "Stop booting"))

        // Stopping is busy and disables Open/Logs/Stop.
        let stoppingActions = snap.projectActions(for: stopping, isProjectBusy: false, isDaemonBusy: false)
        #expect(stoppingActions.isBusy == true)
        #expect(stoppingActions.canOpen == false)
        #expect(stoppingActions.canViewLogs == false)
        #expect(stoppingActions.lifecycle == .busy(help: "Stopping halting"))

        // Unknown disables lifecycle Start/Stop.
        let unknownActions = snap.projectActions(for: unknown, isProjectBusy: false, isDaemonBusy: false)
        #expect(unknownActions.canOpen == false)
        #expect(unknownActions.lifecycle == .unavailable(help: "Status unknown — actions disabled"))

        // Stopped allows Start when idle, hides Logs, disables Start while daemon is busy.
        let stoppedActions = snap.projectActions(for: stopped, isProjectBusy: false, isDaemonBusy: false)
        #expect(stoppedActions.canOpen == false)
        #expect(stoppedActions.canViewLogs == false)
        #expect(stoppedActions.lifecycle == .start(enabled: true, help: "Start notes"))

        let stoppedWhileDaemonBusy = snap.projectActions(for: stopped, isProjectBusy: false, isDaemonBusy: true)
        #expect(stoppedWhileDaemonBusy.lifecycle == .start(enabled: false, help: "Waiting for hackd"))

        let stoppedWhileProjectBusy = snap.projectActions(for: stopped, isProjectBusy: true, isDaemonBusy: false)
        #expect(stoppedWhileProjectBusy.isBusy == true)
        #expect(stoppedWhileProjectBusy.lifecycle == .busy(help: "Working on notes…"))
    }

    @Test("Services without state fall back to unknown instead of stopped and format transition subtitles")
    func servicesFallbackAndSubtitles() throws {
        let dir = try makePrivateTempDir(prefix: "hack-mb-sub")
        defer { try? FileManager.default.removeItem(at: dir) }

        let json = """
        {
          "runtime_ok": true,
          "projects": [
            {
              "project_id": "p-nil-svc",
              "name": "nil-svc",
              "dev_host": "nil-svc.hack",
              "repo_root": "\(dir.path)",
              "services": [
                { "name": "api" }
              ]
            },
            {
              "project_id": "p-start",
              "name": "booting",
              "dev_host": "booting.hack",
              "repo_root": "\(dir.path)",
              "state": "starting"
            },
            {
              "project_id": "p-stop",
              "name": "halting",
              "repo_root": "\(dir.path)",
              "state": "stopping"
            }
          ]
        }
        """
        let payload = try JSONDecoder().decode(ProjectsPayload.self, from: Data(json.utf8))
        let rows = StateReducer.projectRows(from: payload)
        #expect(rows.map(\.name) == ["booting", "halting", "nil-svc"])
        #expect(rows[0].state == .starting)
        #expect(rows[0].subtitle == "starting · booting.hack")
        #expect(rows[1].state == .stopping)
        #expect(rows[1].subtitle == "stopping…")
        #expect(rows[2].state == .unknown)
        #expect(rows[2].subtitle == "status unknown · nil-svc.hack")
    }
}

@Suite("CliDiscovery")
struct CliDiscoveryTests {
    @Test("Finder can reopen the saved custom launcher without adding its siblings to PATH")
    func savedCustomLauncher() throws {
        let home = try makePrivateTempDir(prefix: "hack-mb-choice")
        defer { try? FileManager.default.removeItem(at: home) }
        let fm = FileManager.default
        let bin = home.appendingPathComponent("custom preview/bin", isDirectory: true)
        try fm.createDirectory(at: bin, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let preview = bin.appendingPathComponent("hack-next")
        let sibling = bin.appendingPathComponent("hack")
        try makeExecutable(at: preview)
        try makeExecutable(at: sibling)
        let file = try #require(CliDiscovery.desktopSettingsPath(home: home.path))
        try fm.createDirectory(
            atPath: (file as NSString).deletingLastPathComponent,
            withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700]
        )
        let settings = try JSONEncoder().encode(["cli": preview.path])
        try #require(fm.createFile(atPath: file, contents: settings, attributes: [.posixPermissions: 0o600]))
        let result = CliDiscovery.discover(pathEnv: nil, home: home.path)
        #expect(result.selected?.path == preview.path)
        #expect(result.selected?.channel == .prerelease)
        #expect(!result.installs.contains { $0.path == sibling.path })

        let alias = home.appendingPathComponent("hack-next")
        try fm.createSymbolicLink(at: alias, withDestinationURL: preview)
        let viaPath = CliDiscovery.discover(pathEnv: home.path, home: home.path)
        #expect(viaPath.selected?.path == preview.path)

        try fm.setAttributes([.posixPermissions: 0o666], ofItemAtPath: file)
        #expect(CliDiscovery.readSavedCliPath(settingsFile: file) == nil)
        #expect(CliDiscovery.discover(pathEnv: nil, home: home.path).selected?.path != preview.path)
        try fm.setAttributes([.posixPermissions: 0o666], ofItemAtPath: preview.path)
        #expect(CliDiscovery.discover(pathEnv: nil, home: home.path, savedCliPath: preview.path).selected?.path != preview.path)
    }

    @Test("A saved launcher still has to pass the executable and trust checks")
    func invalidCustomLauncher() throws {
        let home = try makePrivateTempDir(prefix: "hack-mb-invalid")
        defer { try? FileManager.default.removeItem(at: home) }
        let file = home.appendingPathComponent("hack")
        try makeExecutable(at: file, body: "#!/usr/bin/env sh\nexit 0\n")
        let refused = CliDiscovery.discover(pathEnv: nil, home: home.path, savedCliPath: file.path)
        #expect(refused.rejected.contains(file.path))
        #expect(refused.selected?.path != file.path)
        let other = home.appendingPathComponent("other")
        try makeExecutable(at: other)
        #expect(CliDiscovery.discover(pathEnv: nil, home: home.path, savedCliPath: other.path).selected?.path != other.path)
    }

    @Test("Discovers hack and hack-next, preserves launcher symlinks, and enforces trust boundary")
    func discoveryAndTrust() throws {
        let dir = try makePrivateTempDir(prefix: "hack-mb-cli")
        defer { try? FileManager.default.removeItem(at: dir) }

        let binDir = dir.appendingPathComponent("bin", isDirectory: true)
        let cellarBinDir = dir.appendingPathComponent("Cellar/hack/5.0.0/bin", isDirectory: true)
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        try FileManager.default.createDirectory(at: cellarBinDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])

        let cellarHack = cellarBinDir.appendingPathComponent("hack")
        try makeExecutable(at: cellarHack, body: "#!/bin/sh -eu\nprintf '%s' \"$HACK_MCP_COMMAND\"\n")
        let hackLink = binDir.appendingPathComponent("hack")
        try FileManager.default.createSymbolicLink(atPath: hackLink.path, withDestinationPath: "../Cellar/hack/5.0.0/bin/hack")

        let nextBin = binDir.appendingPathComponent("hack-next")
        try makeExecutable(at: nextBin)

        // Default selection prefers stable `hack` and keeps the symlink launcher path (not Cellar target).
        let defaultResult = CliDiscovery.discover(
            pathEnv: binDir.path,
            home: dir.path,
            savedCliPath: nil
        )
        #expect(defaultResult.selected?.path == hackLink.path)

        // Daemon start passes the launcher symlink path as HACK_MCP_COMMAND so launchd survives upgrades.
        let runner = CliRunner(cliPath: defaultResult.selected!.path)
        let startOut = try runner.startDaemon(timeoutSeconds: 5.0)
        #expect(startOut.stdoutText == hackLink.path)

        // Saved CLI choice selects `hack-next` (matched by original or canonical path).
        let savedResult = CliDiscovery.discover(
            pathEnv: binDir.path,
            home: dir.path,
            savedCliPath: nextBin.path
        )
        #expect(savedResult.selected?.path == nextBin.path)

        // World-writable and group-writable files both fail real trust check.
        let worldWritable = binDir.appendingPathComponent("unsafe-world")
        try makeExecutable(at: worldWritable)
        try FileManager.default.setAttributes([.posixPermissions: 0o777], ofItemAtPath: worldWritable.path)
        #expect(CliDiscovery.isTrustedExecutable(at: worldWritable.path) == false)

        let groupWritable = binDir.appendingPathComponent("unsafe-group")
        try makeExecutable(at: groupWritable)
        try FileManager.default.setAttributes([.posixPermissions: 0o775], ofItemAtPath: groupWritable.path)
        #expect(CliDiscovery.isTrustedExecutable(at: groupWritable.path) == false)

        // #!/usr/bin/env scripts and arbitrary #! interpreter arguments are refused.
        let envScript = binDir.appendingPathComponent("unsafe-env")
        try makeExecutable(at: envScript, body: "#!/usr/bin/env sh\nexit 0\n")
        #expect(CliDiscovery.isTrustedExecutable(at: envScript.path) == false)

        let argScript = binDir.appendingPathComponent("unsafe-args")
        try makeExecutable(at: argScript, body: "#!/bin/sh /tmp/other.sh\nexit 0\n")
        #expect(CliDiscovery.isTrustedExecutable(at: argScript.path) == false)
    }
}

@Suite("UnixHttpClient")
struct UnixHttpClientTests {
    private func runOneShotUnixServer(socketPath: String, response: String) throws -> DispatchGroup {
        let serverFd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        #expect(serverFd >= 0)

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(socketPath.utf8)
        withUnsafeMutableBytes(of: &addr.sun_path) { buf in
            for (idx, b) in bytes.enumerated() { buf[idx] = b }
            buf[bytes.count] = 0
        }

        let bindRes = withUnsafePointer(to: &addr) { ptr in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(serverFd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bindRes == 0 else {
            Darwin.close(serverFd)
            throw UnixHttpError.unreachable("bind failed: \(errno)")
        }
        guard Darwin.listen(serverFd, 4) == 0 else {
            Darwin.close(serverFd)
            throw UnixHttpError.unreachable("listen failed: \(errno)")
        }

        let group = DispatchGroup()
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            defer {
                Darwin.close(serverFd)
                group.leave()
            }
            let clientFd = Darwin.accept(serverFd, nil, nil)
            guard clientFd >= 0 else { return }
            defer { Darwin.close(clientFd) }
            var reqBuf = [UInt8](repeating: 0, count: 2048)
            _ = Darwin.read(clientFd, &reqBuf, reqBuf.count)
            let respBytes = Array(response.utf8)
            _ = respBytes.withUnsafeBytes { raw in
                Darwin.write(clientFd, raw.baseAddress, respBytes.count)
            }
        }
        return group
    }

    @Test("Reads Content-Length JSON response over AF_UNIX")
    func contentLengthJson() throws {
        let dir = try makePrivateTempDir(prefix: "hmb-u")
        defer { try? FileManager.default.removeItem(at: dir) }
        let sock = dir.appendingPathComponent("hackd.sock").path

        let body = #"{"status":"ok","version":"5.0.0"}"#
        let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \(body.utf8.count)\r\nConnection: close\r\n\r\n\(body)"
        let done = try runOneShotUnixServer(socketPath: sock, response: resp)

        let client = UnixHttpClient(socketPath: sock)
        let status = try client.getJSON(DaemonApiStatus.self, pathAndQuery: "/v1/status", timeoutSeconds: 2.0)
        #expect(status.status == "ok")
        #expect(status.version == "5.0.0")
        _ = done.wait(timeout: .now() + 2.0)
    }

    @Test("Decodes Transfer-Encoding: chunked JSON response")
    func chunkedJson() throws {
        let dir = try makePrivateTempDir(prefix: "hmb-c")
        defer { try? FileManager.default.removeItem(at: dir) }
        let sock = dir.appendingPathComponent("hackd.sock").path

        let part1 = #"{"status":"#
        let part2 = #""ok","version":"5.0.0-next.35"}"#
        let chunked = "\(String(part1.utf8.count, radix: 16))\r\n\(part1)\r\n\(String(part2.utf8.count, radix: 16))\r\n\(part2)\r\n0\r\n\r\n"
        let resp = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\(chunked)"
        let done = try runOneShotUnixServer(socketPath: sock, response: resp)

        let client = UnixHttpClient(socketPath: sock)
        let status = try client.getJSON(DaemonApiStatus.self, pathAndQuery: "/v1/status", timeoutSeconds: 2.0)
        #expect(status.version == "5.0.0-next.35")
        _ = done.wait(timeout: .now() + 2.0)
    }

    @Test("Rejects overflowing chunk size without crashing")
    func rejectsOverflowingChunkSize() throws {
        let dir = try makePrivateTempDir(prefix: "hmb-ov")
        defer { try? FileManager.default.removeItem(at: dir) }
        let sock = dir.appendingPathComponent("hackd.sock").path

        let resp = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n7fffffffffffffff\r\nabc\r\n0\r\n\r\n"
        let done = try runOneShotUnixServer(socketPath: sock, response: resp)

        let client = UnixHttpClient(socketPath: sock)
        #expect(throws: UnixHttpError.self) {
            _ = try client.get(pathAndQuery: "/v1/status", timeoutSeconds: 2.0)
        }
        _ = done.wait(timeout: .now() + 2.0)
    }

    @Test("Rejects world-writable socket directory and malformed request paths")
    func rejectsUntrustedSocketAndBadPath() throws {
        let dir = try makePrivateTempDir(prefix: "hmb-w")
        defer { try? FileManager.default.removeItem(at: dir) }
        try FileManager.default.setAttributes([.posixPermissions: 0o777], ofItemAtPath: dir.path)

        let client = UnixHttpClient(socketPath: dir.appendingPathComponent("hackd.sock").path)
        #expect(throws: UnixHttpError.self) {
            _ = try client.get(pathAndQuery: "/v1/status", timeoutSeconds: 1.0)
        }
        #expect(throws: UnixHttpError.self) {
            _ = try client.get(pathAndQuery: "/v1/status\r\nX-Injected: 1", timeoutSeconds: 1.0)
        }
    }
}

@Suite("CliRunner", .serialized)
struct CliRunnerTests {
    @Test("Reads stopped daemon JSON even on exit code 1 and filters parent env")
    func daemonStatusAndAllowlistedEnv() throws {
        let dir = try makePrivateTempDir(prefix: "hack-mb-run")
        defer { try? FileManager.default.removeItem(at: dir) }
        let fakeCli = dir.appendingPathComponent("fake-hack")
        let script = """
        #!/bin/sh
        if [ "$1" = "daemon" ] && [ "$2" = "status" ]; then
          if [ -n "$UNEXPECTED_SECRET_TOKEN" ]; then
            echo "secret leaked" >&2
            exit 99
          fi
          echo '{"status":"stopped","running":false,"cli_version":"5.0.0"}'
          exit 1
        fi
        if [ "$1" = "version" ]; then
          echo '{"ok":true,"data":{"version":"5.0.0","channel":"stable"}}'
          exit 0
        fi
        exit 0
        """
        try makeExecutable(at: fakeCli, body: script)

        setenv("UNEXPECTED_SECRET_TOKEN", "should-not-pass", 1)
        defer { unsetenv("UNEXPECTED_SECRET_TOKEN") }

        let runner = CliRunner(cliPath: fakeCli.path)
        let status = try runner.daemonStatus(timeoutSeconds: 3.0)
        #expect(status.isRunning == false)
        #expect(status.cliVersion == "5.0.0")

        let version = try runner.cliVersion(timeoutSeconds: 3.0)
        #expect(version == "5.0.0")
    }

    @Test("Terminal logs script carries known backends, preserves inference for unknown, and quotes unsafe paths")
    func terminalLogsScriptAndQuoting() {
        #expect(CliRunner.normalizedRuntimeBackend("compose") == "compose")
        #expect(CliRunner.normalizedRuntimeBackend("native") == "native")
        #expect(CliRunner.normalizedRuntimeBackend(" Native \n") == "native")
        #expect(CliRunner.normalizedRuntimeBackend("COMPOSE") == "compose")
        #expect(CliRunner.normalizedRuntimeBackend(nil) == nil)
        #expect(CliRunner.normalizedRuntimeBackend("") == nil)
        #expect(CliRunner.normalizedRuntimeBackend("   ") == nil)
        #expect(CliRunner.normalizedRuntimeBackend("unknown") == nil)
        #expect(CliRunner.normalizedRuntimeBackend("native; rm -rf /") == nil)

        #expect(CliRunner.projectActionEnvironment(backend: "compose") == [
            "HACK_ORIGIN": "app",
            "HACK_RUNTIME_BACKEND": "compose",
        ])
        #expect(CliRunner.projectActionEnvironment(backend: "native") == [
            "HACK_ORIGIN": "app",
            "HACK_RUNTIME_BACKEND": "native",
        ])
        #expect(CliRunner.projectActionEnvironment(backend: nil) == ["HACK_ORIGIN": "app"])
        #expect(CliRunner.projectActionEnvironment(backend: "unknown") == ["HACK_ORIGIN": "app"])

        let composeScript = CliRunner.terminalLogsCommandScript(
            cliPath: "/usr/local/bin/hack",
            repoRoot: "/tmp/storefront",
            backend: "compose"
        )
        #expect(composeScript == [
            "#!/bin/sh",
            "rm -f \"$0\"",
            "export HACK_RUNTIME_BACKEND='compose'",
            "exec '/usr/local/bin/hack' logs --path '/tmp/storefront'",
            "",
        ].joined(separator: "\n"))

        let nativeScript = CliRunner.terminalLogsCommandScript(
            cliPath: "/usr/local/bin/hack",
            repoRoot: "/tmp/native-app",
            backend: " Native "
        )
        #expect(nativeScript == [
            "#!/bin/sh",
            "rm -f \"$0\"",
            "export HACK_RUNTIME_BACKEND='native'",
            "exec '/usr/local/bin/hack' logs --path '/tmp/native-app'",
            "",
        ].joined(separator: "\n"))

        let unknownBackends: [String?] = [nil, "", "   ", "unknown", "native; rm -rf /"]
        for unknownBackend in unknownBackends {
            let inferredScript = CliRunner.terminalLogsCommandScript(
                cliPath: "/usr/local/bin/hack",
                repoRoot: "/tmp/inferred-app",
                backend: unknownBackend
            )
            #expect(!inferredScript.contains("HACK_RUNTIME_BACKEND"))
            #expect(inferredScript == [
                "#!/bin/sh",
                "rm -f \"$0\"",
                "exec '/usr/local/bin/hack' logs --path '/tmp/inferred-app'",
                "",
            ].joined(separator: "\n"))
        }

        let trickyCli = #"/opt/Hack Tools/O'Brien's bin/hack"#
        let trickyRepo = #"/tmp/My Projects/O'Brien's $HOME $(echo pwn) `uname` "q" \b; rm -rf /"#
        let quotedScript = CliRunner.terminalLogsCommandScript(
            cliPath: trickyCli,
            repoRoot: trickyRepo,
            backend: "native"
        )
        #expect(quotedScript == [
            "#!/bin/sh",
            "rm -f \"$0\"",
            "export HACK_RUNTIME_BACKEND='native'",
            #"exec '/opt/Hack Tools/O'\''Brien'\''s bin/hack' logs --path '/tmp/My Projects/O'\''Brien'\''s $HOME $(echo pwn) `uname` "q" \b; rm -rf /'"#,
            "",
        ].joined(separator: "\n"))
    }

    @Test("Start, stop, and logs routing agree on known and unknown backends without launching Terminal")
    func startStopLogsBackendRoutingConsistency() throws {
        let dir = try makePrivateTempDir(prefix: "hack-mb-route")
        defer { try? FileManager.default.removeItem(at: dir) }

        let binDir = dir.appendingPathComponent("Hack Tools", isDirectory: true)
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        let fakeCli = binDir.appendingPathComponent("fake'hack")
        let fakeCliBody = """
        #!/bin/sh
        printf 'origin=%s\\n' "${HACK_ORIGIN-unset}"
        printf 'backend=%s\\n' "${HACK_RUNTIME_BACKEND-unset}"
        for arg in "$@"; do
          printf 'arg=%s\\n' "$arg"
        done
        """
        try makeExecutable(at: fakeCli, body: fakeCliBody)

        let trickyRepo = dir.path + #"/My Projects/O'Brien's $HOME $(echo pwn) `uname` "q" \b; echo injected"#

        func runLogsScript(backend: String?, inheritedBackend: String?) throws -> [String] {
            let scriptURL = dir.appendingPathComponent("logs-\(UUID().uuidString).command")
            let body = CliRunner.terminalLogsCommandScript(
                cliPath: fakeCli.path,
                repoRoot: trickyRepo,
                backend: backend
            )
            try body.write(to: scriptURL, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)

            let process = Process()
            process.executableURL = URL(fileURLWithPath: "/bin/sh")
            process.arguments = [scriptURL.path]
            var env = ProcessInfo.processInfo.environment
            env.removeValue(forKey: "HACK_ORIGIN")
            if let inheritedBackend {
                env["HACK_RUNTIME_BACKEND"] = inheritedBackend
            } else {
                env.removeValue(forKey: "HACK_RUNTIME_BACKEND")
            }
            process.environment = env

            let stdoutPipe = Pipe()
            let stderrPipe = Pipe()
            process.standardInput = FileHandle.nullDevice
            process.standardOutput = stdoutPipe
            process.standardError = stderrPipe

            try process.run()
            process.waitUntilExit()
            #expect(process.terminationStatus == 0)
            #expect(!FileManager.default.fileExists(atPath: scriptURL.path))

            let stderr = String(data: stderrPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            #expect(stderr.isEmpty)
            let stdout = String(data: stdoutPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            return stdout.trimmingCharacters(in: .whitespacesAndNewlines).components(separatedBy: "\n")
        }

        // Known backends override any opposite inherited HACK_RUNTIME_BACKEND and preserve exact paths.
        #expect(try runLogsScript(backend: "compose", inheritedBackend: "native") == [
            "origin=unset",
            "backend=compose",
            "arg=logs",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])
        #expect(try runLogsScript(backend: "native", inheritedBackend: "compose") == [
            "origin=unset",
            "backend=native",
            "arg=logs",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])
        // Unknown backend adds no override so `hack logs` preserves normal CLI inference
        // (leaving it unset when uninherited and preserving any explicit shell env).
        #expect(try runLogsScript(backend: nil, inheritedBackend: nil) == [
            "origin=unset",
            "backend=unset",
            "arg=logs",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])
        #expect(try runLogsScript(backend: nil, inheritedBackend: "native") == [
            "origin=unset",
            "backend=native",
            "arg=logs",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])
        #expect(try runLogsScript(backend: "unknown", inheritedBackend: nil) == [
            "origin=unset",
            "backend=unset",
            "arg=logs",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])

        // Start and stop follow the exact same backend routing rules.
        let previousBackend = ProcessInfo.processInfo.environment["HACK_RUNTIME_BACKEND"]
        unsetenv("HACK_RUNTIME_BACKEND")
        defer {
            if let previousBackend {
                setenv("HACK_RUNTIME_BACKEND", previousBackend, 1)
            } else {
                unsetenv("HACK_RUNTIME_BACKEND")
            }
        }

        let runner = CliRunner(cliPath: fakeCli.path)

        let startCompose = try runner.startProject(repoRoot: trickyRepo, backend: "compose", timeoutSeconds: 3.0)
        #expect(startCompose.exitCode == 0)
        #expect(startCompose.stdoutText.components(separatedBy: "\n") == [
            "origin=app",
            "backend=compose",
            "arg=up",
            "arg=-d",
            "arg=--json",
            "arg=--no-interactive",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])

        let stopNative = try runner.stopProject(repoRoot: trickyRepo, backend: "native", timeoutSeconds: 3.0)
        #expect(stopNative.exitCode == 0)
        #expect(stopNative.stdoutText.components(separatedBy: "\n") == [
            "origin=app",
            "backend=native",
            "arg=down",
            "arg=--json",
            "arg=--no-interactive",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])

        let startUnknown = try runner.startProject(repoRoot: trickyRepo, backend: nil, timeoutSeconds: 3.0)
        #expect(startUnknown.exitCode == 0)
        #expect(startUnknown.stdoutText.components(separatedBy: "\n") == [
            "origin=app",
            "backend=unset",
            "arg=up",
            "arg=-d",
            "arg=--json",
            "arg=--no-interactive",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])

        let stopUnknown = try runner.stopProject(repoRoot: trickyRepo, backend: "unknown", timeoutSeconds: 3.0)
        #expect(stopUnknown.exitCode == 0)
        #expect(stopUnknown.stdoutText.components(separatedBy: "\n") == [
            "origin=app",
            "backend=unset",
            "arg=down",
            "arg=--json",
            "arg=--no-interactive",
            "arg=--path",
            "arg=\(trickyRepo)",
        ])

        // Known backend overrides an opposite inherited HACK_RUNTIME_BACKEND for start/stop too.
        setenv("HACK_RUNTIME_BACKEND", "compose", 1)
        let startNativeOverride = try runner.startProject(repoRoot: trickyRepo, backend: "native", timeoutSeconds: 3.0)
        #expect(startNativeOverride.exitCode == 0)
        #expect(Array(startNativeOverride.stdoutText.components(separatedBy: "\n").prefix(2)) == [
            "origin=app",
            "backend=native",
        ])
    }
}
