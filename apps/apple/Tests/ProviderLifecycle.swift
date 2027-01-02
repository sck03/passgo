import Foundation
@main struct ProviderLifecycle {
    static func wait(_ semaphore: DispatchSemaphore) {
        precondition(semaphore.wait(timeout: .now() + 3) == .success, "callback timed out")
    }
    static func diagnostics() {
        let unavailable: LiveDiagnostics.Record = [
            "key": "mosaic", "selection": ["enabled": false, "selectable": false, "reason": "PROTOCOL_PORTS_REQUIRED"]
        ]
        let options = LiveDiagnostics.protocols(["protocol_catalog": [unavailable]])
        precondition(options.count == 1 && !options[0].selectable && options[0].status.contains("端口"))
        for carrier in ["H2", "H3"] {
            let path: LiveDiagnostics.Record = ["carrier": carrier, "native_udp": true, "folio_repair": true]
            precondition(LiveDiagnostics.delivery(path).contains("Folio") == (carrier == "H3"))
        }
        let flow: LiveDiagnostics.Record = [
            "carrier": "H2", "mode": "stream-dgram",
            "udp": ["sent": 31, "received": 30, "dropped": 1], "datagrams": ["detail": ["enqueued": 99]]
        ]
        let packets = LiveDiagnostics.packets(flow).joined()
        precondition(packets.contains("回包入队 30") && packets.contains("流内封装") && !packets.contains("99"))
        let capacity = LiveDiagnostics.capacity(["device_limit": NSNull(), "device_pending_used": 0,
                                                "device_pending_limit": 0, "tcp": 4294967298])
        precondition(capacity.contains("配额 共享") && capacity.contains("本设备 0 / 不排队") && capacity.contains("TCP 4294967298"))
        precondition(LiveDiagnostics.rejections(["EXTENSION_UNSUPPORTED": 4]).contains("4 次"))
        precondition(LiveDiagnostics.rejections(nil) == "未采集")
        let events: [LiveDiagnostics.Record] = [
            ["flow_id": 1, "reason": "ANCHOR_RECOVERY_FAILED"],
            ["flow_id": 2, "reason": "EXPIRED stage=probe"],
            ["flow_id": 1, "reason": "EXPIRED stage=open cause=cancelled"]
        ]
        let lines = LiveDiagnostics.events(["events": events])
        precondition(lines.count == 2 && lines[1].contains("探测"))
        precondition(lines[0].contains("已取消") && lines[0].contains("EXPIRED") && lines[0].contains("ANCHOR_RECOVERY_FAILED"))
    }

    static func main() {
        diagnostics()
        precondition(ProfileSections.category("proxy_groups") == "节点组")
        precondition(ProfileSections.category("profile_source") == "订阅")
        precondition(ProfileSections.category("future_section") == "其他")
        for delayedError in [false, true] {
            let provider = PacketTunnelProvider()
            let oldCompletion = DispatchSemaphore(value: 0)
            provider.startTunnel(options: nil) { error in
                precondition(error != nil); oldCompletion.signal()
            }
            wait(provider.requested)
            let old = Core.created.last!
            let stopped = DispatchSemaphore(value: 0)
            provider.stopTunnel(with: .userInitiated) { stopped.signal() }
            wait(stopped)
            precondition(old.stopped)
            let newCompletion = DispatchSemaphore(value: 0)
            provider.startTunnel(options: nil) { error in
                precondition(error == nil); newCompletion.signal()
            }
            wait(provider.requested)
            let current = Core.created.last!
            provider.settingsRequests[1](nil)
            wait(newCompletion)
            precondition(current.recordedEvents == [36, 20, 23], "startup stages missing")
            let oldEvents = old.recordedEvents
            provider.settingsRequests[0](delayedError ? ProfileStore.failure("late") : nil)
            wait(oldCompletion)
            precondition(!current.stopped, "stale callback stopped the replacement")
            precondition(old.recordedEvents == oldEvents && current.recordedEvents == [36, 20, 23], "stale callback polluted diagnostics")
            provider.memoryPressure(ownedBy:old,level:2)
            provider.memoryPressure(ownedBy:current,level:1)
            wait(current.pressureReceived)
            precondition(old.pressureLevels.isEmpty && current.pressureLevels.contains(1),"pressure callback crossed core lifetime")
            let duplicate = DispatchSemaphore(value: 0)
            provider.startTunnel(options: nil) { error in precondition(error != nil); duplicate.signal() }
            wait(duplicate)
            precondition(!current.stopped, "duplicate start stopped the active core")
            provider.stopTunnel(with: .userInitiated) { stopped.signal() }
            wait(stopped)
        }
        Core.invalidSettings = true
        let provider = PacketTunnelProvider()
        let failed = DispatchSemaphore(value: 0)
        provider.startTunnel(options: nil) { error in precondition(error != nil); failed.signal() }
        wait(failed)
        precondition(Core.created.last!.stopped)
        precondition(Core.created.last!.recordedEvents == [36, 21], "settings failure was not logged")
        print("Provider lifecycle: stale success/error, repeated start, stop and settings failure passed")
    }
}
