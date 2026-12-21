import CoreGraphics
import EventKit
import Foundation

struct CalendarDTO: Codable {
    let id: String
    let provider: String
    let account: String
    let title: String
    let color_hex: String?
    let read_only: Bool
    let enabled: Bool
}

struct EventDTO: Codable {
    let uid: String
    let event_id: String
    let calendar_id: String
    let calendar_title: String
    let account: String
    let color_hex: String?
    let title: String
    let start_at: String
    let end_at: String
    let all_day: Bool
    let location: String?
    let url: String?
    let notes: String?
    let status: String
}

struct StatusResponse: Codable {
    let permission: String
}

struct FetchResponse: Codable {
    let permission: String
    let calendars: [CalendarDTO]
    let events: [EventDTO]
}

func permissionString() -> String {
    let status = EKEventStore.authorizationStatus(for: .event)
    if #available(macOS 14.0, *) {
        switch status {
        case .fullAccess:
            return "authorized"
        case .writeOnly:
            return "denied"
        case .notDetermined:
            return "not_determined"
        case .denied:
            return "denied"
        case .restricted:
            return "restricted"
        @unknown default:
            return "unknown"
        }
    } else {
        switch status {
        case .authorized:
            return "authorized"
        case .notDetermined:
            return "not_determined"
        case .denied:
            return "denied"
        case .restricted:
            return "restricted"
        default:
            return "unknown"
        }
    }
}

func eventStatusString(_ status: EKEventStatus) -> String {
    switch status {
    case .tentative:
        return "tentative"
    case .canceled:
        return "canceled"
    default:
        return "confirmed"
    }
}

func hexColor(_ cgColor: CGColor?) -> String? {
    guard let color = cgColor else { return nil }
    let srgb = CGColorSpace(name: CGColorSpace.sRGB)
    let converted = srgb.flatMap { color.converted(to: $0, intent: .defaultIntent, options: nil) } ?? color
    guard let comps = converted.components, comps.count >= 3 else {
        if let comps = converted.components, comps.count == 2 {
            let v = Int((min(max(comps[0], 0.0), 1.0) * 255.0).rounded())
            return String(format: "#%02X%02X%02X", v, v, v)
        }
        return nil
    }
    let r = Int((min(max(comps[0], 0.0), 1.0) * 255.0).rounded())
    let g = Int((min(max(comps[1], 0.0), 1.0) * 255.0).rounded())
    let b = Int((min(max(comps[2], 0.0), 1.0) * 255.0).rounded())
    return String(format: "#%02X%02X%02X", r, g, b)
}

func parseISO(_ raw: String) -> Date? {
    let fFrac = ISO8601DateFormatter()
    fFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    if let d = fFrac.date(from: raw) {
        return d
    }
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime]
    return f.date(from: raw)
}

func formatISO(_ date: Date) -> String {
    let f = ISO8601DateFormatter()
    f.timeZone = TimeZone(secondsFromGMT: 0)
    f.formatOptions = [.withInternetDateTime]
    return f.string(from: date)
}

func emitJSON<T: Encodable>(_ value: T) {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    guard let data = try? encoder.encode(value),
          let str = String(data: data, encoding: .utf8) else {
        fputs("{\"error\":\"failed to encode json\"}\n", stderr)
        exit(2)
    }
    print(str)
}

let args = CommandLine.arguments
let cmd = args.count > 1 ? args[1] : "status"
let store = EKEventStore()

switch cmd {
case "status":
    emitJSON(StatusResponse(permission: permissionString()))

case "request":
    let current = permissionString()
    if current == "authorized" || current == "denied" || current == "restricted" {
        emitJSON(StatusResponse(permission: current))
        exit(0)
    }
    let sem = DispatchSemaphore(value: 0)
    if #available(macOS 14.0, *) {
        store.requestFullAccessToEvents { _, _ in
            sem.signal()
        }
    } else {
        store.requestAccess(to: .event) { _, _ in
            sem.signal()
        }
    }
    _ = sem.wait(timeout: .now() + 60.0)
    emitJSON(StatusResponse(permission: permissionString()))

case "fetch":
    let perm = permissionString()
    guard perm == "authorized" else {
        emitJSON(FetchResponse(permission: perm, calendars: [], events: []))
        exit(0)
    }
    guard args.count >= 4,
          let fromDate = parseISO(args[2]),
          let toDate = parseISO(args[3]) else {
        fputs("usage: rain-eventkit-helper fetch <from-rfc3339> <to-rfc3339>\n", stderr)
        exit(2)
    }
    let ekCalendars = store.calendars(for: .event)
    let calendars = ekCalendars.map { cal in
        CalendarDTO(
            id: cal.calendarIdentifier,
            provider: "apple_event_kit",
            account: cal.source?.title ?? "Other",
            title: cal.title,
            color_hex: hexColor(cal.cgColor),
            read_only: !cal.allowsContentModifications,
            enabled: true
        )
    }
    let predicate = store.predicateForEvents(withStart: fromDate, end: toDate, calendars: ekCalendars)
    let ekEvents = store.events(matching: predicate)
    let events: [EventDTO] = ekEvents.compactMap { ev in
        guard let startDate = ev.startDate, let endDate = ev.endDate else { return nil }
        let startIso = formatISO(startDate)
        let endIso = formatISO(endDate)
        let rawId = ev.eventIdentifier ?? "\(ev.calendar.calendarIdentifier)-\(ev.title ?? "event")"
        let uid = "\(rawId)@\(startIso)"
        let title = (ev.title ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let location = ev.location.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        let notes = ev.notes.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : $0 }
        return EventDTO(
            uid: uid,
            event_id: rawId,
            calendar_id: ev.calendar.calendarIdentifier,
            calendar_title: ev.calendar.title,
            account: ev.calendar.source?.title ?? "Other",
            color_hex: hexColor(ev.calendar.cgColor),
            title: title.isEmpty ? "Untitled Event" : title,
            start_at: startIso,
            end_at: endIso,
            all_day: ev.isAllDay,
            location: location,
            url: ev.url?.absoluteString,
            notes: notes,
            status: eventStatusString(ev.status)
        )
    }
    emitJSON(FetchResponse(permission: perm, calendars: calendars, events: events))

default:
    fputs("unknown command: \(cmd)\n", stderr)
    exit(2)
}
