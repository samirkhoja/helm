# Helm for iPhone

The SwiftUI app for [remote access](../docs/design/remote.md). It needs iOS 26,
and Xcode 26 or later to build.

The network code, the security and the state of the threads are in Rust, in
`crates/helm-remote-client`. Build that first, and again after changing a crate
it uses:

```bash
ios/build-core.sh
```

Then open `ios/HelmRemote.xcodeproj`. To run it on an iPhone, choose your team
under **Signing & Capabilities**. If the bundle identifier is taken, choose
another there.

| | |
|---|---|
| `HelmRemote/Model` | Pairings in the Keychain, signing keys and Face ID, the lock, and what the screens observe |
| `HelmRemote/Views` | The screens. `HomeScreen` has what needs you, what's working and what's done; the others open from there |
| `HelmRemoteCore` | The Rust core as a Swift package. `helm.swift` and the framework are built, and not in git |
| `project.yml` | The project's source. After adding a file or changing a setting, run `xcodegen` in this folder |

## In the Simulator

The Simulator can't scan a code, so copy it in Helm and paste it. Face ID has
to be on: **Features → Face ID → Enrolled**, and **Matching Face** answers each
prompt. The signing keys are ordinary ones there, not the Secure Enclave's.

```bash
xcodebuild test -project ios/HelmRemote.xcodeproj -scheme HelmRemote -destination "platform=iOS Simulator,name=iPhone 17"
```

## The icon

It's drawn by the Mac app's `build/appicon.swift`, from the repository's root:

```bash
swift build/appicon.swift ios/HelmRemote/Assets.xcassets/AppIcon.appiconset/icon.png ios
```

`Logo`, which the app shows on its own screens, is the same picture at 360 pixels:

```bash
sips -Z 360 ios/HelmRemote/Assets.xcassets/AppIcon.appiconset/icon.png --out ios/HelmRemote/Assets.xcassets/Logo.imageset/logo.png
```
