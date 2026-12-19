import SwiftUI
import AVFoundation
import Vision
import ImageIO
#if os(iOS)
import UIKit
#else
import AppKit
#endif

enum QrImage {
    static func read(_ url: URL) throws -> String {
        let data = try ProfileAPI.read(url, limit: 8388608)
        guard let source = CGImageSourceCreateWithData(data as CFData, [kCGImageSourceShouldCache: false] as CFDictionary),
              let image = CGImageSourceCreateThumbnailAtIndex(source, 0, [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: 1024, kCGImageSourceCreateThumbnailWithTransform: true] as CFDictionary)
        else { throw ProfileStore.failure("无法读取二维码图片") }
        let request = VNDetectBarcodesRequest(); request.symbologies = [.qr]
        try VNImageRequestHandler(cgImage: image).perform([request])
        let urls = Set((request.results ?? []).compactMap { $0.payloadStringValue }.filter(valid))
        guard urls.count == 1, let text = urls.first else { throw ProfileStore.failure("未识别到唯一有效 HTTPS 二维码") }
        return text
    }
    static func valid(_ value: String) -> Bool {
        guard value.utf8.count <= 4096, let url = URLComponents(string: value) else { return false }
        let allowedFragment = url.fragment.map { fragment in
            fragment.hasPrefix("pin-sha256=") && fragment.count == 76 &&
                fragment.dropFirst(12).allSatisfy { "0123456789abcdefABCDEF".contains($0) }
        } ?? true
        return url.scheme?.lowercased() == "https" && url.host != nil && url.user == nil && url.password == nil && allowedFragment
    }
}

final class CameraScanner: NSObject, ObservableObject, AVCaptureMetadataOutputObjectsDelegate {
    let session = AVCaptureSession()
    @Published var status = "对准一个 HTTPS 二维码；识别后仍需确认下载。"
    var found: (String) -> Void = { _ in }
    private let queue = DispatchQueue(label: "org.passgo.qr")
    private var wanted = false, configured = false, delivered = false
    func start() {
        queue.async {
            self.wanted = true
            switch AVCaptureDevice.authorizationStatus(for: .video) {
            case .authorized: self.run()
            case .notDetermined: AVCaptureDevice.requestAccess(for: .video) { granted in self.queue.async { if granted { self.run() } else { self.failed() } } }
            default: self.failed()
            }
        }
    }
    func stop() { queue.async { self.wanted = false; self.session.stopRunning() } }
    private func failed() { DispatchQueue.main.async { self.status = "摄像头不可用或未授权；可导入图片或粘贴 URL。" } }
    private func run() {
        guard wanted, !delivered else { return }
        if !configured {
            session.beginConfiguration()
            session.sessionPreset = .vga640x480
            guard let device = AVCaptureDevice.default(for: .video), let input = try? AVCaptureDeviceInput(device: device), session.canAddInput(input) else { session.commitConfiguration(); failed(); return }
            session.addInput(input)
            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else { session.removeInput(input); session.commitConfiguration(); failed(); return }
            session.addOutput(output)
            guard output.availableMetadataObjectTypes.contains(.qr) else { session.removeOutput(output); session.removeInput(input); session.commitConfiguration(); failed(); return }
            output.metadataObjectTypes = [.qr]; output.setMetadataObjectsDelegate(self, queue: queue)
            session.commitConfiguration(); configured = true
        }
        if !session.isRunning { session.startRunning() }
    }
    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject], from connection: AVCaptureConnection) {
        guard wanted, !delivered else { return }
        let urls = Set(metadataObjects.compactMap { ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }.filter(QrImage.valid))
        guard urls.count == 1, let text = urls.first else { return }
        delivered = true; session.stopRunning()
        DispatchQueue.main.async { self.found(text) }
    }
}
#if os(iOS)
private final class PreviewHost: UIView {
    override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
    var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
}
private struct CameraPreview: UIViewRepresentable {
    let session: AVCaptureSession
    func makeUIView(context: Context) -> PreviewHost { let v = PreviewHost(); v.preview.session = session; v.preview.videoGravity = .resizeAspectFill; return v }
    func updateUIView(_ view: PreviewHost, context: Context) {}
}
#else
private final class PreviewHost: NSView {
    let preview = AVCaptureVideoPreviewLayer()
    override init(frame frameRect: NSRect) { super.init(frame: frameRect); wantsLayer = true; layer = preview }
    required init?(coder: NSCoder) { nil }
    override func layout() { super.layout(); preview.frame = bounds }
}
private struct CameraPreview: NSViewRepresentable {
    let session: AVCaptureSession
    func makeNSView(context: Context) -> PreviewHost { let v = PreviewHost(); v.preview.session = session; v.preview.videoGravity = .resizeAspectFill; return v }
    func updateNSView(_ view: PreviewHost, context: Context) {}
}
#endif
struct QrScanner: View {
    @StateObject private var camera = CameraScanner()
    @Environment(\.scenePhase) private var phase
    let found: (String) -> Void
    let close: () -> Void
    var body: some View {
        VStack(spacing: 16) {
            Text("摄像头扫码").font(.headline)
            CameraPreview(session: camera.session).frame(minWidth: 280, minHeight: 300)
            Text(camera.status)
            Button("关闭摄像头", action: close)
        }.padding()
            .onAppear { camera.found = found; camera.start() }
            .onDisappear { camera.stop() }
            .onChange(of: phase) { value in if value == .active { camera.start() } else { camera.stop() } }
    }
}
