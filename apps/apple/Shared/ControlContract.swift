import Foundation
import PassGoCore

enum ControlContract {
    struct ProtocolDescriptor: Decodable, Sendable {let key:String;let label:String;let description:String}
    static let protocols: [ProtocolDescriptor] = {
        var output=[UInt8](repeating:0,count:8192)
        let count=output.withUnsafeMutableBufferPointer {pg_protocol_catalog($0.baseAddress,$0.count)}
        guard count>0, count<=output.count else {return []}
        return (try? JSONDecoder().decode([ProtocolDescriptor].self,from:Data(output.prefix(count)))) ?? []
    }()
    private static let labels = Dictionary(uniqueKeysWithValues: protocols.map { ($0.key, $0.label) })
    static func protocolLabel(_ key: String) -> String { labels[key.lowercased()] ?? key }
    static func kind(_ name: String) -> Int {
        let data=Data(name.utf8)
        return data.withUnsafeBytes {Int(pg_control_kind($0.bindMemory(to:UInt8.self).baseAddress,data.count))}
    }
    static func validate(_ request: Data, _ reply: Data) throws {
        var message=[UInt8](repeating:0,count:256)
        let n=request.withUnsafeBytes {a in reply.withUnsafeBytes {b in message.withUnsafeMutableBufferPointer {out in
            pg_control_validate(a.bindMemory(to:UInt8.self).baseAddress,request.count,b.bindMemory(to:UInt8.self).baseAddress,reply.count,out.baseAddress,out.count)
        }}}
        guard n>=0 else {throw ProfileStore.failure("控制回执无效，请只读核对")}
        if n>0 {throw ProfileStore.failure(String(decoding:message.prefix(n),as:UTF8.self))}
    }
}
