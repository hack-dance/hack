import Darwin
import Foundation

public enum UnixHttpError: Error, Equatable, Sendable, LocalizedError {
    case unreachable(String)
    case timeout
    case untrusted(String)
    case httpStatus(Int, String)
    case badResponse(String)

    public var errorDescription: String? {
        switch self {
        case .unreachable(let msg): return "hackd is not reachable: \(msg)"
        case .timeout: return "hackd did not answer in time"
        case .untrusted(let msg): return "hackd socket not trusted: \(msg)"
        case .httpStatus(let code, let body): return "hackd returned \(code): \(body)"
        case .badResponse(let msg): return "unexpected response from hackd: \(msg)"
        }
    }
}

/// Strictly read-only HTTP/1.1 GET client over an owner-verified Unix domain socket.
public struct UnixHttpClient: Sendable {
    public let socketPath: String
    private static let maxBodyBytes = 16 * 1024 * 1024

    public init(socketPath: String) {
        self.socketPath = socketPath
    }

    public func getJSON<T: Decodable>(_ type: T.Type, pathAndQuery: String, timeoutSeconds: TimeInterval = 3.0) throws -> T {
        let data = try get(pathAndQuery: pathAndQuery, timeoutSeconds: timeoutSeconds)
        do {
            return try JSONDecoder().decode(T.self, from: data)
        } catch {
            throw UnixHttpError.badResponse(error.localizedDescription)
        }
    }

    public func get(pathAndQuery: String, timeoutSeconds: TimeInterval = 3.0) throws -> Data {
        guard pathAndQuery.hasPrefix("/"),
              !pathAndQuery.contains("\r"),
              !pathAndQuery.contains("\n"),
              !pathAndQuery.contains(" ")
        else {
            throw UnixHttpError.badResponse("invalid request path")
        }

        let uid = getuid()
        try verifySocketDirectoryPrivate(socketPath: socketPath, expectedUid: uid)

        let pathBytes = Array(socketPath.utf8)
        var addr = sockaddr_un()
        let maxPathLen = MemoryLayout.size(ofValue: addr.sun_path)
        guard pathBytes.count < maxPathLen else {
            throw UnixHttpError.unreachable("socket path exceeds OS limit")
        }

        let fd = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else {
            throw UnixHttpError.unreachable(String(cString: strerror(errno)))
        }
        defer { Darwin.close(fd) }

        var nosigpipe: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &nosigpipe, socklen_t(MemoryLayout<Int32>.size))

        try applyTimeout(fd: fd, seconds: timeoutSeconds)

        addr.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &addr.sun_path) { buf in
            for (idx, byte) in pathBytes.enumerated() {
                buf[idx] = byte
            }
            buf[pathBytes.count] = 0
        }

        let connectResult = withUnsafePointer(to: &addr) { ptr -> Int32 in
            ptr.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockPtr in
                Darwin.connect(fd, sockPtr, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard connectResult == 0 else {
            let err = errno
            if err == ETIMEDOUT || err == EAGAIN || err == EWOULDBLOCK {
                throw UnixHttpError.timeout
            }
            throw UnixHttpError.unreachable(String(cString: strerror(err)))
        }

        // Verify peer runs as the same user (matching apps/desktop/core/src/daemon.rs).
        var peerUid: uid_t = 0
        var peerGid: gid_t = 0
        guard getpeereid(fd, &peerUid, &peerGid) == 0 else {
            throw UnixHttpError.untrusted("peer uid unavailable")
        }
        guard peerUid == uid else {
            throw UnixHttpError.untrusted("peer runs as uid \(peerUid), not \(uid)")
        }

        let request = "GET \(pathAndQuery) HTTP/1.1\r\nHost: hackd\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        try writeAll(fd: fd, bytes: Array(request.utf8))

        let raw = try readAll(fd: fd, maxBytes: Self.maxBodyBytes + 64 * 1024)
        return try parseHttpResponse(raw)
    }

    private func verifySocketDirectoryPrivate(socketPath: String, expectedUid: uid_t) throws {
        guard socketPath.hasPrefix("/") else {
            throw UnixHttpError.untrusted("socket path must be absolute")
        }
        let parentDir = (socketPath as NSString).deletingLastPathComponent
        var st = stat()
        guard stat(parentDir, &st) == 0 else {
            throw UnixHttpError.unreachable("socket directory missing")
        }
        guard (st.st_mode & S_IFMT) == S_IFDIR else {
            throw UnixHttpError.untrusted("socket parent is not a directory")
        }
        guard st.st_uid == expectedUid else {
            throw UnixHttpError.untrusted("socket directory owned by uid \(st.st_uid)")
        }
        guard (st.st_mode & (S_IWGRP | S_IWOTH)) == 0 else {
            throw UnixHttpError.untrusted("socket directory is writable by group or others")
        }
    }

    private func applyTimeout(fd: Int32, seconds: TimeInterval) throws {
        let clamped = max(0.25, seconds)
        let whole = Int(clamped)
        let usec = Int32((clamped - Double(whole)) * 1_000_000)
        var tv = timeval(tv_sec: whole, tv_usec: usec)
        let size = socklen_t(MemoryLayout<timeval>.size)
        if setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, size) != 0 ||
            setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &tv, size) != 0
        {
            throw UnixHttpError.unreachable(String(cString: strerror(errno)))
        }
    }

    private func writeAll(fd: Int32, bytes: [UInt8]) throws {
        var offset = 0
        while offset < bytes.count {
            let written = bytes.withUnsafeBytes { rawBuf -> ssize_t in
                guard let base = rawBuf.baseAddress else { return -1 }
                return Darwin.write(fd, base.advanced(by: offset), bytes.count - offset)
            }
            if written > 0 {
                offset += written
            } else if written == 0 {
                throw UnixHttpError.unreachable("hackd closed the connection")
            } else {
                let err = errno
                if err == EINTR { continue }
                if err == EAGAIN || err == EWOULDBLOCK || err == ETIMEDOUT {
                    throw UnixHttpError.timeout
                }
                throw UnixHttpError.unreachable(String(cString: strerror(err)))
            }
        }
    }

    private func readAll(fd: Int32, maxBytes: Int) throws -> Data {
        var out = Data()
        var buf = [UInt8](repeating: 0, count: 8192)
        while true {
            let n = Darwin.read(fd, &buf, buf.count)
            if n > 0 {
                if out.count + n > maxBytes {
                    throw UnixHttpError.badResponse("response exceeded size limit")
                }
                out.append(contentsOf: buf[0..<n])
            } else if n == 0 {
                break
            } else {
                let err = errno
                if err == EINTR { continue }
                if err == EAGAIN || err == EWOULDBLOCK || err == ETIMEDOUT {
                    throw UnixHttpError.timeout
                }
                throw UnixHttpError.unreachable(String(cString: strerror(err)))
            }
        }
        return out
    }

    private func parseHttpResponse(_ raw: Data) throws -> Data {
        let separator = Data([0x0D, 0x0A, 0x0D, 0x0A]) // \r\n\r\n
        guard let headerEnd = raw.range(of: separator) else {
            throw UnixHttpError.badResponse("missing HTTP headers")
        }
        let headerData = raw[raw.startIndex..<headerEnd.lowerBound]
        guard let headerText = String(data: headerData, encoding: .utf8) else {
            throw UnixHttpError.badResponse("non-UTF8 HTTP headers")
        }
        let lines = headerText.components(separatedBy: "\r\n")
        guard let statusLine = lines.first else {
            throw UnixHttpError.badResponse("empty HTTP status line")
        }
        let statusParts = statusLine.split(separator: " ")
        guard statusParts.count >= 2, let statusCode = Int(statusParts[1]) else {
            throw UnixHttpError.badResponse("malformed HTTP status line")
        }

        var isChunked = false
        var contentLength: Int?
        for line in lines.dropFirst() {
            guard let colon = line.firstIndex(of: ":") else { continue }
            let key = line[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
            let val = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces).lowercased()
            if key == "transfer-encoding" && val.contains("chunked") {
                isChunked = true
            } else if key == "content-length", let n = Int(val), n >= 0 {
                contentLength = n
            }
        }

        let bodySlice = Data(raw[headerEnd.upperBound...])
        let body: Data
        if isChunked {
            body = try decodeChunkedBody(bodySlice)
        } else if let contentLength {
            guard bodySlice.count >= contentLength else {
                throw UnixHttpError.badResponse("truncated HTTP body")
            }
            body = bodySlice.prefix(contentLength)
        } else {
            body = bodySlice
        }

        guard (200..<300).contains(statusCode) else {
            let preview = String(data: body.prefix(256), encoding: .utf8) ?? ""
            throw UnixHttpError.httpStatus(statusCode, preview.trimmingCharacters(in: .whitespacesAndNewlines))
        }
        return body
    }

    private func decodeChunkedBody(_ data: Data) throws -> Data {
        var out = Data()
        var cursor = data.startIndex
        let crlf = Data([0x0D, 0x0A])

        while true {
            guard let lineEnd = data.range(of: crlf, in: cursor..<data.endIndex) else {
                throw UnixHttpError.badResponse("malformed chunk header")
            }
            let sizeText = String(data: data[cursor..<lineEnd.lowerBound], encoding: .ascii)?
                .split(separator: ";").first?
                .trimmingCharacters(in: .whitespaces) ?? ""
            guard let chunkSize = Int(sizeText, radix: 16), chunkSize >= 0 else {
                throw UnixHttpError.badResponse("invalid chunk size")
            }
            cursor = lineEnd.upperBound
            if chunkSize == 0 {
                break
            }
            guard cursor + chunkSize <= data.endIndex else {
                throw UnixHttpError.badResponse("truncated chunk")
            }
            if out.count + chunkSize > Self.maxBodyBytes {
                throw UnixHttpError.badResponse("chunked body exceeded size limit")
            }
            out.append(data[cursor..<(cursor + chunkSize)])
            cursor += chunkSize
            guard cursor + 2 <= data.endIndex, data[cursor..<(cursor + 2)] == crlf else {
                throw UnixHttpError.badResponse("missing chunk trailer CRLF")
            }
            cursor += 2
        }
        return out
    }
}
