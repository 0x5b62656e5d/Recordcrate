import AppKit
import SwiftUI

struct EngineIcon: View {
    let engine: String

    var body: some View {
        if NSImage(named: engine) != nil {
            Image(engine)
                .resizable()
                .scaledToFit()
        } else {
            Image(systemName: "cylinder")
                .resizable()
                .scaledToFit()
        }
    }
}
