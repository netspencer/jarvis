import EventKit
import SwiftUI

@MainActor final class Source: ObservableObject {
    static let kind = "calendar", title = "Jarvis Calendar", interval = 120
    static let prompt = "Choose calendars…"
    static let info = "macOS requires Full Access to read calendars. Jarvis only reads the calendars you select. It shares titles, times and calendar identifiers for today and tomorrow."
    @Published var message = "For Google, add the account in Calendar → Settings → Accounts first."
    @Published var choices = [Choice]()
    private let store = EKEventStore()

    func request() {
        Task {
            guard (try? await store.requestFullAccessToEvents()) == true else {
                choices = []
                message = "Allow Calendar access in System Settings → Privacy & Security."
                return
            }
            choices = store.calendars(for: .event).map {
                Choice(id: $0.calendarIdentifier, label: $0.source.title + " · " + $0.title)
            }.sorted { $0.label < $1.label }
            message = choices.isEmpty ? "No calendars found. Check Calendar on this Mac." : "Select the calendars to share."
        }
    }

    func read(_ selected: Set<String>) async throws -> [String: Any] {
        guard EKEventStore.authorizationStatus(for: .event) == .fullAccess,
              !selected.isEmpty else { throw SourceError.selection }
        let calendars = selected.compactMap { store.calendar(withIdentifier: $0) }
        guard calendars.count == selected.count else { throw SourceError.selection }
        let now = Date()
        let calendar = Calendar.current
        let start = calendar.startOfDay(for: now)
        let end = calendar.date(byAdding: .day, value: 2, to: start)!
        let query = store.predicateForEvents(withStart: start, end: end, calendars: calendars)
        let events = store.events(matching: query)
            .filter { selected.contains($0.calendar.calendarIdentifier) && $0.status != .canceled }
            .sorted { $0.startDate < $1.startDate }
        let formatter = DateIntervalFormatter()
        formatter.timeStyle = .short
        let items: [[String: Any]] = events.prefix(100).map { event in
            let begin = event.startDate!, finish = event.endDate!
            let title = (event.title ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            let day = max(begin, start).formatted(.dateTime.weekday(.wide).month().day())
            formatter.dateStyle = calendar.isDate(begin, inSameDayAs: finish) ? .none : .short
            let times = formatter.string(from: begin, to: finish)
            return ["name": title.isEmpty ? "Untitled" : String(title.prefix(160)),
                    "day": day, "allDay": event.isAllDay, "time": times,
                    "calendar": event.calendar.title, "source": event.calendar.calendarIdentifier,
                    "uid": event.calendarItemExternalIdentifier ?? event.calendarItemIdentifier,
                    "instance": Int((event.occurrenceDate ?? begin).timeIntervalSince1970),
                    "start": Int(begin.timeIntervalSince1970), "end": Int(finish.timeIntervalSince1970)]
        }
        return ["items": items, "observed": Int(now.timeIntervalSince1970),
                "zone": calendar.timeZone.identifier, "partial": events.count > items.count]
    }

    func stop() {}
}
