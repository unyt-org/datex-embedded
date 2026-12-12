# Vendored crates

## ppproto 0.2.1 (patched)

Source: https://crates.io/crates/ppproto/0.2.1 (https://github.com/embassy-rs/ppproto),
licensed MIT OR Apache-2.0 (see `ppproto/LICENSE-*`).

**Patch:** `src/pppos/frame_reader.rs` — after a frame with a bad CRC the frame
buffer was not reset, so every following frame was appended to the stale data,
failed the CRC check too and was dropped until ~2 KB (the rx buffer size) had
been received. One corrupted byte on the UART therefore caused all incoming
traffic (DNS/NTP replies, TCP data) to be lost for a long time. The fix resets
the buffer and escape state, logs `PPP: dropping frame with bad CRC` and adds
regression tests (`cargo test` in `vendor/ppproto`).

Upstream 0.2.1 (latest release and current `main`) still has the bug; remove
this copy once a fixed release is available.

## embassy-net-ppp 0.2.1

Source: https://crates.io/crates/embassy-net-ppp/0.2.1
(https://github.com/embassy-rs/embassy), licensed MIT OR Apache-2.0.

Unmodified except for `Cargo.toml`: its `ppproto` dependency points to the
vendored, patched copy above. Vendoring it is needed so that projects using
`datex-embedded` get the fix without their own `[patch.crates-io]` section.

Note: `cargo publish` replaces path dependencies with the crates.io versions,
so a published `datex-embedded` would use the unpatched upstream crates.
