// Downloads, as Wisp keeps them elsewhere. On iOS they're saved in Wisp's
// own storage, which no other app can read and which Wipe deletes; a file
// goes elsewhere only when you share it or save it to Files. On macOS they
// go to your Downloads folder, as desktop Wisp's do. What's downloading now
// (and what failed) is kept in memory only.

import Foundation
import WebKit

final class DownloadJob {
    let name: String
    var progress: Progress?
    var failed: String?
    var file: URL?
    init(name: String) { self.name = name }
}

enum Downloads {
    static var folder: URL {
        #if os(macOS)
        return FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0]
        #else
        return WispCore.supportDir.appendingPathComponent("downloads")
        #endif
    }

    static var jobs: [DownloadJob] = []
    static var changed: (() -> Void)?

    static var running: Int { jobs.filter { $0.file == nil && $0.failed == nil }.count }

    /// Finished downloads, newest first.
    static func files() -> [URL] {
        let fm = FileManager.default
        let keys: [URLResourceKey] = [.contentModificationDateKey, .fileSizeKey]
        let list = (try? fm.contentsOfDirectory(at: folder, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles])) ?? []
        func date(_ u: URL) -> Date { (try? u.resourceValues(forKeys: [.contentModificationDateKey]).contentModificationDate) ?? .distantPast }
        return list.sorted { date($0) > date($1) }
    }

    /// A name for `suggested` in the folder that isn't taken yet.
    static func destination(_ suggested: String) -> URL {
        let fm = FileManager.default
        try? fm.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        var safe = suggested.replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: ":", with: "_")
        if safe.hasPrefix(".") || safe.isEmpty { safe = "download" + safe }
        let base = (safe as NSString).deletingPathExtension
        let ext = (safe as NSString).pathExtension
        var url = folder.appendingPathComponent(safe)
        var n = 1
        while fm.fileExists(atPath: url.path) {
            n += 1
            url = folder.appendingPathComponent(ext.isEmpty ? "\(base) (\(n))" : "\(base) (\(n)).\(ext)")
        }
        return url
    }
}

@available(iOS 14.5, macOS 11.3, *)
final class DownloadDelegate: NSObject, WKDownloadDelegate {
    static let shared = DownloadDelegate()
    private var jobs: [ObjectIdentifier: DownloadJob] = [:]

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse, suggestedFilename: String,
                  completionHandler: @escaping (URL?) -> Void) {
        let dest = Downloads.destination(suggestedFilename)
        let job = DownloadJob(name: dest.lastPathComponent)
        job.progress = download.progress
        job.file = nil
        jobs[ObjectIdentifier(download)] = job
        Downloads.jobs.insert(job, at: 0)
        pending[ObjectIdentifier(download)] = dest
        Downloads.changed?()
        completionHandler(dest)
    }

    private var pending: [ObjectIdentifier: URL] = [:]

    func downloadDidFinish(_ download: WKDownload) {
        let id = ObjectIdentifier(download)
        if let job = jobs.removeValue(forKey: id) {
            job.file = pending.removeValue(forKey: id)
            Downloads.jobs.removeAll { $0 === job }
        }
        Downloads.changed?()
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        let id = ObjectIdentifier(download)
        jobs.removeValue(forKey: id)?.failed = error.localizedDescription
        if let part = pending.removeValue(forKey: id) { try? FileManager.default.removeItem(at: part) }
        Downloads.changed?()
    }
}
