# Changelog

All notable changes to Waystone will be documented in this file.

## [0.1.8] - 2026-12-29

### Added
- Shared `id-client` crate supporting end-to-end encrypted account sync (PKCE OAuth browser sign-in, RFC 8628 device code / QR sign-in, Recovery Key login & vault unlock, active session management, and offline-first pure-local mode).
- Desktop `waystone/default` sync integration (`client-desktop`):
  - Syncs pairing endpoint, TURN address, relay TLS fingerprint, trusted device public keys, saved port-forward rules, and stream presets (`codec`, `width`, `height`, `fps`, `audio`, `maxBitrateBps`).
  - Keeps local Ed25519 device signing keys and per-machine names strictly local-only.
  - Registers `waystone://account/connect?server=<url>` deep link handling (`Info.plist` + runtime opener).
  - Adds a monochrome Account & Sync modal and persisted bitrate preset selector without status indicator dots.

### Changed
- Status indicators: removed the colored LED / status dots from the desktop app (pool status, machine header, stream telemetry, HUD handle, port-forward rows), the iOS and Android stream HUDs (telemetry overlay, floating ball, control panel), and deleted the now-unused dot styles and Android path state. The adjacent status text (ONLINE / LAN / RELAY / READY) still carries the state.
