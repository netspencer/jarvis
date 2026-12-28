import HomeKit
import SwiftUI

@MainActor final class Source: NSObject, ObservableObject, HMHomeManagerDelegate, HMAccessoryDelegate {
    static let kind = "home", title = "Jarvis Home", interval = 15
    static let prompt = "Choose a home…"
    static let info = "Share lock readings and doorbell events from one Apple Home. No camera access, door commands or new accessory pairing."
    @Published var message = "Use the Apple account that already has access to the home."
    @Published var choices = [Choice]()
    private var manager: HMHomeManager?
    private var subscriptions = [UUID: HMCharacteristic]()
    private var rings = [UUID: Int]()

    func request() {
        if let manager { homeManagerDidUpdateHomes(manager); return }
        message = "Waiting for Apple Home…"
        manager = HMHomeManager()
        manager?.delegate = self
    }

    nonisolated func homeManagerDidUpdateHomes(_ manager: HMHomeManager) {
        Task { @MainActor in self.updateChoices(manager) }
    }

    private func updateChoices(_ manager: HMHomeManager) {
        choices = manager.homes.map { Choice(id: $0.uniqueIdentifier.uuidString, label: $0.name) }
        message = choices.isEmpty ? "No homes available. Check Home access in Privacy & Security." : "Select one home."
    }

    nonisolated func homeManager(_ manager: HMHomeManager, didUpdate status: HMHomeManagerAuthorizationStatus) {
        Task { @MainActor in
            if status.contains(.authorized) { updateChoices(manager) }
            else {
                choices = []
                message = "Check Home access in Privacy & Security."
            }
        }
    }

    nonisolated func accessory(_ accessory: HMAccessory, service: HMService, didUpdateValueFor characteristic: HMCharacteristic) {
        Task { @MainActor in recordRing(service, characteristic) }
    }

    private func recordRing(_ service: HMService, _ characteristic: HMCharacteristic) {
        guard service.serviceType == HMServiceTypeDoorbell,
              characteristic.characteristicType == HMCharacteristicTypeInputEvent,
              subscriptions[characteristic.uniqueIdentifier] != nil else { return }
        rings[service.uniqueIdentifier] = Int(Date.now.timeIntervalSince1970)
    }

    func read(_ selected: Set<String>) async throws -> [String: Any] {
        guard let manager, manager.authorizationStatus.contains(.authorized), selected.count == 1,
              let home = manager.homes.first(where: { selected.contains($0.uniqueIdentifier.uuidString) })
        else { throw SourceError.selection }
        let observed = Int(Date.now.timeIntervalSince1970)
        var items = [[String: Any]]()
        for accessory in home.accessories {
            for service in accessory.services {
                try Task.checkCancellation()
                let lock = service.serviceType == HMServiceTypeLockMechanism
                guard lock || service.serviceType == HMServiceTypeDoorbell else { continue }
                var item: [String: Any] = ["name": accessory.name, "room": accessory.room?.name ?? "Unassigned",
                                           "service": lock ? "lock" : "doorbell", "state": "unknown"]
                if lock {
                    if accessory.isReachable, let current = service.characteristics.first(where: {
                        $0.characteristicType == HMCharacteristicTypeCurrentLockMechanismState
                    }) {
                        do {
                            try await current.readValue()
                            if accessory.isReachable, let number = current.value as? NSNumber {
                                switch number.intValue {
                                case HMCharacteristicValueLockMechanismState.secured.rawValue: item["state"] = "locked"
                                case HMCharacteristicValueLockMechanismState.unsecured.rawValue: item["state"] = "unlocked"
                                case HMCharacteristicValueLockMechanismState.jammed.rawValue: item["state"] = "jammed"
                                default: break
                                }
                            }
                        } catch { /* A failed read never inherits the previous bolt position. */ }
                    }
                } else {
                    if accessory.isReachable, let input = service.characteristics.first(where: {
                        $0.characteristicType == HMCharacteristicTypeInputEvent &&
                            $0.properties.contains(HMCharacteristicPropertySupportsEventNotification)
                    }) {
                        accessory.delegate = self
                        if !input.isNotificationEnabled {
                            try? await input.enableNotification(true)
                        }
                        if Task.isCancelled {
                            try? await input.enableNotification(false)
                            throw CancellationError()
                        }
                        if input.isNotificationEnabled {
                            subscriptions[input.uniqueIdentifier] = input
                            item["state"] = "reachable"
                        }
                    }
                    item["ring"] = rings[service.uniqueIdentifier] ?? 0
                }
                items.append(item)
            }
        }
        return ["observed": observed, "items": items]
    }

    func stop() {
        for input in subscriptions.values { input.enableNotification(false) { _ in } }
        subscriptions.removeAll()
        rings.removeAll()
    }
}
