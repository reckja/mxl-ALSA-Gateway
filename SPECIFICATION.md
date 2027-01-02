# MXL ALSA Gateway: specification

Status: draft 0.1, 2026-12-22. This document is normative. MUST, SHOULD and MAY
are meant as in RFC 2119. Items marked **Proposal** are the author's proposals
and wait for the owner's decision; they are listed again in
`IMPLEMENTATION_PLAN.md` as numbered deviations.

## 1. Purpose

The gateway connects one local sound card to the MXL platform. The card is a USB
or PCIe audio interface that Linux drives through ALSA. The gateway either

- records from the card and writes the audio to MXL audio flows (**capture**), or
- reads MXL audio flows and plays them on the card (**playback**).

It is the counterpart of the ST 2110 and SRT gateways of the platform for audio
hardware that sits in the media node itself. It is open source (MIT).

Goals, in this order:

1. Audio works in both directions, without clicks and without drift problems.
2. The lowest latency the hardware and MXL allow.
3. It behaves like every other media function of the platform: one container, one
   NMOS node, one MXL domain, configured by environment variables, probes and
   metrics as in the platform contract.

Not goals for the first versions: sample rate conversion, mixing and routing
between channels, control of the preamps (gain, phantom power), AES67, MIDI.

## 2. Instance model

- One instance serves one device in one direction. A function of the platform is
  one pod; the production designer starts one function per device and direction.
  **Proposal (D9):** capture and playback of the same card are two instances.
  A combined mode MAY follow later.
- The instance runs on the node where the card is plugged in. How the device
  reaches the pod is a deployment matter (section 11).
- The channels of the device are cut into **groups** (`CHANNEL_GROUPS`, for
  example `2,2,2,2` or `8`). Each group is one MXL flow and one NMOS port. The
  production designer connects only audio ports with the same channel count, so
  the groups MUST follow from the settings alone.
- The instance owns its output domain (`MXL_OUTPUT_DOMAIN_DIR`) and never writes
  into a foreign domain: when the directory holds another domain id than
  `MXL_OUTPUT_DOMAIN_ID`, the start fails with exit code 78 and writes nothing.
  The flow id contains the channel count, and flows that a crashed instance left
  behind are removed at the start (libmxl garbage collection), so a changed
  `CHANNEL_GROUPS` or `COMMIT_SAMPLES` does not keep the pod restarting.
- A sender follows its `master_enable` (BCP-007-03): while it is false the flow is
  removed, with true it is created again with the same id. The state is kept
  with the other connections and survives a restart.

## 3. Settings

All settings come from environment variables and, optionally, from a JSON file
(`GATEWAY_CONFIG_FILE`) with the same key names. Order: environment, file,
default. Unknown variables are ignored. An invalid value ends the process with
exit code 78 and a message that names the setting. All settings take effect after
a restart.

| Setting | Default | Meaning |
| --- | --- | --- |
| `ALSA_DEVICE` | required | ALSA PCM name, for example `hw:CARD=Example,DEV=0`. A `hw:` device is recommended (no plugin layer, no sample rate conversion). |
| `ALSA_DIRECTION` | required | `capture` or `playback`. |
| `ALSA_CHANNELS` | required | Number of channels of the device in this direction (1 to 256). |
| `ALSA_FORMAT` | `auto` | `auto`, `s16le`, `s24_3le` or `s32le`. |
| `ALSA_PERIOD_FRAMES` | `48` | ALSA period size in frames (8 to 8192). |
| `ALSA_PERIODS` | `4` | Periods in the ALSA buffer (2 to 16; playback at least 4). A playback card starts when the buffer is full but for one period, the first periods are silence. Hardware test: 2 periods gave xruns on a USB card, 4 gave none in an hour. |
| `COMMIT_SAMPLES` | `48` | Samples per MXL commit, also `maxCommitBatchSizeHint` and `maxSyncBatchSizeHint` (1 to 4800). 48 samples are 1 ms. |
| `CHANNEL_GROUPS` | all channels in one group | Channel count of each flow, for example `2,2,4`. Each group has 1 to 64 channels; the sum MUST NOT exceed `ALSA_CHANNELS`. More than 64 channels need this setting. |
| `FIFO_TARGET_SAMPLES` | `COMMIT_SAMPLES + ALSA_PERIOD_FRAMES` | Target fill of the elastic buffer (section 6). |
| `PLAYBACK_DELAY_SAMPLES` | `480` (10 ms) | Playback only: the least delay behind the TAI clock at which the flows are read (`COMMIT_SAMPLES` to 48000). Per source it is raised to twice its `maxCommitBatchSizeHint` plus 48 samples. Limited to half the flow's ring (what MXL lets readers use); a warning is logged once. A source on another host needs more, about 2880 (60 ms). Hardware test with a USB card and a loop cable (round trip MXL, card, cable, card, MXL): 25.6 ms with 480, 18.7 ms with 144, no xruns in 10 minutes; the gateway raises the delay to 240 for a source with blocks of 96. |
| `STATE_DIR` | `/config` | The only directory the gateway writes besides its MXL domain. |
| `WEB_PORT` | `8220` | Port of `/livez`, `/readyz` and `/metrics`. **Proposal (D2).** |
| `NMOS_PORT` | `3362` | Port of the NMOS node (the NMOS WebSocket uses `NMOS_PORT + 1`). **Proposal (D2).** |
| `NMOS_SEED` | value of `ALSA_DEVICE` | Seed of all NMOS ids (UUIDv5). Set it explicitly when the ALSA name can change. |
| `NMOS_LABEL` | `ALSA Gateway` | Label of the NMOS node. |
| `MXL_DOMAIN_SCAN_PATH` | `/Volumes/mxl` | Parent directory of the MXL domains. |
| `MXL_OUTPUT_DOMAIN_ID` | UUIDv5 of the seed | Id of the own output domain. |
| `MXL_OUTPUT_DOMAIN_DIR` | `<scan path>/<id>.mxl-domain` | Directory of the own output domain. |
| `MXL_HISTORY_DURATION_NS` | `200000000` | History of the flows in nanoseconds. |
| `MXL_CLEANUP_ON_EXIT` | `false` | Remove the own output domain on a clean shutdown. |
| `SHUTDOWN_TIMEOUT_S` | `10` | Time allowed for a clean shutdown. |
| `GATEWAY_RT_PRIORITY` | off | `SCHED_FIFO` priority of the audio threads, 1 to 49. |
| `GATEWAY_CPU_PINNING` | off | Card, writer and player threads on their own CPUs of the process mask; other threads on the rest. `on`, `1`, `true`, `yes` enable, `off`, `0`, `false`, `no` disable; anything else is an invalid setting (exit 78). Only with CPUs of the container's own. |

Registry settings (`NMOS_REGISTRY_ADDRESS`, `NMOS_REGISTRY_PORT`,
`NMOS_QUERY_ADDRESS`, `NMOS_QUERY_PORT`, `NMOS_DNS_SD`, `NMOS_HOST_ADDRESS`,
`NMOS_TAGS`) are added with the NMOS milestone and follow the platform contract
(V3 to V5). Names marked **Proposal** need the owner's OK before version 1.0.0.

## 4. Time and MXL facts

Facts about MXL at the pinned commit (`218ddaa0a08c12ffe75fc475ae65aa3d9eef16d7`).
They come from the MXL sources and from the other functions of the platform.

- An audio flow is a ring buffer per channel, planar `float32`, 48 kHz. The
  channel count of a flow never changes; another count is another flow.
- The sample index is the time: `index = TAI time x 48000`. The clock is
  `mxlGetTime()`, the TAI time of the host (PTP-disciplined on the platform).
- `OpenSamples(index, count)` addresses the interval `[index - count, index)`:
  the index is the exclusive end. After the commit the head of the flow equals
  `index`.
- The writer index of one flow MUST only move forward. A step back or an overlap
  with committed data is refused (`INVALID_ARG`). A step forward fills the gap
  with silence.
- A reader gets `TOO_EARLY` when it asks beyond the head and `TOO_LATE` when it
  asks further back than half of the ring (the history).
- The flow is created by `mxlCreateFlowWriter` with a flow definition and an
  options string. `maxCommitBatchSizeHint` and `maxSyncBatchSizeHint` are read
  only when the flow is created. They decide when readers wake up; for the
  lowest latency both equal the commit size.
- The domain directory MUST exist (preferably a tmpfs). `options.json` in the
  domain root holds the history.
- At start the gateway MUST check `CLOCK_TAI - CLOCK_REALTIME` (37 s expected,
  dmf-mxl/mxl#609). On a mismatch it logs an error, reports it in `/readyz` and
  in a metric, and starts anyway.

## 5. Audio path

The audio path has two threads per instance and a lock-free buffer between them.
**Proposal (D8):** the card side and the platform side are decoupled by an
elastic buffer (design "A"). A design without that buffer, where the card's
wake-up commits directly, MAY be measured later as an optimisation.

### 5.1 Capture (card to MXL)

1. The **card thread** waits for the card, reads one period, converts it to
   interleaved `f32` and writes it to the buffer. It never blocks on MXL.
2. The **writer thread** sleeps until the TAI time of the end of each commit
   block, reads the buffer fill, asks the drift servo for a correction of -1, 0
   or +1 sample (section 6), takes `COMMIT_SAMPLES + correction` samples from the
   buffer, stretches them to `COMMIT_SAMPLES` samples and writes them to the
   flow, one commit per block, with the next index.
3. The index of the flow runs in steps of `COMMIT_SAMPLES` only. It never jumps
   because of the drift correction.

### 5.2 Playback (MXL to card)

1. Every receiver (NMOS) offers one MXL audio input with the channel count of its
   group. An IS-05 activation with `master_enable` true and a known `mxl_flow_id`
   makes the gateway open that flow in the named domain. A flow that does not
   exist yet is opened as soon as it appears (retry every 500 ms); the activation
   itself never waits. A flow with another channel count or sample rate is not
   opened (logged once; the gateway keeps trying). `master_enable` false closes the reader. The connections are saved
   and restored at start (section 7).
2. The **player thread** runs on the same TAI grid as the capture writer. In the
   block that ends at index `h` it reads each connected flow at
   `[h - D - COMMIT_SAMPLES, h - D]` (`D` is `PLAYBACK_DELAY_SAMPLES`, or more for a source with big commit blocks, see
   section 3; one sample before and two after are read for the interpolation). A read
   waits at most a quarter of a block.
3. The block is stretched by the drift servo (at most one sample, section 6;
   sign: a buffer that is too full gives one sample less) and put into the
   elastic buffer. A receiver without a flow, or a block that is missing or late,
   is played as silence (`source_misses`). A flow that disappears, or stays silent for a second (a sender that restarted creates its flow anew), is dropped and opened again by itself;
   until then it is
   played as silence in the meantime.
4. The **card thread** waits until the buffer holds `FIFO_TARGET_SAMPLES`, then
   hands the card one period at a time. While priming, and after an underrun, it
   plays silence. When the card is lost the player drops its blocks (the buffer
   does not fill up) and the card thread reopens the device.

The playback latency is `D` plus the buffer (`FIFO_TARGET_SAMPLES`) plus the ALSA
buffer (`ALSA_PERIODS` x `ALSA_PERIOD_FRAMES`). It is not yet measured.

### 5.3 Faults

- **Late wake-up or card overrun/underrun (xrun):** the affected blocks are
  replaced by silence, at most the last second, and the grid goes on. Counters
  `late` and `xrun` rise (as in the audio player of the platform).
- **Loss of the card:** the writer thread keeps committing silence, so the head
  of the flow keeps moving and readers do not re-open the flow (the mixer treats
  a head that stands still for 2 s as stalled). `/readyz` reports the loss. The
  card thread tries to reopen the device.
- **Clock jump:** the writer index of a flow never moves backwards (section 4).
  If the clock steps back, the writer waits until it passes the last committed
  index (committing nothing) and counts `clock_jumps`; if the wait would exceed
  the history, it recreates the flow. A step forward is filled with silence.

### 5.4 Rules for the audio threads

No allocation, no locks, no file or network access and no logging in the audio
threads. All buffers are allocated before the first block. Real time is opt-in
(`GATEWAY_RT_PRIORITY`), `SCHED_FIFO` priority at most 49, the capability
`SYS_NICE` only; the audio threads are pinned to CPUs of the own affinity mask.

## 6. Drift control

The card runs on its own clock; the platform runs on TAI. Both differ by some
parts per million. The gateway does **not** resample continuously. It keeps the
fill of the elastic buffer at `FIFO_TARGET_SAMPLES` with a servo
(`src/servo.rs`):

- A proportional-integral controller on the low-pass filtered fill error.
- The integral term learns the drift in ppm (a metric).
- A fractional accumulator turns the small demand into whole-sample corrections
  of at most one sample per commit block.
- A block with correction 0 is copied bit for bit. A block with a correction is
  stretched by cubic (Catmull-Rom) interpolation (`src/resample.rs`), which keeps the
  signal continuous across blocks. The error of a sine over a corrected block is
  4.7 % at 10 kHz and 19 % at 15 kHz (linear: 15 % and 33 %), below 1 % up to about
  5 kHz. A corrected block comes about twice a second at 40 ppm.

At 100 ppm the gateway corrects about 4.8 samples per second. A later version MAY
prefer quiet blocks for the correction (the talktome bridge of the platform does
this in its jitter buffer).

The sample rate is fixed at 48 kHz. A device that cannot run at 48 kHz is refused
at start (exit code 78). No resampling to other rates is done.

## 7. NMOS

- The instance is one NMOS node with one device. Capture: one source, one flow and
  one sender per group. Playback: one receiver per group.
- IDs derive from `NMOS_SEED` (UUIDv5) and from the stable key of the port (for
  example `capture-1`), never from a position in a list.
- Port labels are `Capture <n>` (senders) and `Playback <n>` (receivers), numbered
  from 1. **Proposal (D3).** Labels are part of the contract with the platform.
- Each sender reports `mxl_domain_id` and `mxl_flow_id` and respects
  `master_enable`. A receiver accepts a staged PATCH (`sender_id`,
  `master_enable`, `transport_params`, `activate_immediate`) and switches its
  reader without waiting for media.
- Source, flow and sender get the group hint tag
  (`urn:x-nmos:tag:grouphint/v1.0`) with the group name and the role.
- The flow definition: `format` `urn:x-nmos:format:audio`, `media_type`
  `audio/float32`, `sample_rate` 48000/1, `channel_count` of the group,
  `bit_depth` 32.
- The NMOS library is `mxl-nmos` (pure Rust, tag v0.1.3), as in the audio player
  and the mixer. It has no NMOS control (IS-12, BCP-008). Control of gain and
  phantom power through NMOS needs work in that library or an own server, and is
  not part of the first versions.

## 8. Health and metrics

- `/livez`: the process and the audio thread live (503 after 10 s without a block, naming the thread). Never depends on the registry.
- `/readyz`: 200 when the API is up, the flows exist and, with a registry
  configured, the registry was reached once. The card, the clock and the current
  registration are in the text and in the metrics only: a missing card or a
  registry outage must not take the pod's web access away. `card_running` is false while the card is not open or keeps failing with xruns.
- `/metrics`: Prometheus text on `WEB_PORT`, prefix `mxl_alsa_gateway_`
  (**Proposal, D4**). At least: state, buffer fill, late blocks, xruns, errors by
  cause, learned drift in ppm, corrections, real-time on/off, time trusted.

## 9. Platform contract

The gateway follows the platform contract for media functions (V1 to V14 of the
audio player specification). `IMPLEMENTATION_PLAN.md` holds the table with the
state of every rule. Short form of the rules that shape the gateway:

- V1: settings from the environment and an optional JSON file, exit code 78.
- V2: own output domain, never write into a foreign one, `MXL_HISTORY_DURATION_NS`,
  `maxCommitBatchSizeHint` set, time check at start.
- V3 to V5: stable NMOS ids from `NMOS_SEED`, registry without DNS-SD, only IP
  literals announced.
- V6: every port configurable; exit code 75 when a port cannot be bound.
- V7 and V8: probes, metrics, clean shutdown on SIGTERM (exit code 143).
- V9: IS-05 with `mxl_domain_id` and `mxl_flow_id`.
- V10, V11, V13: export, import, library and widgets are N/A until a web UI
  exists; the gateway keeps no state beyond `STATE_DIR`.
- V12: no root, read-only root file system, `SYS_NICE` as the only extra
  capability, real time opt-in, CPU pinning within the own mask.
- V14: release 1.0.0 only when every rule is met or justified as N/A.

## 10. Control of the card

Gain, phantom power, pad, mute and similar controls are ALSA mixer controls. What a card
offers depends on the model and on the driver (a class-compliant USB card often has only
volume and mute; phantom power and pad appear with drivers such as the one for Focusrite
Scarlett). The audio path MUST NOT depend on this: the controls run on the thread of the
web server, and the mixer is opened for each request.

- **Setting `GATEWAY_CONTROLS`:** `ro` (default), `rw` or `off`. `ro` shows the values and
  refuses every write (403). `off` hides the page and the API (404).
- **Setting `GATEWAY_CONTROLS_PHANTOM`:** `off` (default) or `on`. Phantom power (a control
  whose name contains `phantom` or `48v`) can always be switched **off** with `rw`. Switching
  it **on** needs `on` and `"confirm": true` in the request.
- **Setting `GATEWAY_CONTROLS_DEVICE`:** the control device, default derived from
  `ALSA_DEVICE` (`hw:CARD=Example,DEV=0` gives `hw:CARD=Example`).
- **`GET /api/controls`:** `{card, write, phantom, controls: [{id, name, direction, kind,
  class, channels, values, min, max, db_min, db_max}]}`. `kind` is `volume` (integer range,
  dB range where the driver knows it) or `switch` (0 or 1). `class` is `gain`, `phantom`,
  `pad`, `mute` or `other` (from the name).
- **`PUT /api/controls`:** `{"id", "values", "confirm"}`, `Content-Type: application/json`
  (else 415). `values` has one number per channel, or one for all. A value outside the range
  is 400. The answer is the control as it is now.
- **`GET /` and `GET /ui`:** a small web page with knobs and switches for these controls.
  It has no external resources.
- Enumerated controls (for example an impedance choice) are not shown yet.
- NMOS: not decided. IS-12 with MS-05-02 (`NcGain`) would fit, but `mxl-nmos` has no IS-12
  yet, and the team has to discuss it first. An API token for writes is planned for later, not
  now.
- The web port has no login. Anyone who can reach it can read the controls, and with `rw`
  write them. Keep the port inside the facility network.

## 11. Deployment

- Pod network (not host network). One Deployment per card, strategy `Recreate`,
  `replicas: 1`.
- Access to the card: only `/dev/snd/controlC<n>` and `/dev/snd/pcmC<n>D<m>c|p`,
  through a device plugin (for example the generic device plugin used for other
  hardware functions of the platform), plus the group of the device nodes (usually
  `audio`, gid 29) as supplemental group. A node selector pins the pod to the
  node with the card. **Open (D10):** the platform's way to model such devices
  in its catalog is to be agreed with the platform operator.
- The MXL domain is a hostPath on the node (a tmpfs shared by all functions).
- Image by digest. Examples are in `deploy/`.

## 12. Tests

- Everything that does not touch hardware or libmxl is a unit test (conversion,
  stretching, servo with a simulated card, settings, port layout).
- Tests against real MXL flows run in CI against libmxl built at the pin (marked
  `#[ignore]`, run with `--ignored`). They need no sound card and no PTP.
- The ALSA code runs in CI against the loopback driver where the runner allows it,
  or against a fake device. Tests that need a real card are `#[ignore]` and are
  listed in `IMPLEMENTATION_PLAN.md` with what was and was not measured on
  hardware.
- Audio checks measure values (sample index, level, time), not just "it runs".
