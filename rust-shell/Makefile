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

test-built: check cpp-fixture
	cargo test --locked $(RUST_TEST_ARGS)
	cd frontend && npm test

# The installed suites bind fixed ports and must run one at a time.
test-all:
	$(MAKE) -j1 -C .. fast test-app.spk CMAKE_PRESET=dev BUILD=0
	$(MAKE) test-all-built

# CI builds the same artifacts with its own compiler settings.
test-all-built:
	# Packaging already installed the frontend dependencies and built dist.
	cargo build --locked
	$(MAKE) -j1 test-built RUST_TEST_ARGS="-- --include-ignored --test-threads=1"
	bash server/tests/standalone-bootstrap.sh
	$(MAKE) test-package
	$(MAKE) test-recovery RUST_RECOVERY_CASE=
	set -e; cases=$$(node frontend/tests/recovery-cases.cjs); for scenario in $$cases; do $(MAKE) test-recovery RUST_RECOVERY_CASE=$$scenario; done

# Tests the fast bundle in an isolated server, not the user's running install.
# Build the bundle with `make fast` at the repository root first.
test-package:
	cd .. && tests/run-local.sh --rust-playwright build/dev/packages/sandstorm-0-fast.tar.xz build/dev/packages/test-app.spk

run:
	cargo run --locked

# Run on the same host as the installed Sandstorm server. The HTTPS gateway proxies this port.
dev:
	@echo "Open the existing Rust-shell HTTPS URL for hot reload."
	cd frontend && npm run dev

# Each recovery run owns its installation and may restart it or change its configuration.
test-recovery:
	node frontend/tests/recovery-cases.cjs "$$RUST_RECOVERY_CASE"
	cd .. && PACKAGE_TEST= RUN_RUST_RECOVERY=1 tests/run-local.sh --rust-playwright build/dev/packages/sandstorm-0-fast.tar.xz build/dev/packages/test-app.spk

# Owns a temporary single-node replica set; never uses an installed database.
.PHONY: test-mongo
test-mongo:
	cargo test --locked -- --ignored --test-threads=1

.PHONY: test-standalone-bootstrap
test-standalone-bootstrap:
	$(MAKE) -C .. test-app.spk CMAKE_PRESET=dev BUILD=0
	bash server/tests/standalone-bootstrap.sh
