# Contributing to PengVIn-for-RDNA1

Thanks for helping keep AMD RDNA 1 working on Linux. This fork is maintained around a sustainable cadence: **major upstream PengVIn rebases plus focused RDNA 1 fixes**. Small, well-tested changes are much easier to review and keep across upstream updates than large rewrites.

Contributions are welcome from Linux, Rust, and RADV developers, and especially from **Radeon RX 5700 / RX 5700 XT owners** who can run real hardware tests, reproduce issues, and help with triage.

## Hard rules

- **Keep diffs thin over upstream.** Reuse existing PengVIn mechanisms and fix the smallest responsible layer rather than adding parallel subsystems.
- **Do not modify `Cargo.lock`, `patches/mesa.patch`, the `HostOnly` stream pager, or `mesh_stream`** without clear proof of the bug and a focused justification. Call out any such need before opening a PR.
- **Never commit closed-source DLLs or binaries.** Third-party Vulkan upscalers are user-supplied and opt-in through `[paths] custom_fsr4_dll` only; PengVIn does not bundle or redistribute them.
- **Strict DMCA and privacy hygiene:** no commercial game titles, leaked folder or executable filenames, scene names, or screenshots in issues, PRs, commits, logs, or documentation. Describe the behavior and include redacted text logs only.

## Before opening a PR

Run the checks that apply to your change and paste the results:

- If `install.sh` changed: `bash -n install.sh`
- `cargo check --locked -p pengvin --tests`
- Targeted `cargo test --locked` for the crate or module you changed (for example `cargo test --locked -p pengvin <module>::tests::` or `cargo test --locked -p pengvin-hle <module>`)
- Clearly separate **CPU-only checks** from **real RDNA 1 hardware tests**. State the GPU model, VRAM size, driver/ICD source, and display settings for hardware results.
- Confirm the PR does not touch `Cargo.lock`, `patches/mesa.patch`, `stream_pager`, or `mesh_stream` unless that is the explicit subject of the PR and is explained in the description.
- Confirm there are no closed-source DLLs and no game titles, executable names, scene names, or screenshots in code, commits, or descriptions.

## What to expect

- Review focuses on correctness, upstream maintainability, and whether the change can be carried across future upstream rebases.
- Hardware-specific RDNA 1 fixes should include before/after results and the exact reproduction conditions when possible.
- Feature requests, tips, or issue reports do not create a support SLA or paid-priority commitment. See the Support section in [README.md](README.md) for voluntary tip links.
