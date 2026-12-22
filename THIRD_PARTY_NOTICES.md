# Third-party notices

The gateway is licensed under the MIT License (see `LICENSE`). The binary and the
container image contain or load the following third-party components.

| Component | Version | Licence | Use |
| --- | --- | --- | --- |
| libmxl (dmf-mxl/mxl) | commit `218ddaa0a08c12ffe75fc475ae65aa3d9eef16d7` | Apache-2.0 | MXL shared-memory media exchange, loaded at run time |
| libmxl build dependencies (vcpkg): spdlog, fmt, stduuid, picojson | as built by `scripts/build-mxl.sh` | MIT, MIT, MIT, BSD-2-Clause | Statically linked into libmxl |
| Rust crates `libc`, `serde_json`, `uuid` and their dependencies | see `Cargo.lock` | mostly MIT or Apache-2.0; also `sha1_smol` (BSD-3-Clause), `memchr` (Unlicense or MIT) | Linux calls, settings, ids |
| Rust crates `mxl`, `mxl-sys` (dmf-mxl/mxl, same commit) | see `Cargo.lock` | Apache-2.0 | Bindings to libmxl |
| Rust crates `alsa`, `rtrb`, `tracing`, `tracing-subscriber` and their dependencies | see `Cargo.lock` | MIT or Apache-2.0 | ALSA access, FIFO, logging |
| libasound (ALSA library) | from the base image | LGPL-2.1-or-later | Access to the sound card, dynamically linked |

Further crates are added with the milestones that use them (the MXL bindings and
the NMOS library `mxl-nmos`). Every addition is listed here in the same pull
request. Licence texts of Debian packages in the container image are in `/usr/share/doc`; the licences of libmxl and its dependencies are the upstream ones (the Apache-2.0 text is in the libmxl repository).
