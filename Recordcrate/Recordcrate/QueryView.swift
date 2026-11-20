import SwiftUI

struct QueryView: View {
    let tab: QueryTab

    var body: some View {
        EditorView(editor: tab.editor)
            .id(tab.id)
    }
}
