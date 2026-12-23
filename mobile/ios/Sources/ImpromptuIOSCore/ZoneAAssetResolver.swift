import Foundation

/// Resolves `capacitor://localhost/...` requests strictly inside the bundled `www/` directory,
/// blocking traversal, encoded slashes/dots, and symlink escapes.
public enum ZoneAAssetResolver {
    public enum ResolutionError: Error, Equatable, Sendable {
        case invalidOrigin
        case forbiddenPath
        case notFound
    }

    public struct ResolvedAsset: Equatable, Sendable {
        public let fileURL: URL
        public let mimeType: String
    }

    public static func resolve(requestURL: URL, wwwRoot: URL) -> Result<ResolvedAsset, ResolutionError> {
        let expected = WebOrigin(
            scheme: ImpromptuConstants.zoneAScheme,
            host: ImpromptuConstants.zoneAHost,
            port: nil
        )
        guard let components = URLComponents(url: requestURL, resolvingAgainstBaseURL: false),
              components.user == nil,
              components.password == nil,
              WebOrigin.from(url: requestURL) == expected else {
            return .failure(.invalidOrigin)
        }

        let encodedPath = components.percentEncodedPath
        let lowerEncoded = encodedPath.lowercased()
        if encodedPath.contains("\\")
            || lowerEncoded.contains("%2e")
            || lowerEncoded.contains("%2f")
            || lowerEncoded.contains("%5c")
            || lowerEncoded.contains("%00") {
            return .failure(.forbiddenPath)
        }

        let rawPath = (encodedPath.isEmpty || encodedPath == "/") ? "/index.html" : encodedPath
        guard let decoded = rawPath.removingPercentEncoding else {
            return .failure(.forbiddenPath)
        }
        let segments = decoded.split(separator: "/", omittingEmptySubsequences: true)
        guard !segments.isEmpty else {
            return .failure(.forbiddenPath)
        }
        for segment in segments {
            if segment == "." || segment == ".." || segment.contains("\0") || segment.contains("\\") {
                return .failure(.forbiddenPath)
            }
        }

        let canonicalRoot = wwwRoot.resolvingSymlinksInPath().standardizedFileURL
        var candidate = canonicalRoot
        for segment in segments {
            candidate.appendPathComponent(String(segment))
        }
        let canonicalCandidate = candidate.resolvingSymlinksInPath().standardizedFileURL
        let rootPrefix = canonicalRoot.path.hasSuffix("/") ? canonicalRoot.path : canonicalRoot.path + "/"
        guard canonicalCandidate.path.hasPrefix(rootPrefix) else {
            return .failure(.forbiddenPath)
        }

        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: canonicalCandidate.path, isDirectory: &isDir),
              !isDir.boolValue else {
            return .failure(.notFound)
        }
        return .success(ResolvedAsset(
            fileURL: canonicalCandidate,
            mimeType: mimeType(forExtension: canonicalCandidate.pathExtension)
        ))
    }

    public static func mimeType(forExtension ext: String) -> String {
        switch ext.lowercased() {
        case "html", "htm": return "text/html; charset=utf-8"
        case "js", "mjs": return "text/javascript; charset=utf-8"
        case "css": return "text/css; charset=utf-8"
        case "json", "map": return "application/json; charset=utf-8"
        case "webmanifest": return "application/manifest+json; charset=utf-8"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        case "jpg", "jpeg": return "image/jpeg"
        case "webp": return "image/webp"
        case "ico": return "image/x-icon"
        case "woff2": return "font/woff2"
        case "woff": return "font/woff"
        case "wasm": return "application/wasm"
        case "txt": return "text/plain; charset=utf-8"
        default: return "application/octet-stream"
        }
    }
}
