DATABASE_URL ?= postgres://postgres:postgres@localhost:5432/wesclass
TEST_DATABASE_URL ?= postgres://postgres:postgres@localhost:5432/wesclass_test

.PHONY: run fmt lint test check seed smoke clean

run:
	cargo run

fmt:
	cargo fmt --all

lint:
	cargo clippy --all-targets -- -D warnings

check: fmt lint test

test:
	DATABASE_URL=$(TEST_DATABASE_URL) cargo test

seed:
	psql "$(DATABASE_URL)" -f scripts/seed.sql

smoke:
	./scripts/smoke.sh

clean:
	cargo clean
