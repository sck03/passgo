import Foundation
/// Serializes bounded private draft I/O across editor tasks; never applies a profile.
actor ProfileDraftWriter {
    static let shared = ProfileDraftWriter()
    func request(_ action: [String:Any]) throws -> [String:Any] {
        try Task.checkCancellation()
        let reply = try ProfileAPI.request(action)
        if let action = action["type"] as? String {
            let expected = action.hasPrefix("save_") ? "draft_saved" : action.hasPrefix("clear_") ? "draft_cleared" : nil
            if let expected, reply["outcome"] as? String != expected {
                throw ProfileStore.failure("草稿回执缺失")
            }
        }
        return reply
    }
}
