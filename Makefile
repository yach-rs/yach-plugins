.DEFAULT_GOAL := build
.PHONY: fmt check lint test build zedy clean

fmt:
	cargo fmt --all

check:
	cargo check --workspace

lint:
	cargo clippy --workspace -- --deny warnings

test:
	cargo test --workspace --no-default-features

build:
	cargo build --workspace --release

zedy:
	$(MAKE) fmt
	$(MAKE) check
	$(MAKE) lint
	$(MAKE) test
	$(MAKE) build

clean:
	cargo clean
