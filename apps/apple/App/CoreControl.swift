import Foundation
import NetworkExtension

enum CoreControl {
    static let version = 3
    static func encode(_ command: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: ["version": version, "command": command])
    }

    static func request(_ session: NETunnelProviderSession, data: Data) async throws -> Data? {
        let reply = ControlReply()
        return try await withTaskCancellationHandler(operation: {
            try Task.checkCancellation()
            return try await withCheckedThrowingContinuation { continuation in
                guard reply.install(continuation) else { return }
                let timeout = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
                timeout.schedule(deadline: .now() + 40)
                timeout.setEventHandler {
                    reply.finish(.failure(ProfileStore.failure("核心响应超时，请刷新状态")))
                }
                timeout.activate()
                guard reply.arm(timeout) else { timeout.setEventHandler {}; timeout.cancel(); return }
                // Cancellation ends only this wait, never replays a core command.
                do {
                    try session.sendProviderMessage(data) { response in reply.finish(.success(response)) }
                } catch {
                    reply.finish(.failure(error))
                }
            }
        }, onCancel: { reply.finish(.failure(CancellationError())) })
    }
}
