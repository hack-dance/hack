import Darwin
import Foundation
import Testing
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
}

@Suite("CliDiscovery")
struct CliDiscoveryTests {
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

@Suite("CliRunner")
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
}
