# The minimum supported Rust version, as a rustup toolchain name.
MSRV = $(shell sed -n 's/^rust-version = "\([0-9]*\.[0-9]*\)"$$/\1.0/p' Cargo.toml)

.PHONY: build release test packaging-test check msrv-twin lint fmt check coverage homebrew-test update-deps clean install release-patch release-minor release-major

build:
	cargo build

release:
	cargo build --release

test:
	cargo test

lint:
	cargo fmt -- --check
	cargo clippy -- -D warnings

fmt:
	cargo fmt

# Read-only: compares the stateful test controller with a real one.
check-twin:
	cargo test --test stateful_controller -- --ignored --nocapture

packaging-test:
	python3 -m unittest discover -s tests/packaging -v

check: lint test packaging-test

# Measure test coverage and write cobertura.xml for Codecov.
coverage:
	cargo tarpaulin --out xml

# Build both commands and install them through a generated Homebrew formula.
# It installs into the running Homebrew, so run it on a clean CI runner only.
homebrew-test:
	cargo build --locked --bins
	python3 scripts/test_homebrew.py --bin-dir $(or $(CARGO_TARGET_DIR),target)/debug

update-deps:
	upd --apply --max-bump minor --lang rust,actions

clean:
	cargo clean

install: release
	cp target/release/unifi-cli ~/.local/bin/unifi-cli

release-patch:
	vership bump patch

release-minor:
	vership bump minor

release-major:
	vership bump major

# Check that the crate builds on the declared minimum supported Rust version.
msrv:
	cargo +$(MSRV) check --locked --all-targets
