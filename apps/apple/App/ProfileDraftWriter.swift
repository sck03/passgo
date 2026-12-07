import Foundation
/// Serializes bounded private draft I/O across editor tasks; never applies a profile.
actor ProfileDraftWriter {
    static let shared = ProfileDraftWriter()
    func request(_ action: [String:Any]) throws -> [String:Any] { try ProfileAPI.request(action) }
}
