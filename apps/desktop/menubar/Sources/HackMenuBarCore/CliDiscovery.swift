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
        // Only owner-controlled settings can nominate a launcher outside PATH.
        var hops = 64
        guard checkSymlinkChain(settingsFile, uid: getuid(), remainingHops: &hops),
              let data = FileManager.default.contents(atPath: settingsFile) else { return nil }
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
        var pathDirs: [String] = []
        if let pathEnv {
            for part in pathEnv.split(separator: ":") {
                let dir = String(part)
                if dir.hasPrefix("/") && !pathDirs.contains(dir) {
                    pathDirs.append(dir)
                }
            }
        }

        var fallbackDirs: [String] = []
        for dir in standardSearchDirs where !pathDirs.contains(dir) && !fallbackDirs.contains(dir) {
            fallbackDirs.append(dir)
        }
        if let home, home.hasPrefix("/") {
            let localBin = (home as NSString).appendingPathComponent(".local/bin")
            if !pathDirs.contains(localBin) && !fallbackDirs.contains(localBin) {
                fallbackDirs.append(localBin)
            }
        }

        var candidates: [CliInstall] = []
        let fm = FileManager.default

        // Primary order matches apps/desktop/core/src/cli_choice.rs: PATH first,
        // then ~/.hack/bin/hack and ~/.hack-next/bin/hack-next.
        for (name, channel) in [("hack", CliChannel.stable), ("hack-next", CliChannel.prerelease)] {
            for dir in pathDirs {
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

        // Fallback macOS LaunchServices locations when launched without shell PATH.
        for (name, channel) in [("hack", CliChannel.stable), ("hack-next", CliChannel.prerelease)] {
            for dir in fallbackDirs {
                let path = (dir as NSString).appendingPathComponent(name)
                if fm.isExecutableFile(atPath: path) {
                    candidates.append(CliInstall(name: name, channel: channel, path: path))
                }
            }
        }

        // Check the exact saved launcher before collapsing aliases. The manager
        // resolves its channel relative to the path used to invoke it.
        let saved = savedCliPath ?? desktopSettingsPath(home: home).flatMap { readSavedCliPath(settingsFile: $0) }
        if let saved, saved.hasPrefix("/"), !saved.contains(":"), !saved.contains("\0"),
           let name = saved.components(separatedBy: "/").last, name == "hack" || name == "hack-next",
           fm.isExecutableFile(atPath: saved) {
            candidates.removeAll { $0.path == saved }
            candidates.insert(CliInstall(name: name, channel: name == "hack" ? .stable : .prerelease, path: saved), at: 0)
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
            // Keep the verified launcher path (not the versioned symlink target) so
            // Homebrew symlinks remain valid in launchd across `brew upgrade`.
            installs.append(candidate)
        }

        let selected = installs.first { $0.path == saved }
            ?? installs.first { $0.channel == .stable }
            ?? installs.first

        return CliDiscoveryResult(installs: installs, selected: selected, rejected: rejected)
    }

    /// Verify that `path`, every symlink hop on the way to it, its canonical target,
    /// every ancestor directory, its extended ACLs, and any `#!` script interpreter
    /// cannot be modified by another unprivileged user (matching `apps/desktop/core/src/source.rs`).
    public static func isTrustedExecutable(at path: String) -> Bool {
        isTrustedExecutable(at: path, uid: getuid(), depth: 4)
    }

    private static func isTrustedExecutable(at path: String, uid: uid_t, depth: Int) -> Bool {
        guard path.hasPrefix("/") else { return false }
        var remainingHops = 64
        guard checkSymlinkChain(path, uid: uid, remainingHops: &remainingHops) else {
            return false
        }
        guard let real = canonicalPath(path) else { return false }
        guard checkCanonicalExecutableAndAncestors(real, uid: uid) else {
            return false
        }
        guard access(real, X_OK) == 0 else { return false }
        return isTrustedInterpreter(real, uid: uid, depth: depth)
    }

    /// Walk `path` component by component, validating every symlink hop and parent directory
    /// so an unprivileged user cannot repoint a symlink along the way.
    private static func checkSymlinkChain(_ path: String, uid: uid_t, remainingHops: inout Int) -> Bool {
        guard path.hasPrefix("/") else { return false }
        let parts = path.split(separator: "/").map(String.init)
        var current = "/"
        var rootStat = stat()
        guard stat("/", &rootStat) == 0,
              (rootStat.st_mode & S_IFMT) == S_IFDIR,
              isDirectorySafe(rootStat, uid: uid),
              aclControlled("/")
        else {
            return false
        }

        for (idx, part) in parts.enumerated() {
            if part == "." || part == ".." {
                return false
            }
            let next = current == "/" ? "/\(part)" : "\(current)/\(part)"
            var st = stat()
            guard lstat(next, &st) == 0 else { return false }
            let fileType = st.st_mode & S_IFMT
            let isLast = idx == parts.count - 1

            if fileType == S_IFLNK {
                guard remainingHops > 0 else { return false }
                remainingHops -= 1
                // Symlink must be owned by this user or root, inside a directory we already validated.
                guard st.st_uid == uid || st.st_uid == 0 else { return false }
                guard let target = readSymlink(next) else { return false }
                let resolvedTarget: String
                if target.hasPrefix("/") {
                    resolvedTarget = target
                } else {
                    resolvedTarget = normalizeLexicalPath(current == "/" ? "/\(target)" : "\(current)/\(target)")
                }
                let remainder = parts[(idx + 1)...].joined(separator: "/")
                let nextFull = remainder.isEmpty ? resolvedTarget : "\(resolvedTarget)/\(remainder)"
                return checkSymlinkChain(nextFull, uid: uid, remainingHops: &remainingHops)
            } else if fileType == S_IFDIR {
                guard !isLast else { return false }
                guard isDirectorySafe(st, uid: uid), aclControlled(next) else { return false }
                current = next
            } else if fileType == S_IFREG {
                guard isLast else { return false }
                guard isRegularFileSafe(st, uid: uid), aclControlled(next) else { return false }
                return true
            } else {
                return false
            }
        }
        return false
    }

    private static func checkCanonicalExecutableAndAncestors(_ real: String, uid: uid_t) -> Bool {
        var st = stat()
        guard lstat(real, &st) == 0 else { return false }
        guard (st.st_mode & S_IFMT) == S_IFREG else { return false }
        guard (st.st_mode & 0o111) != 0 else { return false }
        guard isRegularFileSafe(st, uid: uid), aclControlled(real) else { return false }

        var current = (real as NSString).deletingLastPathComponent
        while !current.isEmpty {
            var dirStat = stat()
            guard stat(current, &dirStat) == 0 else { return false }
            guard (dirStat.st_mode & S_IFMT) == S_IFDIR else { return false }
            if !isDirectorySafe(dirStat, uid: uid) || !aclControlled(current) {
                return false
            }
            if current == "/" { break }
            let next = (current as NSString).deletingLastPathComponent
            if next == current { break }
            current = next
        }
        return true
    }

    private static let optionShells: Set<String> = [
        "/bin/bash",
        "/bin/sh",
        "/bin/dash",
        "/usr/bin/bash",
        "/usr/bin/sh",
        "/usr/bin/dash",
    ]

    private static func isTrustedInterpreter(_ real: String, uid: uid_t, depth: Int) -> Bool {
        let fd = open(real, O_RDONLY | O_NOFOLLOW)
        guard fd >= 0 else {
            // Execute-only scripts still invoke their #! interpreter, so unreadable files are refused.
            return false
        }
        defer { close(fd) }

        var buffer = [UInt8](repeating: 0, count: 512)
        let n = read(fd, &buffer, buffer.count)
        guard n >= 0 else { return false }
        if n < 2 || buffer[0] != 0x23 || buffer[1] != 0x21 {
            // Not a #! script.
            return true
        }
        guard depth > 0 else { return false }

        let slice = buffer.prefix(n)
        if slice.contains(0) { return false }
        let lineBytes: ArraySlice<UInt8>
        if let newline = slice.firstIndex(of: 0x0A) {
            lineBytes = slice[2..<newline]
        } else {
            // Unterminated shebang longer than 512 bytes: refuse.
            if n == buffer.count { return false }
            lineBytes = slice[2..<n]
        }
        guard let line = String(bytes: lineBytes, encoding: .utf8)?
            .trimmingCharacters(in: CharacterSet(charactersIn: " \t\r")),
            !line.isEmpty
        else {
            return false
        }
        let tokens = line.split(whereSeparator: { $0 == " " || $0 == "\t" })
        guard let first = tokens.first else { return false }
        let interpreter = String(first)
        guard interpreter.hasPrefix("/") else { return false }
        // Refuse `#!/usr/bin/env ...` (matching cli_choice.rs trusted_interpreter(..., false)).
        let interpReal = canonicalPath(interpreter) ?? interpreter
        if interpReal == "/usr/bin/env" || interpReal == "/bin/env" {
            return false
        }
        // Only allow short safe flags (-e, -u, -p) on known POSIX shells, matching Rust source.rs.
        if tokens.count > 1 {
            guard Self.optionShells.contains(interpReal) else {
                return false
            }
            for arg in tokens.dropFirst() {
                guard arg.hasPrefix("-"), arg.count > 1,
                      arg.dropFirst().allSatisfy({ $0 == "e" || $0 == "u" || $0 == "p" })
                else {
                    return false
                }
            }
        }
        return isTrustedExecutable(at: interpreter, uid: uid, depth: depth - 1)
    }

    private static func isRegularFileSafe(_ st: stat, uid: uid_t) -> Bool {
        guard st.st_uid == uid || st.st_uid == 0 else { return false }
        // Files must never be group- or world-writable (no admin-group exception on files).
        return (st.st_mode & (S_IWGRP | S_IWOTH)) == 0
    }

    private static func isDirectorySafe(_ st: stat, uid: uid_t) -> Bool {
        guard st.st_uid == uid || st.st_uid == 0 else { return false }
        let stickyRoot = st.st_uid == 0 && (st.st_mode & S_ISVTX) != 0
        if (st.st_mode & S_IWOTH) != 0 && !stickyRoot {
            return false
        }
        if (st.st_mode & S_IWGRP) != 0 && !stickyRoot {
            // Allow macOS admin group (gid 80) on directories only, matching Rust admin_group_dir.
            if st.st_gid != 80 {
                return false
            }
        }
        return true
    }

    private struct PathWitness: Equatable {
        let linkDev: dev_t
        let linkIno: ino_t
        let linkMode: mode_t
        let linkUid: uid_t
        let linkGid: gid_t
        let targetDev: dev_t
        let targetIno: ino_t
        let targetMode: mode_t
        let targetUid: uid_t
        let targetGid: gid_t
    }

    private static func pathWitness(_ path: String) -> PathWitness? {
        var lst = stat()
        var st = stat()
        guard lstat(path, &lst) == 0, stat(path, &st) == 0 else { return nil }
        return PathWitness(
            linkDev: lst.st_dev,
            linkIno: lst.st_ino,
            linkMode: lst.st_mode,
            linkUid: lst.st_uid,
            linkGid: lst.st_gid,
            targetDev: st.st_dev,
            targetIno: st.st_ino,
            targetMode: st.st_mode,
            targetUid: st.st_uid,
            targetGid: st.st_gid
        )
    }

    /// Port of `apps/desktop/core/src/doctor_acl.rs` for macOS extended ACLs:
    /// refuses any extended ALLOW entry granting write, delete, security, or ownership rights.
    private static func aclControlled(_ path: String) -> Bool {
        guard let before = pathWitness(path) else { return false }
        errno = 0
        guard let acl = acl_get_file(path, ACL_TYPE_EXTENDED) else {
            return errno == ENOENT && pathWitness(path) == before
        }
        defer { acl_free(UnsafeMutableRawPointer(acl)) }

        let forbiddenPerms: [acl_perm_t] = [
            ACL_WRITE_DATA,
            ACL_DELETE,
            ACL_APPEND_DATA,
            ACL_WRITE_ATTRIBUTES,
            ACL_WRITE_EXTATTRIBUTES,
            ACL_WRITE_SECURITY,
            ACL_CHANGE_OWNER,
            ACL_DELETE_CHILD,
        ]

        var entry: acl_entry_t?
        var selector = ACL_FIRST_ENTRY.rawValue
        var safe = true
        while true {
            errno = 0
            let rc = acl_get_entry(acl, selector, &entry)
            if rc != 0 {
                if rc == -1 && errno == EINVAL {
                    break
                }
                safe = false
                break
            }
            selector = ACL_NEXT_ENTRY.rawValue
            guard let currentEntry = entry else {
                safe = false
                break
            }
            var tag = acl_tag_t(0)
            guard acl_get_tag_type(currentEntry, &tag) == 0 else {
                safe = false
                break
            }
            if tag == ACL_EXTENDED_DENY {
                continue
            }
            if tag != ACL_EXTENDED_ALLOW {
                safe = false
                break
            }
            var perms: acl_permset_t?
            guard acl_get_permset(currentEntry, &perms) == 0, let permset = perms else {
                safe = false
                break
            }
            if forbiddenPerms.contains(where: { acl_get_perm_np(permset, $0) != 0 }) {
                safe = false
                break
            }
        }
        return safe && pathWitness(path) == before
    }

    private static func readSymlink(_ path: String) -> String? {
        var buffer = [CChar](repeating: 0, count: Int(PATH_MAX))
        let count = readlink(path, &buffer, buffer.count - 1)
        guard count > 0 else { return nil }
        let bytes = buffer.prefix(count).map { UInt8(bitPattern: $0) }
        return String(decoding: bytes, as: UTF8.self)
    }

    private static func normalizeLexicalPath(_ path: String) -> String {
        var stack: [String] = []
        for part in path.split(separator: "/") {
            if part == "." { continue }
            if part == ".." {
                if !stack.isEmpty { stack.removeLast() }
            } else {
                stack.append(String(part))
            }
        }
        return "/" + stack.joined(separator: "/")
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
            if stat(dir, &st) == 0,
               (st.st_mode & S_IFMT) == S_IFDIR,
               isDirectorySafe(st, uid: uid),
               aclControlled(dir)
            {
                dirs.append(dir)
            }
        }
        return dirs.joined(separator: ":")
    }
}
