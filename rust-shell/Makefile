.PHONY: build check test test-built test-all test-all-built test-package test-recovery run dev cpp-fixture

cpp-fixture: target/cpp-fixture

target/cpp-fixture: fixture/main.c++ schema/fixture.capnp
	mkdir -p target/cpp
	capnp compile -Ischema --src-prefix=schema -oc++:target/cpp schema/fixture.capnp
	$(CXX) -std=c++17 -Wall -Wextra -Werror -Itarget/cpp fixture/main.c++ target/cpp/fixture.capnp.c++ -o $@ $$(pkg-config --cflags --libs capnp-rpc)

frontend/node_modules/.sandstorm-dependencies.stamp: frontend/package.json frontend/package-lock.json
	cd frontend && npm ci --ignore-scripts
	touch $@

build: frontend/node_modules/.sandstorm-dependencies.stamp
	cd frontend && npm run build
	cargo build --locked

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cd frontend && npm run check

test: build
	$(MAKE) test-built

test-built:
	@bash test-suite.sh "Static checks and C++ fixture" $(MAKE) --no-print-directory check cpp-fixture
	@bash test-suite.sh "Rust tests" cargo test --locked $(RUST_TEST_ARGS)
	@bash test-suite.sh "Frontend tests" npm --prefix frontend test

# Bound the number of simultaneous disposable mongod processes on CI.
RUST_TEST_THREADS ?= 2

# The installed suites bind fixed ports and must run one at a time.
test-all:
	$(MAKE) -j1 -C .. fast test-app.spk meteor-testapp-spk CMAKE_PRESET=dev BUILD=0
	$(MAKE) test-all-built

# CI builds the same artifacts with its own compiler settings.
test-all-built: export RUST_SHELL_TEST_PROFILE := release
test-all-built:
	@$(MAKE) --no-print-directory -j1 test-built RUST_TEST_ARGS="-- --include-ignored --test-threads=$(RUST_TEST_THREADS)"
	@bash test-suite.sh "Standalone bootstrap" bash server/tests/standalone-bootstrap.sh
	@$(MAKE) --no-print-directory test-installed

# Copy an unstarted installation for each case. Never share a live database,
# configuration or binaries between cases (some tests modify the bundle).
.PHONY: test-installed
test-installed:
	@set -eu; \
	template=$$(mktemp -d "$(abspath ../tests)/tmp-template.XXXXXXXX"); \
	trap 'rm -rf "$$template"' EXIT; \
	OVERRIDE_SANDSTORM_DEFAULT_DIR="$$template" REPORT=no MONGO_PORT=9001 \
	  bash test-suite.sh "Prepare temporary installation" ../install.sh -d -u ../build/dev/packages/sandstorm-0-fast.tar.xz; \
	export RUST_TEST_TEMPLATE="$$template"; \
	$(MAKE) --no-print-directory test-package; \
	cases=$$(node frontend/tests/recovery-cases.cjs); \
	for scenario in "" $$cases; do \
	  $(MAKE) --no-print-directory test-recovery RUST_RECOVERY_CASE="$$scenario"; \
	done

# Tests the fast bundle in an isolated server, not the user's running install.
# Build the bundle with `make fast` at the repository root first.
test-package:
	@cd .. && bash rust-shell/test-suite.sh "Installed browser tests" \
	  tests/run-local.sh --rust-playwright build/dev/packages/sandstorm-0-fast.tar.xz build/dev/packages/test-app.spk

run:
	cargo run --locked

# Run on the same host as the installed Sandstorm server. The HTTPS gateway proxies this port.
dev:
	@echo "Open the existing Rust-shell HTTPS URL for hot reload."
	cd frontend && npm run dev

# Each recovery run owns its installation and may restart it or change its configuration.
test-recovery:
	@node frontend/tests/recovery-cases.cjs "$$RUST_RECOVERY_CASE"
	@cd .. && PACKAGE_TEST= RUN_RUST_RECOVERY=1 bash rust-shell/test-suite.sh Recovery \
	  tests/run-local.sh --rust-playwright build/dev/packages/sandstorm-0-fast.tar.xz build/dev/packages/test-app.spk

# Owns a temporary single-node replica set; never uses an installed database.
.PHONY: test-mongo
test-mongo:
	cargo test --locked -- --ignored --test-threads=$(RUST_TEST_THREADS)

.PHONY: test-standalone-bootstrap
test-standalone-bootstrap:
	$(MAKE) -C .. test-app.spk CMAKE_PRESET=dev BUILD=0
	bash server/tests/standalone-bootstrap.sh

# Opt-in historical upgrade. Uses the same prebuilt packages as test-recovery.
.PHONY: test-upgrade-308
test-upgrade-308: frontend/node_modules/.sandstorm-dependencies.stamp
	cd .. && SANDSTORM_UPGRADE_GATE_BUNDLE="$(abspath ../build/dev/packages/sandstorm-0-fast.tar.xz)" tests/release-gates/upgrade-from-308.sh --rust-ui
