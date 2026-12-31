import Foundation

final class NETunnelProviderSession: @unchecked Sendable {
    private let lock = NSLock()
    private var callback: ((Data?) -> Void)?
    var entered: Bool { lock.lock(); defer {lock.unlock()}; return callback != nil }
    func sendProviderMessage(_ data: Data, responseHandler: @escaping (Data?) -> Void) throws {
        lock.lock(); callback = responseHandler; lock.unlock()
    }
    func respond(_ data: Data?) {
        lock.lock(); let pending=callback; callback=nil; lock.unlock()
        pending?(data)
    }
}
enum ProfileStore { static func failure(_ text: String) -> Error { NSError(domain:text,code:1) } }

@main enum ControlReplyLifecycle {
    static func main() async throws {
        let request = try JSONSerialization.jsonObject(with: CoreControl.encode([
            "type": "diagnostics", "expected_instance": "fixture", "expected_generation": 7
        ])) as! [String: Any]
        precondition(request["version"] as? Int == 3)
        let command = request["command"] as! [String: Any]
        precondition(command["type"] as? String == "diagnostics")
        precondition(command["expected_instance"] as? String == "fixture" && command["expected_generation"] as? Int == 7)

        let cancelled = ControlReply()
        cancelled.finish(.failure(CancellationError()))
        do {
            _ = try await withCheckedThrowingContinuation { (c: CheckedContinuation<Data?,Error>) in
                precondition(!cancelled.install(c))
            }
            preconditionFailure("cancel before installation was lost")
        } catch is CancellationError {}
        cancelled.finish(.success(Data([1])))

        let session = NETunnelProviderSession()
        let waiting = Task { try await CoreControl.request(session,data:Data([2])) }
        while !session.entered { await Task.yield() }
        waiting.cancel()
        switch await waiting.result {
        case .failure(let error): precondition(error is CancellationError)
        case .success: preconditionFailure("cancelled wait returned a success")
        }
        session.respond(Data([3])) // A late native callback cannot resume twice.

        let success = ControlReply()
        success.finish(.success(Data([4])))
        success.finish(.failure(CancellationError()))
        let data = try await withCheckedThrowingContinuation { (c: CheckedContinuation<Data?,Error>) in
            precondition(!success.install(c))
        }
        precondition(data == Data([4]))
        print("Control cancellation, pre-install completion and late callbacks passed")
    }
}
