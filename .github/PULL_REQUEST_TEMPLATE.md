## Summary
Briefly explain what this PR changes and why.

## Related Issues
Closes #(issue)

## Changes
- ...

## Verification & Quality Gates
- [ ] `cargo fmt --all -- --check` passed
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passed
- [ ] `cargo test --workspace` passed
- [ ] `cargo check -p w2w-core --features android-jni` passed
- [ ] `python3 packaging/check-hygiene.py --repo-root .` passed
- [ ] Android checks (`./gradlew :app:testDebugUnitTest :app:lintDebug`, if Android touched) passed

## Architecture & Safety Checklist
- [ ] Preserves acyclic crate/package boundaries (see `ARCHITECTURE.md`)
- [ ] Preserves `#![forbid(unsafe_code)]` on `w2w-core/src/gaming_udp/{crypto,fec,reassembler,congestion}.rs`
- [ ] Every new `unsafe` block includes a `// SAFETY:` comment
- [ ] No hardcoded absolute paths, secrets, keystores, or local logs introduced
- [ ] Documentation updated (`README.md` / `ARCHITECTURE.md` / `SPEC.md` / `CHANGELOG.md`) if applicable
