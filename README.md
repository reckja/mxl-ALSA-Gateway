# mxl-alsa-gateway

Gateway between local ALSA audio interfaces (USB or PCIe) and audio flows of the
[MXL](https://github.com/dmf-mxl/mxl) platform. It is the audio-hardware
counterpart of the ST 2110 and SRT gateways: one container serves one sound card
in one direction.

- **Capture:** records from the card and writes MXL audio flows (NMOS senders).
- **Playback:** reads MXL audio flows and plays them on the card (NMOS receivers).
- **Low latency (goal, not yet measured):** 1 ms commit blocks, `hw:` access, real-time threads, and a drift
  servo that follows the card's clock without continuous resampling.
- **Open source:** MIT licence. Written in Rust.

Status: early development (0.x). **Capture** (card to MXL flows, NMOS senders), **playback**
(MXL flows to the card, NMOS receivers) and the probes (`/livez`, `/readyz`, `/metrics`) are
implemented and tested with a simulated card and, in CI, against libmxl, but **not yet
measured on hardware**. The card controls (gain, phantom power) follow, see
[`IMPLEMENTATION_PLAN.md`](IMPLEMENTATION_PLAN.md). Settings and labels may still change before
1.0.0.

The normative description is [`SPECIFICATION.md`](SPECIFICATION.md).

## How it works

```
capture:   sound card --(card thread)--> elastic buffer --(writer thread, TAI grid)--> MXL flow
playback:  MXL flow --(reader thread, TAI grid)--> elastic buffer --(card thread)--> sound card
```

The card runs on its own clock, the platform on PTP/TAI time. A servo keeps the
buffer between them at a target fill and corrects the difference by at most one
sample per commit block. A block without correction is copied bit for bit.
MXL runs at 48 kHz float32, so the card MUST run at 48 kHz.

## Settings

All settings are environment variables; a JSON file with the same keys can be
named in `GATEWAY_CONFIG_FILE` (environment wins over the file, the file over the
default). An invalid value ends the process with exit code 78. The full table with
all defaults is in [`SPECIFICATION.md`](SPECIFICATION.md), section 3. The most
important ones:

| Setting | Meaning |
| --- | --- |
| `ALSA_DEVICE` | ALSA PCM name, for example `hw:CARD=Example,DEV=0` |
| `ALSA_DIRECTION` | `capture` or `playback` |
| `ALSA_CHANNELS` | channels of the device |
| `CHANNEL_GROUPS` | channels per MXL flow, for example `2,2,2,2` |
| `COMMIT_SAMPLES` | samples per MXL commit (default 48 = 1 ms) |
| `ALSA_PERIOD_FRAMES` | ALSA period size (default 48) |
| `ALSA_PERIODS` | periods in the ALSA buffer (default 4; playback needs at least 4, a USB card with 2 gave xruns) |
| `PLAYBACK_DELAY_SAMPLES` | playback: how far behind the clock the flows are read (default 480, raised per source to its commit size, at most what the flow keeps for readers; **about 144 for a source on the same host that writes blocks of 48 samples, about 2880 for a source on another host**) |
| `GATEWAY_RT_PRIORITY` | real-time priority 1 to 49 (default off) |
| `GATEWAY_CONTROLS` | mixer controls of the card on the web port: `ro` (default), `rw` (may change them) or `off` |
| `GATEWAY_CONTROLS_PHANTOM` | `on` allows switching phantom power **on** (needs `rw`; the request must confirm), default `off`; switching it off is always allowed with `rw` |
| `GATEWAY_CONTROLS_DEVICE` | control device of the card, default from `ALSA_DEVICE` |
| `GATEWAY_CPU_PINNING` | audio threads on their own CPUs (default off; switch on where the container has CPUs of its own) |

The web port (`WEB_PORT`, default 8220) also serves a small page with the mixer controls of the
card (gain, pad, mute, phantom power, whatever the driver offers) and a REST API,
`GET` and `PUT /api/controls` (SPECIFICATION.md section 10). It shows the values and changes
nothing unless you set `GATEWAY_CONTROLS=rw`. There is no login: keep the port inside the
facility network.

Measured (USB card, loop cable, source on the same host with blocks of 48 samples,
`PLAYBACK_DELAY_SAMPLES=144`, otherwise the defaults, no real-time priority): 18.7 ms round trip,
stable over 8 hours, no xruns, no source misses, 3 to 4 % of one core per container. One playback
underrun in 8 hours came with two late blocks (the thread woke more than 1 ms late); the gap was
shorter than 3 ms. Whoever wants no gap at all should leave more reserve (a larger
`FIFO_TARGET_SAMPLES` or a larger `PLAYBACK_DELAY_SAMPLES`). Whether `GATEWAY_RT_PRIORITY` helps
playback was not measured yet.

Example:

```sh
docker run --rm --device /dev/snd --group-add audio \
  -e ALSA_DEVICE=hw:CARD=Example,DEV=0 -e ALSA_DIRECTION=capture \
  -e ALSA_CHANNELS=8 -e CHANNEL_GROUPS=2,2,2,2 \
  -v /var/lib/mxl:/Volumes/mxl \
  ghcr.io/reckja/mxl-alsa-gateway@sha256:<digest>
```

## Hardware

The gateway talks to ALSA, so a card must work with the Linux `snd-usb-audio` driver
(or another ALSA driver) at 48 kHz. It carries the card's hardware inputs and outputs
one to one; it does not mix. Notes from RME's public pages and forum, **not yet verified
on hardware by this project**:

| Device | Use with this gateway |
| --- | --- |
| Digiface Dante, Digiface Ravenna | USB 3 with a class compliant mode in recent firmware (three alternate settings with different channel counts). Set `ALSA_CHANNELS` to match. Ravenna also speaks AES67 and ST 2110-30, so the ST 2110 gateway may be the simpler route. |
| ADI-2 Pro FS and ADI-2 DAC | USB, 2 channels. The plain ADI-2 FS page lists no USB. |
| M-1620 Pro | Audio only over Milan/AVB; USB carries no audio. Not usable here. |

Check a card with `arecord -l` and `arecord -D hw:CARD=Name,DEV=0 --dump-hw-params`.

## Build

```sh
sudo apt-get install -y libasound2-dev libclang-dev
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all
```

libmxl is built separately at the platform pin with `scripts/build-mxl.sh` (it
needs vcpkg and CMake) and is loaded at run time. The container image
(`docker/Dockerfile`) contains it.

## Deployment

Examples for Kubernetes, Docker Compose and Prometheus are in `deploy/`. They use
placeholders only. Images are published to `ghcr.io/reckja/mxl-alsa-gateway`; the
platform pulls them by digest, which each release lists in `image-digest.txt`.

## Contributing

Read [`AGENTS.md`](AGENTS.md) and [`SPECIFICATION.md`](SPECIFICATION.md). Every
change goes through a pull request with green CI. Keep secrets, real host names and
addresses out of the repository.

## Licence

MIT, see [`LICENSE`](LICENSE). Third-party components are listed in
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
