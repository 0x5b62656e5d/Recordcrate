import AppKit
import RecordcrateKit

extension Workspace {
    func canPerform(_ command: AppCommand) -> Bool {
        switch command {
        case .openQuickly, .commandPalette, .newConnection, .closeTab, .reload: true
        case .editConnection: selection != nil
        case .disconnect: target.map { isOpen($0.connection) } == true
        case .newQueryTab: canQuery
        case .previousTab, .nextTab: tabs.count > 1
        case .runStatement, .runAll: activeQuery?.isRunning == false
        case .stop: activeQuery?.isRunning == true
        case .explain: activeQuery.map { !$0.isRunning && $0.engine.has(.explain) } == true
        case .analyze: activeQuery.map { !$0.isRunning && $0.engine.has(.analyze) } == true
        case .formatQuery: activeQuery.map { SQLFormatter(lexer: $0.editor.lexer).isAvailable } == true
        case .showFavorites, .showHistory: activeQuery != nil
        case .saveChanges, .previewSQL, .discardChanges: hasPendingChanges
        case .duplicateRow: !editableRows.isEmpty
        case .deleteRow: !editableRows.isEmpty && activeBrowse?.isGridFocused == true
        case .toggleInspector: activeStructure == nil
        case .import: canImport
        case .export: canExport
        case .createTable: target.map { isOpen($0.connection) && has($0.connection, .alter) && connection($0.connection)?.safeMode != .readOnly } == true
        case .showRelationships: target.map { isOpen($0.connection) && has($0.connection, .graph) } == true
        case .zoomIn, .zoomOut, .zoomToFit: activeGraph != nil
        }
    }

    func perform(_ command: AppCommand) {
        switch command {
        case .openQuickly: palette = palette == .quickly ? nil : .quickly
        case .commandPalette: palette = palette == .commands ? nil : .commands
        case .newConnection: newConnection()
        case .editConnection: if let id = selection?.connection { edit(id) }
        case .disconnect: if let id = target?.connection { disconnect(id) }
        case .reload: reloadCurrent()
        case .newQueryTab: newQuery()
        case .closeTab: if let active { close(active) } else { NSApp.keyWindow?.performClose(nil) }
        case .previousTab: selectTab(offset: -1)
        case .nextTab: selectTab(offset: 1)
        case .runStatement: activeQuery?.runCurrent()
        case .runAll: activeQuery?.runAll()
        case .stop: activeQuery?.stop()
        case .explain: activeQuery?.explain()
        case .analyze: activeQuery?.explain(analyze: true)
        case .formatQuery: activeQuery?.editor.format()
        case .showFavorites: activeQuery?.popover = .favorites
        case .showHistory: activeQuery?.popover = .history
        case .saveChanges: if let activeStructure { activeStructure.commit() } else { activeBrowse?.commit() }
        case .previewSQL: if let activeStructure { activeStructure.showPreview() } else { activeBrowse?.showPreview() }
        case .discardChanges: if let activeStructure { activeStructure.discard() } else { activeBrowse?.discard() }
        case .duplicateRow: activeBrowse?.duplicate(editableRows)
        case .deleteRow: activeBrowse?.delete(editableRows)
        case .toggleInspector: showsInspector.toggle()
        case .import: startImport()
        case .export: export()
        case .createTable: if let target { createTable(in: .database(target.connection, target.database)) }
        case .showRelationships: if let target { showGraph(.database(target.connection, target.database)) }
        case .zoomIn: activeGraph?.view?.zoom(by: 1.25)
        case .zoomOut: activeGraph?.view?.zoom(by: 0.8)
        case .zoomToFit: activeGraph?.view?.fit()
        }
    }

    private var canImport: Bool {
        guard let target, isOpen(target.connection), connection(target.connection)?.safeMode != .readOnly else { return false }
        return has(target.connection, .import) || has(target.connection, .execute) && !has(target.connection, .keys)
    }

    private var hasPendingChanges: Bool {
        if let activeStructure { return activeStructure.changeCount > 0 && !activeStructure.isSaving }
        return activeBrowse.map { $0.changeCount > 0 && !$0.isSaving } ?? false
    }

    private var editableRows: IndexSet {
        guard let activeBrowse, activeBrowse.isEditable, activeBrowse.mode != .structure else { return [] }
        return activeBrowse.selection
    }
}
