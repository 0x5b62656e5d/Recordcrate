import SwiftUI

struct ContentView: View {
    let driverStatus: DriverStatus

    var body: some View {
        VStack(spacing: 8) {
            Text("Recordcrate")
                .font(.largeTitle)
            Text(driverStatus.text)
                .foregroundStyle(.secondary)
        }
        .frame(minWidth: 480, minHeight: 320)
    }
}

#Preview {
    ContentView(driverStatus: DriverStatus())
}
