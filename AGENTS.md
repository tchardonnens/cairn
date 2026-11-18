# AGENTS.md

- While iterating, run debug tests for the file you touched: `cargo test --test <name>` (or `cargo test <filter>`). Avoid `--release`: it uses fat LTO and one codegen unit, so each rebuild costs ~1 min.
- Run the full `cargo test` once before pushing.
