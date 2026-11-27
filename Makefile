DATABASE_URL ?= postgres://postgres:postgres@localhost:5432/seoroute
TEST_DATABASE_URL ?= postgres://postgres:postgres@localhost:5432/seoroute_test

.PHONY: run fmt lint test check seed smoke db-rules-test clean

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

db-rules-test:
	psql "$(DATABASE_URL)" -v ON_ERROR_STOP=1 -f scripts/db_rules_test.sql

clean:
	cargo clean
