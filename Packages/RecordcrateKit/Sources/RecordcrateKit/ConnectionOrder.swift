import Foundation

// The sidebar shows connections in this array's order. A folder sits where its first connection is.
extension [SavedConnection] {
    public nonisolated func groupedByFolder() -> [SavedConnection] {
        var seen: Set<String> = []
        var grouped: [SavedConnection] = []

        for connection in self {
            guard let folder = connection.folder else {
                grouped.append(connection)
                continue
            }
            if seen.insert(folder).inserted { grouped += filter { $0.folder == folder } }
        }
        return grouped
    }

    /// Puts the connections in a folder, or outside every folder for nil, in front of the anchor.
    /// Without an anchor they go to the end of the folder, stay where they are when the folder is new, or go to the end of the list.
    public nonisolated mutating func move(_ ids: [UUID], to folder: String?, before anchor: UUID? = nil) {
        guard let origin = firstIndex(where: { ids.contains($0.id) }) else { return }
        let moving = filter { ids.contains($0.id) }.map { connection in
            var connection = connection
            connection.folder = folder
            return connection
        }

        removeAll { ids.contains($0.id) }
        let index = anchor.flatMap { anchor in firstIndex { $0.id == anchor } }
            ?? folder.map { folder in lastIndex { $0.folder == folder }.map { $0 + 1 } ?? origin }
            ?? endIndex
        insert(contentsOf: moving, at: index)
        self = groupedByFolder()
    }

    public nonisolated mutating func moveFolder(_ folder: String, before anchor: UUID? = nil) {
        let members = filter { $0.folder == folder }
        guard !members.isEmpty else { return }

        removeAll { $0.folder == folder }
        insert(contentsOf: members, at: anchor.flatMap { anchor in firstIndex { $0.id == anchor } } ?? endIndex)
        self = groupedByFolder()
    }
}
