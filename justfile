build:
    cargo build

test: build
    mkdir ruleset || true
    cd ruleset && ../target/debug/domi-cli --config ../config.example.toml

build-release:
    cargo build --release --locked

install-release: build-release
    install -Dvm755 target/release/domi-cli -t ~/.local/bin

clippy:
    cargo clippy

fmt:
    cargo fmt

check:
    cargo check

clean:
    cargo clean && rm ruleset/*.json
