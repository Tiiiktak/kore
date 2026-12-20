#if os(macOS)
import Foundation
import KoreProtocol

extension WorkspaceModel {
    /// Rename Pane: sets the block's custom title with the daemon's
    /// `POST /api/v2/blocks/title`. An empty title restores the default
    /// title (Rex's "Restore Default Title").
    ///
    /// `KoreResources` has no wrapper for this route and the model's own
    /// client is private, so this builds a client from the connection's
    /// address and token.
    func renameBlock(_ id: String, title: String) async {
        guard connected, let url = URL(string: address.trimmingCharacters(in: .whitespacesAndNewlines)),
              let endpoint = try? KoreEndpoint(baseURL: url, token: token) else { return }
        let http = KoreHTTPClient(endpoint: endpoint)
        do {
            let body = try JSONSerialization.data(withJSONObject: ["name": id, "title": title, "source": "user"])
            _ = try await http.send(path: "/api/v2/blocks/title", method: "POST", body: body)
            await refresh()
        } catch {
            self.error = error.localizedDescription
        }
    }
}
#endif
