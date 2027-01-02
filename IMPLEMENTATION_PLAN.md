# Implementation plan

## Milestones

| # | Content | Acceptance |
| --- | --- | --- |
| M0 | Skeleton: licence, README, specification, CI, image, release workflow, deploy examples. Hardware-free core: settings, sample conversion, drift servo, block stretching, port layout. | CI green (test, mxl-integration, image). Unit tests cover the core. |
| M1 | Capture to MXL: card thread, elastic buffer, writer thread on the TAI grid, MXL flow with `maxCommitBatchSizeHint`, `/livez`, `/readyz`, `/metrics`, clean shutdown. No NMOS. | A flow with the card's audio can be read by an MXL reader; no xruns in a one-hour run; latency measured. |
| M2 | NMOS senders (`mxl-nmos`), stable ids from `NMOS_SEED`, IS-05, registry settings. | Connects to the mixer through the platform's controller. |
| M3 (done, not measured) | Playback from MXL: NMOS receivers, reader on the TAI grid, buffer and servo toward the card. | Loop test card out to card in with a measured round trip. |
| M4 | Platform contract complete (V1 to V14 table), Helm and catalog values for the designer, release 1.0.0. | Table V1 to V14 without gaps. |
| Later | Card controls (gain, phantom power), NMOS control, combined capture and playback, quiet-block corrections, widgets. | |

## Deviations and proposals (numbered)

| # | Topic | Decision needed from the owner |
| --- | --- | --- |
| D1 | Setting names: `ALSA_*`, `COMMIT_SAMPLES`, `CHANNEL_GROUPS`, `FIFO_TARGET_SAMPLES`, `GATEWAY_RT_PRIORITY`, `GATEWAY_CONFIG_FILE` | Confirm or rename before 1.0.0. |
| D2 | Default ports: web 8220, NMOS 3362 (NMOS WebSocket 3363) | Confirmed by the platform (8210 is taken). |
| D3 | Port labels `Capture <n>` and `Playback <n>` | Confirm; labels are a contract with the platform. |
| D4 | Metric prefix `mxl_alsa_gateway_` | Confirm. |
| D5 | V13 widgets: N/A until a web UI exists; a meter widget is a candidate | Decide later. |
| D6 | V10, V11 export, import, library: N/A (no library, no database) | Confirm. |
| D7 | Language Rust, with `mxl`, `mxl-sys` and `mxl-nmos` as in the audio player and the mixer | None, same as the platform's Rust functions. |
| D8 | Design "A": card and platform decoupled by an elastic buffer and a TAI-clocked writer | Confirm; design "B" (commit directly from the card wake-up) is measured later. |
| D9 | One instance per device and direction | Confirm. |
| D10 | How the sound card reaches the pod (device plugin, node selector, catalog entry) | Agree with the platform operator. The catalog repository was not reachable when this was written. |
| D11 | Default commit size 48 samples (1 ms). The audio player uses 240. Smaller sizes are untested on the platform. | Measure; the smallest stable value is an open question. |
| D12 | Ranges not in the audio player spec: `FIFO_TARGET_SAMPLES` 1 to 48000, `MXL_HISTORY_DURATION_NS` 1 ms to 10 s, `SHUTDOWN_TIMEOUT_S` 1 to 600, `NMOS_PORT` 1 to 65534. | Chosen to catch typos. Cross-checks: target >= commit + 2, history >= 2 x commit, `WEB_PORT` not equal to `NMOS_PORT` or `NMOS_PORT + 1`. |
| D13 | `GATEWAY_RT_PRIORITY` accepts `off` and `0` as unset. | Matches the documented default. |
| D14 | Ids follow `mxl-nmos` `derive_id(seed, key)` (same namespace as the platform); domain id key `mxl-output-domain`, flow id key `output/<label>/mxl-flow`. | Keeps ids compatible with the audio player and mixer. |
| D15 | Servo: at most one sample per block; a fill more than 4 blocks from the target asks for a resync (drop or pad, then `reset`). | With `COMMIT_SAMPLES` 4800 the correction is only about 200 ppm; keep commits small. |
| D16 | Playback reads `PLAYBACK_DELAY_SAMPLES` (default 480) behind the clock, raised per source to 2 x its commit hint + 48; no adaptive delay like the mixer. | Simple and predictable; sources on other hosts may need a larger setting. |
| D17 | Playback opens a flow in a short-lived thread (retry every 500 ms) so IS-05 never waits for media. | Matches the `mxl-nmos` activation contract. |
| D18 | Receivers announce their channel count as a BCP-004-01 constraint; a flow with the wrong channel count is still refused at open (logged once). Senders use `fixed_sender_ids()` (mxl-nmos 0.1.3): foreign ids give 400 at staging. | The designer connects only equal channel counts; the constraint makes it visible to other controllers. |
| D19 | Mixer controls on the web port: `GET /` (page), `GET` and `PUT /api/controls`; settings `GATEWAY_CONTROLS` (`ro` default), `GATEWAY_CONTROLS_PHANTOM`, `GATEWAY_CONTROLS_DEVICE`. Proposed by the agent; the names are not confirmed. | Read-only by default; switching phantom power on needs a setting and a confirmation in the request (off is always allowed); writes must be `application/json` so a page of another origin cannot send them. No login: the port is meant for the facility network. Enumerated controls and an NMOS (IS-12) model come later. |

## Platform contract V1 to V14

| Rule | State | Evidence |
| --- | --- | --- |
| V1 Settings | partly met: environment, file, defaults, exit code 78; table in SPECIFICATION.md | `src/config.rs` |
| V2 MXL domains and flows | implemented, untested on hardware (M1) | |
| V3 NMOS identity | implemented (M2), untested on the platform | `src/nmos.rs` |
| V4 Registry without DNS-SD | implemented via `mxl-nmos` settings (M2) | |
| V5 IP literals only | implemented via `mxl-nmos` settings (M2) | |
| V6 Ports | implemented (flows, senders, receivers per port) | `src/groups.rs` |
| V7 Health and metrics | implemented (M1) | |
| V8 Clean shutdown | implemented (M1), exit 143 on SIGTERM | |
| V9 IS-05 | implemented: receivers connect flows, senders follow `master_enable`; null/auto and foreign-id rules are `mxl-nmos`' and still to be tested here | |
| V10 Export and import | N/A (D6) | |
| V11 State and library | N/A (D6); `STATE_DIR` only | |
| V12 Real time and resources | partly met: CPU plan, capability raise, image `setcap` | `src/rt.rs`, `docker/Dockerfile` |
| V13 Widgets | N/A for now (D5) | |
| V14 Acceptance | open | |

## What was measured on hardware

Nothing yet. Every statement about latency in the documentation is a goal until a
measurement is listed here.

## Known gaps of M1 (from review)

- A clock step back of more than the history is waited out; the flow is not recreated (SPECIFICATION.md 5.3).
- Logging from the audio threads is rate limited but not lock free.
- Latency is an estimate (`latency_estimate_frames`), not measured on hardware; CPU pinning is untested on real hardware.
- A xrun is counted, but the FIFO is not flushed; the servo corrects the shift.
- `S24_LE` (4 byte) cards fall back to `S16_LE`; set `ALSA_FORMAT` where needed.
- The shutdown waits at most `SHUTDOWN_TIMEOUT_S` for the threads.
- Playback: the read timeouts of several receivers add up within one block (no per-block time budget yet).
- Playback card thread: a period taken from the FIFO is lost on EINTR; partial `writei` is not handled.
- Playback: all receivers of an instance share one servo and one card clock; the delay is fixed.

## Open technical questions

- Smallest stable commit size and the latency it gives.
- Error codes of the MXL writer and reader for an index that is too early or too late
  (the Rust crate reports them as text only).
- How the mixer behaves when a source corrects its clock with a one-sample stretch
  (it conceals gaps; the effect of a stretch is untested).
