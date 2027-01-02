# Changelog

All notable changes are listed here. The format follows Keep a Changelog, the
versions follow Semantic Versioning. Versions below 1.0.0 may change settings.

## [Unreleased]

### Changed
- Phantom power can always be switched off with `GATEWAY_CONTROLS=rw`, without the phantom setting
  and without a confirmation; switching it on still needs both.
- The controls page shows the preamp first: capture before playback, then gain, phantom, pad, mute.

### Documented
- 8 hour run with `PLAYBACK_DELAY_SAMPLES=144` (README): 18.7 ms, one short underrun with two late blocks.

## [0.1.6] - 2027-01-01

### Added
- Mixer controls of the card (gain, pad, mute, phantom power, whatever ALSA offers) as a small
  web page (`/`) and a REST API (`GET` and `PUT /api/controls`) on the web port.
  `GATEWAY_CONTROLS` (`ro` by default, `rw`, `off`), `GATEWAY_CONTROLS_PHANTOM` (off by default,
  every request must confirm), `GATEWAY_CONTROLS_DEVICE`. Not tested against a real card yet.

## [0.1.5] - 2026-12-31

### Added
- Warning when the card gives another period or buffer than `ALSA_PERIOD_FRAMES` x `ALSA_PERIODS`
  (a USB card often cannot do less than 48 frames); the probe log names the buffer, and the latency
  estimate uses the buffer the card really gave.
- Warning when `FIFO_TARGET_SAMPLES` is below `COMMIT_SAMPLES` plus the period the card really
  gives (capture: gaps in the recording) or below that period (playback).
- Log line with the effective read delay of each connection, and the metric `read_delay_frames`.

### Documented
- Hardware test (USB card, loop cable): 25.6 ms round trip with the defaults, 18.7 ms with
  `PLAYBACK_DELAY_SAMPLES=144`, no xruns or underruns in 10 minutes. For a source on the same host
  that writes blocks of 48 samples, 144 is recommended; the default stays 480.

## [0.1.4] - 2026-12-31

### Fixed
- Playback never started on a USB card (millions of xruns, one core at 100 %): the start threshold
  was one period (1 ms in hand). It is now the buffer less one period; the first periods are silence.
- The brake after xruns did not work when writes and xruns alternate: the count is reset only after
  a second without an xrun.
- The warning "running without real-time priority" appeared although the `rtprio` limit of the
  container allowed `SCHED_FIFO`; now only a thread that really gets none warns.

### Changed
- `ALSA_PERIODS` defaults to 4; playback with fewer than 4 is an invalid setting (exit 78).
- The read delay keeps 1 ms more distance to the end of what the flow keeps.

### Added
- `card_running` in `/readyz` and in the metrics: 0 while the card is not open or keeps failing
  with xruns. `ready` still does not depend on the card.

## [0.1.3] - 2026-12-30

### Changed
- mxl-nmos 0.1.3 with `fixed_sender_ids()`: foreign flow or domain ids of a sender are refused with
  400 already when staging (also scheduled and in bulk). After a restart a sender keeps its
  `master_enable`, also when the flow id changed (channel count, output domain).
- `GATEWAY_CPU_PINNING` is **off by default** and refuses a value other than on/off. Switch it on
  where the container has CPUs of its own.
- Playback: the read delay is limited to what the flow keeps for readers (half its ring) and a
  warning says so once per connection; before, a larger delay opened the flow again every second.
- `latency_estimate_frames` on playback uses the delay of the connected sources.

## [0.1.2] - 2026-12-30

### Added
- CPU pinning (`GATEWAY_CPU_PINNING`, on by default in 0.1.2, off from the next version): card, writer and player threads get their own
  CPUs of the container's mask, everything else the rest. Logged at the start.
- Metrics `latency_estimate_frames` (fixed part plus current FIFO fill, without USB and converter
  delays) and `errors_total{cause=...}`.
- Receivers announce their channel count as a BCP-004-01 constraint.
- Senders refuse an activation with a flow or domain id that is not their own.

### Changed
- Playback resampler is cubic (Catmull-Rom) instead of linear; the error at 10 kHz drops from
  about 15 % to 4.7 %, below 5 kHz it stays under 1 %.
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
