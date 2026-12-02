# Roadmap

Where Tern is going and where help is most useful. Each item has a matching GitHub issue
labelled **help wanted**; comment there before starting something large.

## Platforms

- **Windows port.** The browser core (Servo, egui chrome, Shield, storage) is cross-platform;
  the macOS-only parts are the content-process sandbox (`crates/tern-sandbox`, Seatbelt), the
  bundled GStreamer setup (`crates/tern-media`), window/title-bar integration, and packaging.
  Needed: an AppContainer / restricted-token sandbox, a GStreamer (or Media Foundation) media
  setup, an MSI or MSIX installer, and CI on Windows.
- **Linux port.** Same split: a seccomp-bpf + namespaces sandbox, distro GStreamer, Wayland
  and X11 testing, Flatpak or AppImage packaging.
- **Intel Macs** (x86_64 build and universal DMG) and **notarised releases**.

## Performance and memory

- Smaller display-list updates: Servo re-sends the full display list on most changes; diffing
  or partial updates would cut CPU and allocation churn further.
- Off-main-thread compositor animations for more properties (filter, background colour).
- Content-process memory: measure with the `memory-report` driver command and shrink the
  biggest holders (font caches, image caches, layout boxes).
- Background-tab throttling of timers and `requestAnimationFrame` using Servo's scheduler.
- Startup: lazy-load filter lists and fonts.

## Web compatibility

- YouTube playback (MSE + codec coverage), without bypassing any site protections.
- WebRTC, Web Authentication, geolocation/camera/microphone permissions end to end.
- Screen readers: wire up Servo's AccessKit work.
- IME input and right-to-left text in the browser UI.
- Remaining CSS: container-query CSSOM details, Web Animations gaps.

## Privacy and security

- Certificate revocation for intermediates; OCSP stapling.
- Extension isolation hardening and CSP for extension pages.
- HTTP auth for `fetch()` and saved passwords via the macOS Keychain.

## UI

- Vertical tabs option, tab groups inside workspaces.
- Reader mode, picture-in-picture, a better downloads drawer.
- Translations (localisation of the browser UI).
