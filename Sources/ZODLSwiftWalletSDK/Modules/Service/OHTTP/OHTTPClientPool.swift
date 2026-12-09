import Foundation

/// The OHTTP clients of one service, by Tor circuit (nil: no Tor). Each keeps its transport, and so its
/// relay connection; the key configuration itself is shared process-wide (`OHTTPKeyCache`). A circuit's
/// client is made once: concurrent first calls wait for the one creation under way.
actor OHTTPClientPool {
    private var clients: [String: OHTTPGRPCClient] = [:]
    private var creations: [String: Task<OHTTPGRPCClient, Error>] = [:]

    /// The client of `circuit`, made by `make` when there is none and no creation is under way.
    func client(
        for circuit: String?,
        make: @escaping @Sendable () async throws -> OHTTPGRPCClient
    ) async throws -> OHTTPGRPCClient {
        let key = circuit ?? ""
        if let existing = clients[key] {
            return existing
        }
        if let running = creations[key] {
            return try await running.value
        }
        let creation = Task { try await make() }
        creations[key] = creation
        defer { creations[key] = nil }
        let client = try await creation.value
        clients[key] = client
        return client
    }
}
