import SwiftUI

@main struct Companion: App {
    var body: some Scene {
        #if targetEnvironment(macCatalyst)
        WindowGroup { ConnectionView() }
        #else
        Window("Jarvis Calendar", id: "calendar") { ConnectionView() }
        #endif
    }
}

struct ConnectionView: View {
    @StateObject private var source = Source()
    @State private var code = ""
    @State private var selected = Set<String>()
    @State private var token = ""
    @State private var busy = false
    @State private var status = ""
    @State private var running: Task<Void, Never>?
    @State private var session = UUID()

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Text(Source.title).font(.largeTitle.bold())
            Text(Source.info).foregroundStyle(.secondary)
            if token.isEmpty {
                Button(Source.prompt) { selected.removeAll(); source.request() }
                    .disabled(busy)
                Text(source.message).font(.callout)
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        ForEach(source.choices, id: \.id) { choice in
                            Toggle(choice.label, isOn: Binding(get: { selected.contains(choice.id) },
                                set: { on in
                                    if on {
                                        if Source.kind == "home" { selected.removeAll() }
                                        selected.insert(choice.id)
                                    } else { selected.remove(choice.id) }
                                }))
                        }
                    }.frame(maxWidth: .infinity, alignment: .leading)
                }.disabled(busy)
                SecureField("One-time code from Home connections", text: $code)
                    .textFieldStyle(.roundedBorder).disabled(busy)
                Button("Share selection with paired browser") { connect() }
                    .buttonStyle(.borderedProminent)
                    .disabled(busy || selected.isEmpty || code.trimmingCharacters(in: .whitespacesAndNewlines).count != 64)
            } else {
                Text("Keep this app open. You can minimize the window. Disconnect in Jarvis before pairing again.")
                Button("Stop sharing") { stop() }
            }
            Text(status).foregroundStyle(.secondary)
            Spacer()
        }
        .padding(30).frame(minWidth: 390, idealWidth: 500, minHeight: 500, idealHeight: 560)
        .onDisappear { stop() }
    }

    private func stop() {
        session = UUID()
        running?.cancel()
        source.stop()
        busy = false
        let key = token
        token = ""
        code = ""
        if !key.isEmpty {
            status = "Stopped. If Jarvis is offline, the last reading will expire automatically."
            Task { _ = try? await Publisher.send("stop", kind: Source.kind, key: key) }
        }
    }

    private func connect() {
        busy = true
        status = "Connecting…"
        let current = session
        running = Task { @MainActor in
            do {
                let key = try await Publisher.send("claim", kind: Source.kind,
                    key: code.trimmingCharacters(in: .whitespacesAndNewlines))
                guard current == session else { return }
                code = ""
                token = key
                while !Task.isCancelled && current == session {
                    do {
                        let snapshot = try await source.read(selected)
                        guard current == session else { return }
                        _ = try await Publisher.send("publish", kind: Source.kind, key: key, payload: snapshot)
                        guard current == session else { return }
                        status = "Last sent at " + Date.now.formatted(date: .omitted, time: .standard)
                    } catch Publisher.Failure.denied { throw Publisher.Failure.denied }
                    catch SourceError.selection {
                        stop()
                        status = "Selection unavailable. Check permissions and pair again."
                        return
                    } catch {
                        guard current == session else { return }
                        status = "Couldn’t refresh. Retrying automatically."
                    }
                    try await Task.sleep(for: .seconds(Source.interval))
                }
            } catch {
                guard current == session else { return }
                stop()
                status = "Check Jarvis and get a new pairing code."
            }
        }
    }
}

struct Choice { let id, label: String }
enum SourceError: Error { case selection }
