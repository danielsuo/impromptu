import AVFoundation
import Foundation
import ImpromptuIOSCore
import UIKit

/// Just-in-time `AVCaptureSession` QR code scanner for `impromptu://pair?v=1&...`
/// and unified `https://.../pair#code=...` pairing URIs.
/// Never exchanges a pairing code directly; returns the scanned URI to Zone A for mandatory
/// exact-origin user confirmation.
final class QRScannerViewController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    private let session = AVCaptureSession()
    private let sessionQueue = DispatchQueue(label: "is.suo.impromptu.qr-scanner")
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private let statusLabel = UILabel()
    private let settingsButton = UIButton(type: .system)
    private var completion: ((String?) -> Void)?
    private var finished = false

    init(completion: @escaping (String?) -> Void) {
        self.completion = completion
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .fullScreen
    }

    required init?(coder: NSCoder) {
        nil
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        configureChrome()
        requestCameraAccessIfNeeded()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        stopSession()
    }

    private func configureChrome() {
        let cancelButton = UIButton(type: .system)
        var cancelConfig = UIButton.Configuration.filled()
        cancelConfig.title = "Cancel"
        cancelConfig.baseBackgroundColor = UIColor.black.withAlphaComponent(0.65)
        cancelConfig.baseForegroundColor = .white
        cancelConfig.cornerStyle = .capsule
        cancelButton.configuration = cancelConfig
        cancelButton.translatesAutoresizingMaskIntoConstraints = false
        cancelButton.addTarget(self, action: #selector(didTapCancel), for: .touchUpInside)

        let reticle = UIView()
        reticle.translatesAutoresizingMaskIntoConstraints = false
        reticle.layer.borderColor = UIColor.white.withAlphaComponent(0.85).cgColor
        reticle.layer.borderWidth = 2
        reticle.layer.cornerRadius = 18
        reticle.isUserInteractionEnabled = false

        statusLabel.translatesAutoresizingMaskIntoConstraints = false
        statusLabel.textColor = .white
        statusLabel.font = .preferredFont(forTextStyle: .callout)
        statusLabel.textAlignment = .center
        statusLabel.numberOfLines = 0
        statusLabel.text = "Point the camera at an Impromptu pairing QR code."

        var settingsConfig = UIButton.Configuration.borderedProminent()
        settingsConfig.title = "Open Settings"
        settingsConfig.cornerStyle = .capsule
        settingsButton.configuration = settingsConfig
        settingsButton.translatesAutoresizingMaskIntoConstraints = false
        settingsButton.isHidden = true
        settingsButton.addTarget(self, action: #selector(didTapSettings), for: .touchUpInside)

        view.addSubview(reticle)
        view.addSubview(cancelButton)
        view.addSubview(statusLabel)
        view.addSubview(settingsButton)

        let guide = view.safeAreaLayoutGuide
        NSLayoutConstraint.activate([
            cancelButton.topAnchor.constraint(equalTo: guide.topAnchor, constant: 12),
            cancelButton.leadingAnchor.constraint(equalTo: guide.leadingAnchor, constant: 16),
            cancelButton.heightAnchor.constraint(greaterThanOrEqualToConstant: 44),

            reticle.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            reticle.centerYAnchor.constraint(equalTo: view.centerYAnchor, constant: -16),
            reticle.widthAnchor.constraint(equalToConstant: 240),
            reticle.heightAnchor.constraint(equalToConstant: 240),

            statusLabel.topAnchor.constraint(equalTo: reticle.bottomAnchor, constant: 24),
            statusLabel.leadingAnchor.constraint(equalTo: guide.leadingAnchor, constant: 24),
            statusLabel.trailingAnchor.constraint(equalTo: guide.trailingAnchor, constant: -24),

            settingsButton.topAnchor.constraint(equalTo: statusLabel.bottomAnchor, constant: 16),
            settingsButton.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            settingsButton.heightAnchor.constraint(greaterThanOrEqualToConstant: 44),
        ])
    }

    private func requestCameraAccessIfNeeded() {
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized:
            configureAndStartSession()
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { [weak self] granted in
                DispatchQueue.main.async {
                    if granted {
                        self?.configureAndStartSession()
                    } else {
                        self?.showUnavailable(
                            "Camera access is required to scan a pairing QR code. You can also enter the 8-character code manually.",
                            showSettings: true
                        )
                    }
                }
            }
        case .denied, .restricted:
            showUnavailable(
                "Camera access is disabled. Enable it in Settings or enter the 8-character pairing code manually.",
                showSettings: true
            )
        @unknown default:
            showUnavailable("Camera is unavailable on this device.", showSettings: false)
        }
    }

    private func configureAndStartSession() {
        let preview = AVCaptureVideoPreviewLayer(session: session)
        preview.videoGravity = .resizeAspectFill
        preview.frame = view.bounds
        view.layer.insertSublayer(preview, at: 0)
        self.previewLayer = preview

        sessionQueue.async { [weak self] in
            guard let self else { return }
            self.session.beginConfiguration()
            guard let device = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: device),
                  self.session.canAddInput(input) else {
                self.session.commitConfiguration()
                DispatchQueue.main.async {
                    self.showUnavailable(
                        "No camera is available on this device. Enter the server URL and 8-character code instead.",
                        showSettings: false
                    )
                }
                return
            }
            self.session.addInput(input)

            let output = AVCaptureMetadataOutput()
            guard self.session.canAddOutput(output) else {
                self.session.commitConfiguration()
                DispatchQueue.main.async {
                    self.showUnavailable("Unable to initialize QR code reader.", showSettings: false)
                }
                return
            }
            self.session.addOutput(output)
            guard output.availableMetadataObjectTypes.contains(.qr) else {
                self.session.commitConfiguration()
                DispatchQueue.main.async {
                    self.showUnavailable("QR scanning is not supported by this camera.", showSettings: false)
                }
                return
            }
            output.setMetadataObjectsDelegate(self, queue: .main)
            output.metadataObjectTypes = [.qr]
            self.session.commitConfiguration()
            self.session.startRunning()
        }
    }

    private func stopSession() {
        sessionQueue.async { [session] in
            if session.isRunning {
                session.stopRunning()
            }
        }
    }

    private func showUnavailable(_ message: String, showSettings: Bool) {
        statusLabel.text = message
        settingsButton.isHidden = !showSettings
    }

    func metadataOutput(
        _ output: AVCaptureMetadataOutput,
        didOutput metadataObjects: [AVMetadataObject],
        from connection: AVCaptureConnection
    ) {
        guard !finished else { return }
        for object in metadataObjects {
            guard let readable = object as? AVMetadataMachineReadableCodeObject,
                  readable.type == .qr,
                  let raw = readable.stringValue else {
                continue
            }
            if case .pair = try? ImpromptuURI.parse(raw) {
                UINotificationFeedbackGenerator().notificationOccurred(.success)
                finish(with: raw)
                return
            } else {
                statusLabel.text = "That QR code is not a valid Impromptu pairing code."
            }
        }
    }

    @objc private func didTapCancel() {
        finish(with: nil)
    }

    @objc private func didTapSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url)
    }

    private func finish(with uri: String?) {
        guard !finished else { return }
        finished = true
        stopSession()
        let cb = completion
        completion = nil
        dismiss(animated: true) {
            cb?(uri)
        }
    }
}
