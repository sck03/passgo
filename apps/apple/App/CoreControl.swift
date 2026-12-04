import Foundation
import NetworkExtension

private final class CoreReply {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<Data?, Error>?
    init(_ continuation: CheckedContinuation<Data?, Error>) { self.continuation = continuation }
    func finish(_ result: Result<Data?, Error>) {
        lock.lock()
        let pending = continuation; continuation = nil
        lock.unlock()
        pending?.resume(with: result)
    }
}

enum CoreControl {
    static func request(_ session: NETunnelProviderSession, data: Data) async throws -> Data? {
        try await withCheckedThrowingContinuation { continuation in
            let reply = CoreReply(continuation)
            let timeout = DispatchWorkItem {
                reply.finish(.failure(ProfileStore.failure("核心响应超时，请刷新状态")))
            }
            // The native control handler can run for 35 seconds before replying.
            DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 40, execute: timeout)
            do {
                try session.sendProviderMessage(data) { response in
                    timeout.cancel(); reply.finish(.success(response))
                }
            } catch {
                timeout.cancel(); reply.finish(.failure(error))
            }
        }
    }
}
