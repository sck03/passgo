import Foundation
import Security

enum ProfileStore {
    static var directory: URL {
        get throws {
            guard let group = Bundle.main.object(forInfoDictionaryKey: "PassGoAppGroup") as? String,
                  let url = FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)
            else { throw failure("共享容器不可用，请检查签名与权限") }
            return url
        }
    }
    static func failure(_ message: String) -> NSError { NSError(domain: "PassGo", code: 1, userInfo: [NSLocalizedDescriptionKey: message]) }
    static var credentialQuery: [String: Any] {
        get throws {
            guard let group = Bundle.main.object(forInfoDictionaryKey: "PassGoKeychainGroup") as? String else { throw failure("钥匙串分组缺失") }
            return [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: "PassGo", kSecAttrAccount as String: "node-tokens", kSecAttrAccessGroup as String: group]
        }
    }
    static func saveProfile(_ url: URL) throws {
        let access = url.startAccessingSecurityScopedResource()
        defer { if access { url.stopAccessingSecurityScopedResource() } }
        let handle = try FileHandle(forReadingFrom: url)
        defer { try? handle.close() }
        let data = try handle.read(upToCount: 1048577) ?? Data()
        guard !data.isEmpty, data.count <= 1048576 else { throw failure("配置文件过大或为空") }
        let destination = try directory.appendingPathComponent("client.toml")
        try data.write(to: destination, options: .atomic)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: destination.path)
    }
    static func saveSecrets(_ text: String) throws {
        let data = Data(text.utf8)
        guard data.count <= 16384, let map = try JSONSerialization.jsonObject(with: data) as? [String: String],
              (1...16).contains(map.count), map.allSatisfy({ $0.key.utf8.count <= 128 && $0.value.utf8.count == 64 && $0.value.utf8.allSatisfy({ (48...57).contains($0) || (65...70).contains($0) || (97...102).contains($0) }) })
        else { throw failure("凭据须为名称与 64 位十六进制令牌的 JSON 对象") }
        var query = try credentialQuery
        let update = [kSecValueData as String: data, kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly] as [String: Any]
        let status = SecItemUpdate(query as CFDictionary, update as CFDictionary)
        if status == errSecItemNotFound {
            query.merge(update) { _, new in new }
            guard SecItemAdd(query as CFDictionary, nil) == errSecSuccess else { throw failure("钥匙串保存失败") }
        } else if status != errSecSuccess { throw failure("钥匙串保存失败") }
    }
    static func secrets() throws -> Data {
        var query = try credentialQuery
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data, data.count <= 16384 else { throw failure("凭据不可用") }
        return data
    }
}
