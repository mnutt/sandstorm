.PHONY: build check test test-built test-all test-all-built test-recovery run dev cpp-fixture

cpp-fixture: ../target/cpp-fixture

../target/cpp-fixture: fixture/main.c++ ../crates/schema/fixture.capnp
	mkdir -p ../target/cpp
	capnp compile -I../crates/schema --src-prefix=../crates/schema -oc++:../target/cpp ../crates/schema/fixture.capnp
	$(CXX) -std=c++17 -Wall -Wextra -Werror -I../target/cpp fixture/main.c++ ../target/cpp/fixture.capnp.c++ -o $@ $$(pkg-config --cflags --libs capnp-rpc)

../frontend/node_modules/.sandstorm-dependencies.stamp: ../frontend/package.json ../frontend/package-lock.json
	cd ../frontend && npm ci --ignore-scripts
	touch $@

# Use the same incremental asset target as the packaged build.
build: ../frontend/node_modules/.sandstorm-dependencies.stamp
	$(MAKE) -C .. frontend/dist/shell-build-id.txt
	cargo build --workspace --locked

check: ../frontend/node_modules/.sandstorm-dependencies.stamp
	cargo fmt --all --check
	cargo clippy --workspace --locked --all-targets -- -D warnings
	cd ../frontend && npm run check

test: build
	$(MAKE) test-built

../tests/node_modules/.rust-coverage.stamp: ../tests/package.json ../tests/package-lock.json
	npm ci --prefix ../tests --ignore-scripts --omit=dev
	touch $@

test-built: ../tests/node_modules/.rust-coverage.stamp
	@bash test-suite.sh "Static checks and C++ fixture" $(MAKE) --no-print-directory check cpp-fixture
	@bash test-suite.sh "Rust tests" cargo test --workspace --locked $(RUST_TEST_ARGS)
	@bash test-suite.sh "Frontend tests" npm --prefix ../frontend test

# Bound the number of simultaneous disposable mongod processes on CI.
RUST_TEST_THREADS ?= 2

export SANDSTORM_NATIVE_BUILD_DIR := $(abspath ../build/rust)
RUST_PACKAGE = $(SANDSTORM_NATIVE_BUILD_DIR)/sandstorm-0-fast.tar.xz
RUST_APP = $(SANDSTORM_NATIVE_BUILD_DIR)/test-app.spk

.PHONY: package-standalone
package-standalone:
	$(MAKE) -C .. rust-fast build/rust/test-app.spk BUILD=0

# The installed suites bind fixed ports and must run one at a time.
test-all: export RUST_PROFILE = release
test-all: package-standalone
	$(MAKE) -C .. test-rust-native
	$(MAKE) test-all-built

# CI builds the same artifacts with its own compiler settings.
test-all-built: export RUST_SHELL_TEST_PROFILE := release
test-all-built:
	@$(MAKE) --no-print-directory -j1 test-built RUST_TEST_ARGS="-- --color=$(or $(CARGO_TERM_COLOR),auto) --include-ignored --test-threads=$(RUST_TEST_THREADS)"
	@bash test-suite.sh "Standalone bootstrap" bash ../crates/server/tests/standalone-bootstrap.sh
	@$(MAKE) --no-print-directory test-installed

# Copy an unstarted installation for each case. Never share a live database,
# configuration or binaries between cases (some tests modify the bundle).
.PHONY: test-installed
test-installed:
	@set -eu; \
	template=$$(mktemp -d "$(abspath ../tests)/tmp-template.XXXXXXXX"); \
	trap 'rm -rf "$$template"' EXIT; \
	OVERRIDE_SANDSTORM_DEFAULT_DIR="$$template" REPORT=no MONGO_PORT=9001 \
	  bash test-suite.sh "Prepare temporary installation" ../install.sh -d -u -r 9443 "$(RUST_PACKAGE)"; \
	export RUST_TEST_TEMPLATE="$$template"; \
	cases=$$(node ../frontend/tests/recovery-cases.cjs); \
	for scenario in "" $$cases; do \
	  $(MAKE) --no-print-directory test-recovery RUST_RECOVERY_CASE="$$scenario"; \
	done

run:
	cargo run --locked

# Run on the same host as the installed Sandstorm server. The HTTPS gateway proxies this port.
dev: ../frontend/node_modules/.sandstorm-dependencies.stamp
	@echo "Open the existing Rust-shell HTTPS URL for hot reload."
	cd ../frontend && npm run dev

# Each recovery run owns its installation and may restart it or change its configuration.
test-recovery:
	@node ../frontend/tests/recovery-cases.cjs "$$RUST_RECOVERY_CASE"
	@cd .. && bash rust-shell/test-suite.sh Recovery \
	  rust-shell/test-recovery.sh "$(RUST_PACKAGE)" "$(RUST_APP)"

# Owns a temporary single-node replica set; never uses an installed database.
.PHONY: test-mongo
test-mongo:
	cargo test --workspace --locked -- --ignored --test-threads=$(RUST_TEST_THREADS)

.PHONY: test-standalone-bootstrap
test-standalone-bootstrap: package-standalone
	bash ../crates/server/tests/standalone-bootstrap.sh
