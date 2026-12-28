// The only network operation in the Apple adapters is a write to local Jarvis.
import Foundation

private final class LocalOnly: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

enum Publisher {
    enum Failure: Error { case denied, unavailable }
    static let session: URLSession = {
        let c = URLSessionConfiguration.ephemeral
        c.httpCookieStorage = nil
        c.urlCredentialStorage = nil
        c.urlCache = nil
        c.timeoutIntervalForResource = 8
        c.connectionProxyDictionary = [:]
        return URLSession(configuration: c, delegate: LocalOnly(), delegateQueue: nil)
    }()

    static func send(_ operation: String, kind: String, key: String,
                     payload: [String: Any] = [:]) async throws -> String {
        #if JARVIS_TEST
        let port = 19891
        #else
        let port = 8797
        #endif
        let url = URL(string: "http://127.0.0.1:\(port)/api/source/" + operation)!
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("Bearer " + key, forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        var body = payload
        body["kind"] = kind
        request.httpBody = try JSONSerialization.data(withJSONObject: body)
        let (data, response) = try await session.data(for: request)
        let status = (response as? HTTPURLResponse)?.statusCode
        if status == 401 { throw Failure.denied }
        guard status == 200, let reply = try JSONSerialization.jsonObject(with: data) as? [String: Any]
            else { throw Failure.unavailable }
        if operation == "claim" {
            guard let token = reply["token"] as? String, token.count == 64 else { throw Failure.unavailable }
            return token
        }
        return ""
    }
}
