# Instructions for coding agents

Read `docs/requirements.md` and `docs/plan.md` first. Work on one milestone task at a time.
[CONTRIBUTING.md](CONTRIBUTING.md) says what belongs in hc-tui and how to shape a pull request.

- **English** everywhere: code, comments, commit messages, docs.
- **Small commits** with Conventional Commit subjects (`feat(sidebar): …`, `fix(proto): …`), each
  with its tests.
- **Commit messages:** omit Devin generation notices and Devin `Co-Authored-By` trailers.
- **Before merging a code change**, all three must pass on the exact candidate in the appropriate toolchain (normally run before committing):
  - `cargo fmt --check`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo test`
- Owner-managed source-only workflow: when an authorized editor lacks the Rust/Zig toolchain, it may prepare a clearly unverified isolated candidate commit and draft PR to run the repository's existing CI. Read back exact-head fmt, clippy, full tests and applicable scratch-Core integration before qualified merge. Missing/failed checks block the code merge, not source preparation. Documentation-only policy changes do not imply code/runtime tests. No Fabric reservation is needed for direct GitHub source preparation or repository CI. Never use this path to run a held Fabric workload or build Rust/Zig on the operator laptop.
- **Never touch real hc sessions.** Tests and manual runs use a scratch session with temporary XDG
  directories (see `docs/plan.md` › Testing rules). Do not connect to `default` or any named
  session that you did not create.
- **No private data** in code, fixtures, logs or docs: no real host names, user names, home paths,
  addresses, tokens or emails. Use `host-a`, `alice`, `/home/user`.
- **Ported code:** code taken from herdr or herdr-core starts with a comment naming the source file
  and the Apache-2.0 license, for example:
  ```rust
  // Derived from herdr src/selection.rs (Apache-2.0).
  ```
  Add the project to NOTICE if it is not there yet.
- **File size:** keep source files under about 400 lines. Split by responsibility.
- **No network access at run time** except the hc connection and the user's own SSH.
