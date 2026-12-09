import Darwin
import Foundation

public struct CliDiscoveryResult: Sendable, Equatable {
    public let installs: [CliInstall]
    public let selected: CliInstall?
    public let rejected: [String]

    public init(installs: [CliInstall], selected: CliInstall?, rejected: [String]) {
        self.installs = installs
        self.selected = selected
        self.rejected = rejected
    }
}

private struct DesktopSettings: Decodable {
    let cli: String?
}

public enum CliDiscovery {
    /// Standard macOS fallback PATH directories used when launched from LaunchServices / Finder
    /// where the user's interactive shell PATH is not inherited.
    public static let standardSearchDirs: [String] = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
    ]

    public static func desktopSettingsPath(home: String? = ProcessInfo.processInfo.environment["HOME"]) -> String? {
        guard let home, home.hasPrefix("/") else { return nil }
        return (home as NSString).appendingPathComponent("Library/Application Support/dance.hack.desktop/settings.json")
    }

    public static func readSavedCliPath(settingsFile: String) -> String? {
        guard let data = FileManager.default.contents(atPath: settingsFile) else { return nil }
        guard let decoded = try? JSONDecoder().decode(DesktopSettings.self, from: data) else { return nil }
        guard let cli = decoded.cli, cli.hasPrefix("/") else { return nil }
        return cli
    }

    public static func discover(
        pathEnv: String? = ProcessInfo.processInfo.environment["PATH"],
        home: String? = ProcessInfo.processInfo.environment["HOME"],
        savedCliPath: String? = nil,
        trustCheck: (String) -> Bool = isTrustedExecutable
    ) -> CliDiscoveryResult {
        var searchDirs: [String] = []
        if let pathEnv {
            for part in pathEnv.split(separator: ":") {
                let dir = String(part)
                if dir.hasPrefix("/") && !searchDirs.contains(dir) {
                    searchDirs.append(dir)
                }
            }
        }
        for dir in standardSearchDirs where !searchDirs.contains(dir) {
            searchDirs.append(dir)
        }
        if let home, home.hasPrefix("/") {
            let localBin = (home as NSString).appendingPathComponent(".local/bin")
            if !searchDirs.contains(localBin) {
                searchDirs.append(localBin)
            }
        }

        var candidates: [CliInstall] = []
        let fm = FileManager.default

        for (name, channel) in [("hack", CliChannel.stable), ("hack-next", CliChannel.prerelease)] {
            for dir in searchDirs {
                let path = (dir as NSString).appendingPathComponent(name)
                if fm.isExecutableFile(atPath: path) {
                    candidates.append(CliInstall(name: name, channel: channel, path: path))
                }
            }
            if name == "hack", let home, home.hasPrefix("/") {
                let path = (home as NSString).appendingPathComponent(".hack/bin/hack")
                if fm.isExecutableFile(atPath: path) {
                    candidates.append(CliInstall(name: name, channel: channel, path: path))
                }
            }
        }

        if let home, home.hasPrefix("/") {
            let nextPath = (home as NSString).appendingPathComponent(".hack-next/bin/hack-next")
            if fm.isExecutableFile(atPath: nextPath) {
                candidates.append(CliInstall(name: "hack-next", channel: .prerelease, path: nextPath))
            }
        }

        var seenReal = Set<String>()
        var installs: [CliInstall] = []
        var rejected: [String] = []

        for candidate in candidates {
            let real = canonicalPath(candidate.path) ?? candidate.path
            if seenReal.contains(real) {
                continue
            }
            if !trustCheck(candidate.path) {
                rejected.append(candidate.path)
                continue
            }
            seenReal.insert(real)
            installs.append(candidate)
        }

        let resolvedSaved: String? = savedCliPath ?? desktopSettingsPath(home: home).flatMap { readSavedCliPath(settingsFile: $0) }
        let selected: CliInstall? = {
            if let resolvedSaved {
                let savedReal = canonicalPath(resolvedSaved) ?? resolvedSaved
                if let match = installs.first(where: { $0.path == resolvedSaved || canonicalPath($0.path) == savedReal }) {
                    return match
                }
            }
            return installs.first(where: { $0.channel == .stable }) ?? installs.first
        }()

        return CliDiscoveryResult(installs: installs, selected: selected, rejected: rejected)
    }

    /// Verify that `path`, its resolved canonical target, and every ancestor directory
    /// cannot be modified by another unprivileged user (matching `apps/desktop/core/src/cli_choice.rs`).
    public static func isTrustedExecutable(at path: String) -> Bool {
        guard path.hasPrefix("/") else { return false }
        let uid = getuid()
        guard checkPathAndAncestors(path, uid: uid, mustBeRegularFile: false) else {
            return false
        }
        guard let real = canonicalPath(path) else { return false }
        guard checkPathAndAncestors(real, uid: uid, mustBeRegularFile: true) else {
            return false
        }
        return access(real, X_OK) == 0
    }

    private static func checkPathAndAncestors(_ path: String, uid: uid_t, mustBeRegularFile: Bool) -> Bool {
        var st = stat()
        guard lstat(path, &st) == 0 else { return false }
        let fileType = st.st_mode & S_IFMT
        if mustBeRegularFile && fileType != S_IFREG {
            return false
        }
        if fileType != S_IFLNK && !isModeAndOwnerSafe(st, uid: uid) {
            return false
        }
        var current = (path as NSString).deletingLastPathComponent
        while !current.isEmpty {
            var dirStat = stat()
            guard stat(current, &dirStat) == 0 else { return false }
            guard (dirStat.st_mode & S_IFMT) == S_IFDIR else { return false }
            if !isDirectorySafe(dirStat, uid: uid) {
                return false
            }
            if current == "/" { break }
            let next = (current as NSString).deletingLastPathComponent
            if next == current { break }
            current = next
        }
        return true
    }

    private static func isModeAndOwnerSafe(_ st: stat, uid: uid_t) -> Bool {
        guard st.st_uid == uid || st.st_uid == 0 else { return false }
        if (st.st_mode & S_IWOTH) != 0 { return false }
        if (st.st_mode & S_IWGRP) != 0 {
            // Allow macOS Homebrew/root admin group (gid 80) only on root-owned files/dirs.
            if !(st.st_uid == 0 && st.st_gid == 80) {
                return false
            }
        }
        return true
    }

    private static func isDirectorySafe(_ st: stat, uid: uid_t) -> Bool {
        guard st.st_uid == uid || st.st_uid == 0 else { return false }
        if (st.st_mode & S_IWOTH) != 0 {
            return false
        }
        if (st.st_mode & S_IWGRP) != 0 {
            // Accept root:admin (gid 80) or user-owned Homebrew admin group directories on macOS.
            if !(st.st_gid == 80) {
                return false
            }
        }
        return true
    }

    public static func canonicalPath(_ path: String) -> String? {
        var resolved = [CChar](repeating: 0, count: Int(PATH_MAX))
        guard realpath(path, &resolved) != nil else { return nil }
        let bytes = resolved.prefix(while: { $0 != 0 }).map { UInt8(bitPattern: $0) }
        return String(decoding: bytes, as: UTF8.self)
    }

    public static func buildSafePath(for cliPath: String, basePath: String? = ProcessInfo.processInfo.environment["PATH"]) -> String {
        var dirs: [String] = []
        let cliDir = (cliPath as NSString).deletingLastPathComponent
        if cliDir.hasPrefix("/") {
            dirs.append(cliDir)
        }
        let candidates = (basePath?.split(separator: ":").map(String.init) ?? []) + standardSearchDirs
        let uid = getuid()
        for dir in candidates where dir.hasPrefix("/") && !dirs.contains(dir) {
            var st = stat()
            if stat(dir, &st) == 0, (st.st_mode & S_IFMT) == S_IFDIR, isDirectorySafe(st, uid: uid) {
                dirs.append(dir)
            }
        }
        return dirs.joined(separator: ":")
    }
}
