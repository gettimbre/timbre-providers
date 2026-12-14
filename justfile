set shell := ["sh", "-eu", "-c"]
set windows-shell := ["sh", "-eu", "-c"]

sdk_git := "https://github.com/gettimbre/timbre.git"
sdk_rev := `sed -n 's/^timbre-provider-sdk = .*rev = "\([0-9a-f]*\)".*/\1/p' Cargo.toml`

# The whole gate; stops at the first failure.
ci: conformance
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    cargo clippy --workspace --all-targets --locked -- -D warnings
    cargo deny --locked check
    cargo test --workspace --bins --locked
    cargo test --workspace --all-features --locked

# Install timbre-plugin-conformance from the SDK rev pinned in Cargo.toml into
# target/conformance, where the mock e2e tests look for it.
conformance:
    test -n "{{sdk_rev}}"
    cargo install --locked --quiet --git {{sdk_git}} --rev {{sdk_rev}} --root target/conformance --bin timbre-plugin-conformance timbre-provider-sdk

# Apply formatting and the machine-applicable clippy fixes.
fix:
    cargo fmt --all
    cargo clippy --fix --allow-dirty --allow-staged --workspace --all-targets --all-features

# Install the pinned tools the gate needs.
setup:
    cargo install --locked cargo-deny@0.20.2
