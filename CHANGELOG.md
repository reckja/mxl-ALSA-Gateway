# Changelog

All notable changes are listed here. The format follows Keep a Changelog, the
versions follow Semantic Versioning. Versions below 1.0.0 may change settings.

## [Unreleased]

## [0.1.0-rc.1] - 2026-12-22

First pre-release for hardware tests: capture only, not measured on hardware yet.

### Added
- Project skeleton: specification, implementation plan, CI, container image and
  release workflow, deployment examples.
- Settings from the environment and an optional JSON file (exit code 78 on error).
- Sample format conversion between ALSA interleaved integers and MXL planar `f32`.
- Drift servo and block stretching for the clock difference between card and platform.
- Port layout from `CHANNEL_GROUPS`.
- NMOS (M2): node with one Sender per capture port (IS-04, IS-05, registration), saved IS-05
  state, `/readyz` waits for the registry.
- Capture path (M1): ALSA card thread, lock-free FIFO, writer thread on the TAI grid with
  drift servo, one MXL flow per `CHANNEL_GROUPS` entry, own output domain, `/livez`,
  `/readyz`, `/metrics`, clean shutdown. Not yet measured on hardware.
- Cross-checks between settings; servo anti-windup and resync request.
