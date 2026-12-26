import Foundation
import PassGoCore

enum ControlContract {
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
