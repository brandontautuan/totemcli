.PHONY: check lint test check-release install

# The normal contributor path uses local fixtures and never starts a real worker.
check: lint test

lint:
	cargo fmt --all --check
	cargo clippy --locked --all-targets -- -D warnings
	python3 -m compileall -q src tests
	bash -n examples/totemcli-aws

test:
	python3 tests/test_score.py
	cargo test --locked --all-targets
	python3 tests/test_differ.py
	cargo build --locked
	TC_BUILD=debug python3 tests/terminal.py -v

check-release:
	python3 tests/test_score.py
	cargo test --locked --release --all-targets
	python3 tests/test_differ.py
	cargo build --locked --release
	./target/release/totemcli --version
	./target/release/totemcli --help > /dev/null
	TC_BUILD=release TC_SLOW_TESTS=1 python3 tests/terminal.py -v
	python3 tests/latency.py -n 1 target/release/totemcli

install:
	cargo install --locked --path .
