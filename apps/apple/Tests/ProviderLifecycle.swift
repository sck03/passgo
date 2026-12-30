import Foundation
@main struct ProviderLifecycle {
    static func wait(_ semaphore: DispatchSemaphore) {
        precondition(semaphore.wait(timeout: .now() + 3) == .success, "callback timed out")
    }
    static func main() {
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
