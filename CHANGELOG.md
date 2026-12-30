# Changelog

All notable changes are listed here. The format follows Keep a Changelog, the
versions follow Semantic Versioning. Versions below 1.0.0 may change settings.

## [Unreleased]

## [0.1.2] - 2026-12-30

### Changed
- Default web port 8220 (8210 is taken on the platform).
- Sender `master_enable` false removes the flow, true creates it again with the same id.
- Playback: default delay 480 samples, raised per source to twice its commit hint plus 48; a flow
  that is gone or silent for a second is opened again by itself.
- `/readyz` is 200 once the flows exist and the registry was reached once; card, clock and current
  registration only in the text and metrics. `/livez` allows 10 s and names the thread.
- The flow id contains the channel count (**the ids of existing flows change**); flows left behind by
  a crash are removed at the start.
- A foreign output domain stops the start with exit 78 and nothing is written.
- Metrics `build_info` and `rt_active`.

## [0.1.1] - 2026-12-29

First release with capture, NMOS and playback (the tag v0.1.0 was set before the version was
bumped and has no image). Not measured on hardware yet.

### Added
- Playback (M3): MXL flows to the card. NMOS receivers (IS-05 activation opens the flow, also
  for a flow that appears later and for saved connections), reader thread on the TAI grid,
  drift servo toward the card, card thread with priming and underrun handling, new setting
  `PLAYBACK_DELAY_SAMPLES`, metrics `source_misses_total` and `sources_connected`. Not yet measured
  on hardware.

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
