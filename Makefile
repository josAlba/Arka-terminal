.PHONY: run test fmt clippy ci build

run:
	cargo run -p arka-ui

test:
	cargo test --workspace

fmt:
	cargo fmt --all

clippy:
	cargo clippy --workspace --all-targets -- -D warnings

build:
	cargo build --release -p arka-ui

ci: fmt clippy test
