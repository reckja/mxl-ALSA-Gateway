# Third-party notices

The gateway is licensed under the MIT License (see `LICENSE`). The binary and the
container image contain or load the following third-party components.

| Component | Version | Licence | Use |
| --- | --- | --- | --- |
| libmxl (dmf-mxl/mxl) | commit `218ddaa0a08c12ffe75fc475ae65aa3d9eef16d7` | Apache-2.0 | MXL shared-memory media exchange, loaded at run time |
| Rust crates `libc`, `serde_json`, `uuid` | see `Cargo.lock` | MIT or Apache-2.0 | Linux calls, settings, ids |
| libasound (ALSA library) | from the base image | LGPL-2.1-or-later | Access to the sound card, dynamically linked |

Further crates are added with the milestones that use them (the MXL bindings and
the NMOS library `mxl-nmos`). Every addition is listed here in the same pull
request. Licence texts of the container image are in `/usr/share/doc`.
