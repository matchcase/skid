.PHONY: check race test build install fmt

check:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test

# concurrency soundness: N iterations of each race suite; a single failure fails the
# target (transient per-run flakes are the signal the engine regressed)
race:
	@set -e; for i in $$(seq 1 20); do \
		cargo test --quiet --test cli -- --exact concurrent_syncs_converge >/dev/null || \
		{ echo "path-race failed on iteration $$i"; exit 1; }; \
	done; echo "path-race: 0/20"
	@set -e; for i in $$(seq 1 10); do \
		cargo test --quiet --test cli -- --exact concurrent_git_syncs_converge >/dev/null || \
		{ echo "git-race failed on iteration $$i"; exit 1; }; \
	done; echo "git-race: 0/10"

test:
	cargo test

build:
	cargo build --release

install:
	cargo install --path . --locked

fmt:
	cargo fmt
