# Run inside nix-shell. No recipe launches the real BeamMP server.
default: test

test:
    bash scripts/test-launcher.sh
    cargo test --locked

lint:
    cargo clippy --locked --all-targets

# Network access may be needed to refresh advisory databases.
audit:
    cargo audit
    cargo deny --locked check advisories bans sources

release-check:
    cargo check --locked
    cargo test --locked
    cargo clippy --locked --all-targets -- -D warnings
    cargo audit
    cargo deny --locked check advisories bans sources
    cargo build --locked --release

# Report formatting debt without rewriting files.
format-check:
    cargo fmt --all -- --check
