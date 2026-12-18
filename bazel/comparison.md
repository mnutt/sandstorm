# Bazel and CMake on Sandstorm

CMake with Ninja was faster for local native development. The Bazel build with
pinned archives provided the simplest checkout of the three builds tested.
Moving from submodules to archives added about 0.7 seconds to the median
fresh Bazel build with a populated download cache.

## Local measurements

Wall-clock medians in seconds, including command startup. Each column covers
three fresh build directories. The no-op row includes five repeats per directory.

| Operation | CMake + Ninja | Bazel with submodules | Bazel with archives |
| --- | ---: | ---: | ---: |
| Fresh debug build | 21.66 | 25.20 | 25.91 |
| No changes | 0.030 | 0.092 | 0.085 |
| Edit `id-to-text.c++` | 1.04 | 1.19 | 1.19 |
| Edit `util.capnp` | 5.99 | 6.78 | 5.93 |
| Edit embedded test-app HTML | Missed change | 1.90 | 1.90 |
| Run five native tests | 0.16 | 0.35 | 0.35 |
| Pack native test SPK after building | 0.29 | 0.48 | 0.52 |

The fresh archive builds ranged from 24.58 to 26.18 seconds. Their schema
rebuilds ranged from 5.59 to 6.27 seconds. The small difference between
CMake and Bazel on the schema edit is within that variation. The Bazel SPK
target includes signature verification. The CMake target only packs it.

## What was compared

* Linux x86-64, AMD Ryzen 7 8745HS, 12 jobs, Chromium Clang
  `llvmorg-22-init-20115-g2a8be8bd-1`, LLD, CMake 4.4.2 and Bazel 9.1.0.
* All builds used `dev` at `7e1c06d31` with the signal-handling, subprocess
  test and Meteor lookup changes from `cmake-dev`. For the CMake baseline,
  overlay `CMakeLists.txt`, `CMakePresets.json`, `cmake/` and the two
  `src/*/CMakeLists.txt` files from `cmake-dev` at `154e1f270`.
  The intermediate Bazel commit is `68d00e4ff`.
* The same five programs, Node addon and tests were built each time. Source
  dependencies were present locally or in Bazel's download cache. Each fresh
  build includes CMake configuration or Bazel server startup and analysis.
  No ccache, Bazel disk cache or remote action cache was configured.
  The times exclude compiler installation, network downloads, Meteor builds
  and server packaging.
* For each edit, append one change, rebuild, restore the file, then rebuild
  before continuing. The edits added a function returning 42, a UInt32 schema
  constant and an HTML comment in `src/sandstorm/test-app/test-app.html`.
  Compare the generated `test-app.capnp.c++` before and after the HTML edit.
  The table shows the forward edits.

```sh
# CMake checkout
cmake --preset dev -DCMAKE_EXE_LINKER_FLAGS=-fuse-ld=lld -DCMAKE_MODULE_LINKER_FLAGS=-fuse-ld=lld
cmake --build --preset dev -j12
ctest --preset dev
cmake --build --preset dev -j12 --target test-app-spk

# Bazel checkout, with CC set to the absolute path of the same Clang binary
bazel build --repo_env=CC="$CC" --jobs=12 //:native //:native-tests
bazel test --repo_env=CC="$CC" --jobs=12 --nocache_test_results //:native-tests
bazel build --repo_env=CC="$CC" --jobs=12 //:test-app-spk
```

## Correctness and follow-up

Both builds passed 25 C++ cases and the Node test, including serialization
and Powerbox matching. The Node RPC example was skipped. Both generated the
same seccomp filter and all 28 schema C++ sources matched byte for byte.
Batching schema compilation in Bazel added a guarded `capnp/capability.h`
include to six generated headers.

The CMake generator in `cmake/SandstormCapnp.cmake` depends on schema files
but omits embedded HTML. Ninja reported no work after the HTML edit in all
three runs. Adding the four test-app files and the HTTP bridge request page
to the relevant generation commands fixed both cases in a scratch build.

The archive version also built the optimized Meteor bundle and both test
SPKs. Both packages verified. The browser and installer suites were outside
this comparison. The next useful measurement is a second CI build after a
small change, including cache restore time, Meteor and packaging. Compare
CMake with pinned archives and ccache against Bazel with a shared action
cache to separate dependency management from build performance.
