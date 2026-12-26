# Run in the Rune shell with nix develop .#rune -c just <recipe>.

# Lint the Rust workspace.
rust-check:
    cd rust && cargo clippy --workspace --all-targets -- -D warnings

# Pass extra arguments to cargo test.
[positional-arguments]
rust-test *args:
    cd rust && cargo test --workspace --no-fail-fast "$@"
