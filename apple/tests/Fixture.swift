// Compile only against the isolated Playwright household, never the home listener.
#if JARVIS_TEST
import Foundation

@main struct Fixture {
    static func main() async throws {
        let key = try await Publisher.send("claim", kind: "home", key: readLine()!)
        let now = Int(Date.now.timeIntervalSince1970)
        _ = try await Publisher.send("publish", kind: "home", key: key, payload: [
            "observed": now, "items": [["service":"lock","state":"locked","name":"Example fixture"]]
        ])
        print("Published")
        fflush(stdout)
        _ = readLine()
        _ = try await Publisher.send("stop", kind: "home", key: key)
    }
}
#endif
