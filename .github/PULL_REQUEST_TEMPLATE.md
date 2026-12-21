## Summary

<!-- What changed and why, in one or two paragraphs. -->

## Linked issue

<!-- Closes #... or relates to #... -->

## Verification

- [ ] `cargo check --locked -p pengvin --tests` passes
- [ ] Targeted unit tests pass (`cargo test --locked ...`); list the filters below
- [ ] `bash -n install.sh` passes if `install.sh` changed
- [ ] Real RDNA 1 hardware test performed (state GPU/VRAM, driver/ICD source, settings), or this PR is explicitly CPU-only
- [ ] Confirmed no unintended edits to `Cargo.lock`, `patches/mesa.patch`, `stream_pager` / HostOnly code, or `mesh_stream`
- [ ] Zero closed-source DLLs or binaries added
- [ ] DMCA-clean wording and artifacts (no game titles, executable names, scene names, or screenshots)

## Test details

<!-- Commands, test results, hardware or CPU-only scope, and any known limitations. -->
