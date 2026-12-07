import SwiftUI
import UIKit

struct ContentView: View {
    @AppStorage("pc_host") private var host = "192.168.0.10"
    @AppStorage("use_hevc") private var useHevc = true
    @AppStorage("use_120hz") private var use120Hz = false
    @AppStorage("use_usb") private var useUsbOnly = true
    @AppStorage("use_6dof") private var use6Dof = true
    @State private var inVrMode = false

    var body: some View {
        if inVrMode {
            VrMetalView(
                host: host.trimmingCharacters(in: .whitespacesAndNewlines),
                useHevc: useHevc,
                refreshHz: use120Hz ? 120 : 60,
                useUsbOnly: useUsbOnly,
                use6Dof: use6Dof
            )
            .ignoresSafeArea()
            .statusBarHidden(true)
            .onAppear {
                UIApplication.shared.isIdleTimerDisabled = true
            }
            .onDisappear {
                UIApplication.shared.isIdleTimerDisabled = false
            }
        } else {
            ZStack {
                Color(red: 0.06, green: 0.07, blue: 0.09).ignoresSafeArea()
                VStack(spacing: 12) {
                    Text("PhoneVR")
                        .font(.largeTitle.bold())
                        .foregroundColor(.white)
                    Text("USB + 6DoF Camera SteamVR Client")
                        .font(.subheadline)
                        .foregroundColor(.gray)

                    if !useUsbOnly {
                        TextField("PC IP Address", text: $host)
                            .textFieldStyle(.roundedBorder)
                            .frame(maxWidth: 320)
                            .keyboardType(.numbersAndPunctuation)
                    }

                    HStack(spacing: 20) {
                        Toggle("USB Cable", isOn: $useUsbOnly)
                            .foregroundColor(.white)
                        Toggle("6DoF Camera", isOn: $use6Dof)
                            .foregroundColor(.white)
                    }
                    .frame(maxWidth: 320)

                    HStack(spacing: 20) {
                        Toggle("HEVC", isOn: $useHevc)
                            .foregroundColor(.white)
                        Toggle("120 Hz", isOn: $use120Hz)
                            .foregroundColor(.white)
                    }
                    .frame(maxWidth: 320)

                    Button {
                        if useUsbOnly || !host.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                            inVrMode = true
                        }
                    } label: {
                        Text("Enter VR Mode")
                            .font(.headline)
                            .frame(maxWidth: 320, minHeight: 48)
                    }
                    .buttonStyle(.borderedProminent)
                }
                .padding()
            }
        }
    }
}
