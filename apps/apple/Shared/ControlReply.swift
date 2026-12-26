import Foundation

/// A cancelled wait can finish before its continuation is installed.
final class ControlReply: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Data?, Error>?
    private var outcome: Result<Data?, Error>?
    private var timeout: DispatchSourceTimer?

    func install(_ next: CheckedContinuation<Data?, Error>) -> Bool {
        lock.lock()
        let completed = outcome
        if completed == nil { continuation = next }
        lock.unlock()
        if let completed { next.resume(with: completed); return false }
        return true
    }
    func arm(_ next: DispatchSourceTimer) -> Bool {
        lock.lock()
        let active = outcome == nil
        if active { timeout = next }
        lock.unlock()
        return active
    }
    func finish(_ result: Result<Data?, Error>) {
        lock.lock()
        guard outcome == nil else { lock.unlock(); return }
        outcome = result
        let pending = continuation; continuation = nil
        let timer = timeout; timeout = nil
        lock.unlock()
        timer?.setEventHandler {}
        timer?.cancel()
        pending?.resume(with: result)
    }
}
