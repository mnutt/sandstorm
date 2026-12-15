# Sandstorm - Personal Cloud Sandbox
# Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
# All rights reserved.
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#   http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# Compatibility entry points for developers with existing Make commands.
# CMake and Ninja are the only build backend; new commands should use the
# presets in CMakePresets.json directly.

CMAKE_PRESET ?= dev
BUILD ?= 0

CMAKE_CONFIGURE = cmake --preset $(CMAKE_PRESET) -DSANDSTORM_BUILD=$(BUILD)
CMAKE_BUILD = cmake --build --preset $(CMAKE_PRESET)

CMAKE_TARGETS = package package-fast install-local update-local system-test lint typecheck installer-test stage-native shell-env shell-build \
	shell-build-debug bundle test-app-spk test-app-dev meteor-testapp-stage \
	meteor-testapp-spk meteor-testapp-dev release-gate-upgrade-308 release-gate-update-signature

.PHONY: all configure toolchain deps update-deps clean ci-clean $(CMAKE_TARGETS) \
	fast install update test typecheck-ts test-app.spk tests/assets/meteor-testapp.spk

all: package

ifeq ($(filter $(CMAKE_PRESET),dev release),$(CMAKE_PRESET))
configure: toolchain
endif
configure:
	$(CMAKE_CONFIGURE)

toolchain: deps/llvm-build

.PHONY: deps/llvm-build
deps/llvm-build: deps
	deps/clang/scripts/update.py --output-dir deps/llvm-build
	@test -e deps/llvm-build/bin/clang++ || ln -s clang deps/llvm-build/bin/clang++

deps:
	git submodule update --init --recursive

update-deps:
	git submodule update --init --remote --rebase

clean ci-clean:
	@if test -d build/$(CMAKE_PRESET); then \
		$(CMAKE_BUILD) --target clean clean-frontend; \
	fi

fast: package-fast
install: install-local
update: update-local
test: system-test
typecheck-ts: typecheck
test-app.spk: test-app-spk
tests/assets/meteor-testapp.spk: meteor-testapp-spk

$(CMAKE_TARGETS): configure
	$(CMAKE_BUILD) --target $@
