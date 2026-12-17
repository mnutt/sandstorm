include(ExternalProject)
include(FindPackageHandleStandardArgs)

find_package(Threads REQUIRED)

find_path(SANDSTORM_ZLIB_INCLUDE_DIR zlib.h REQUIRED)
if(NOT TARGET ZLIB::ZLIB)
  # Keep zlib as a linker name instead of an absolute library path. This lets
  # the static runtime binaries resolve libz.a while dynamic tools resolve the
  # shared library, matching the established Sandstorm link behavior.
  add_library(ZLIB::ZLIB INTERFACE IMPORTED GLOBAL)
  set_target_properties(ZLIB::ZLIB PROPERTIES
    INTERFACE_INCLUDE_DIRECTORIES "${SANDSTORM_ZLIB_INCLUDE_DIR}"
    INTERFACE_LINK_LIBRARIES z)
endif()

set(_sandstorm_saved_build_testing "${BUILD_TESTING}")
set(BUILD_TESTING OFF)

# BoringSSL is added before Cap'n Proto. Cap'n Proto's TLS target is defined
# below so that it uses the vendored BoringSSL rather than the host OpenSSL.
add_subdirectory(
  "${PROJECT_SOURCE_DIR}/deps/boringssl"
  "${CMAKE_BINARY_DIR}/_deps/boringssl"
  EXCLUDE_FROM_ALL)

set(WITH_OPENSSL OFF CACHE STRING
  "Use the separately-defined BoringSSL-backed kj-tls target" FORCE)
set(WITH_ZLIB ON CACHE STRING "Build KJ's zlib support" FORCE)
set(WITH_FIBERS OFF CACHE STRING "Disable KJ fibers" FORCE)

# Cap'n Proto's minimum version declaration targets CMake releases older than
# Sandstorm supports. Suppress that vendored warning without hiding
# deprecations from Sandstorm's own CMake files. CMake 4.4 replaced the legacy
# variable with scoped diagnostics.
if(COMMAND cmake_diagnostic)
  cmake_diagnostic(PUSH)
  cmake_diagnostic(SET CMD_DEPRECATED IGNORE)
else()
  if(DEFINED CMAKE_WARN_DEPRECATED)
    set(_sandstorm_saved_cmake_warn_deprecated "${CMAKE_WARN_DEPRECATED}")
    set(_sandstorm_had_cmake_warn_deprecated TRUE)
  else()
    set(_sandstorm_had_cmake_warn_deprecated FALSE)
  endif()
  set(CMAKE_WARN_DEPRECATED OFF)
endif()
add_subdirectory(
  "${PROJECT_SOURCE_DIR}/deps/capnproto/c++"
  "${CMAKE_BINARY_DIR}/_deps/capnproto"
  EXCLUDE_FROM_ALL)
if(COMMAND cmake_diagnostic)
  cmake_diagnostic(POP)
elseif(_sandstorm_had_cmake_warn_deprecated)
  set(CMAKE_WARN_DEPRECATED "${_sandstorm_saved_cmake_warn_deprecated}")
else()
  unset(CMAKE_WARN_DEPRECATED)
endif()
unset(_sandstorm_saved_cmake_warn_deprecated)
unset(_sandstorm_had_cmake_warn_deprecated)

set(BUILD_TESTING "${_sandstorm_saved_build_testing}")
unset(_sandstorm_saved_build_testing)

# The vendored KJ/Cap'n Proto code requires these compatibility settings.
target_compile_features(kj PUBLIC cxx_std_17)
target_compile_definitions(kj PUBLIC KJ_STD_COMPAT KJ_HAS_LIBDL)
target_compile_options(kj PUBLIC "$<$<COMPILE_LANGUAGE:CXX>:-include;cstdint>")

# Apply fixes to build copies, leaving the pinned Cap'n Proto submodule intact.
find_program(SANDSTORM_PATCH_EXECUTABLE patch REQUIRED)
function(sandstorm_patch_capnp target dir source patch_file)
  set(original "${PROJECT_SOURCE_DIR}/deps/capnproto/c++/src/${dir}/${source}")
  get_filename_component(source_dir "${original}" DIRECTORY)
  set(patched "${CMAKE_CURRENT_BINARY_DIR}/${target}-patched.c++")
  set(patch "${CMAKE_CURRENT_LIST_DIR}/${patch_file}")
  add_custom_command(OUTPUT "${patched}"
    COMMAND "${SANDSTORM_PATCH_EXECUTABLE}" --output "${patched}" "${original}" -i "${patch}"
    DEPENDS "${original}" "${patch}" VERBATIM)
  add_custom_target(sandstorm-patch-${target} DEPENDS "${patched}")
  add_dependencies(${target} sandstorm-patch-${target})
  set_source_files_properties("${patched}" TARGET_DIRECTORY ${target} PROPERTIES
    GENERATED TRUE COMPILE_OPTIONS "-iquote${source_dir}")
  get_target_property(sources ${target} SOURCES)
  list(REMOVE_ITEM sources "${source}")
  set_property(TARGET ${target} PROPERTY SOURCES "${sources}")
  target_sources(${target} PRIVATE "${patched}")
endfunction()

sandstorm_patch_capnp(kj-http kj compat/http.c++ KjWebSocketShutdown.patch)
# Multi-hop Powerbox claims can cross two outstanding disembargos. Adapt
# upstream 9baffc6f without waiting for remote promises (see a5f9a565).
sandstorm_patch_capnp(capnp-rpc capnp rpc.c++ CapnpRpcLoopback.patch)

add_library(kj-tls STATIC
  "${PROJECT_SOURCE_DIR}/deps/capnproto/c++/src/kj/compat/readiness-io.c++"
  "${PROJECT_SOURCE_DIR}/deps/capnproto/c++/src/kj/compat/tls.c++")
add_library(CapnProto::kj-tls ALIAS kj-tls)
target_compile_definitions(kj-tls PRIVATE KJ_HAS_OPENSSL)
target_link_libraries(kj-tls PUBLIC kj-async PRIVATE ssl crypto)

find_program(SANDSTORM_MAKE_EXECUTABLE NAMES gmake make REQUIRED)
set(SANDSTORM_SODIUM_BUILD_DIR "${CMAKE_BINARY_DIR}/_deps/libsodium")
file(MAKE_DIRECTORY
  "${SANDSTORM_SODIUM_BUILD_DIR}/src/libsodium/include")

ExternalProject_Add(sandstorm_libsodium_external
  SOURCE_DIR "${PROJECT_SOURCE_DIR}/deps/libsodium"
  BINARY_DIR "${SANDSTORM_SODIUM_BUILD_DIR}"
  CONFIGURE_COMMAND
    "${PROJECT_SOURCE_DIR}/deps/libsodium/configure"
      --disable-shared
      --enable-static
      --with-pic
      "CC=${CMAKE_C_COMPILER}"
  # libsodium reuses its versioned-library flags for internal convenience
  # archives, which libtool 2.5 warns it must ignore.
  BUILD_COMMAND "${SANDSTORM_MAKE_EXECUTABLE}" -j
    "libaesni_la_LDFLAGS="
    "libavx2_la_LDFLAGS="
    "libavx512f_la_LDFLAGS="
    "librdrand_la_LDFLAGS="
    "libsse2_la_LDFLAGS="
    "libsse41_la_LDFLAGS="
    "libssse3_la_LDFLAGS="
  INSTALL_COMMAND ""
  BUILD_BYPRODUCTS
    "${SANDSTORM_SODIUM_BUILD_DIR}/src/libsodium/.libs/libsodium.a")

add_library(sodium STATIC IMPORTED GLOBAL)
set_target_properties(sodium PROPERTIES
  IMPORTED_LOCATION
    "${SANDSTORM_SODIUM_BUILD_DIR}/src/libsodium/.libs/libsodium.a"
  INTERFACE_INCLUDE_DIRECTORIES
    "${PROJECT_SOURCE_DIR}/deps/libsodium/src/libsodium/include;${SANDSTORM_SODIUM_BUILD_DIR}/src/libsodium/include")
add_dependencies(sodium sandstorm_libsodium_external)

set(_sandstorm_seccomp_sources
  api.c
  system.c
  helper.c
  gen_pfc.c
  gen_bpf.c
  hash.c
  db.c
  arch.c
  arch-x86.c
  arch-x86_64.c
  arch-x32.c
  arch-arm.c
  arch-aarch64.c
  arch-mips.c
  arch-mips64.c
  arch-mips64n32.c
  arch-parisc.c
  arch-parisc64.c
  arch-ppc.c
  arch-ppc64.c
  arch-riscv64.c
  arch-s390.c
  arch-s390x.c
  arch-x86-syscalls.c
  arch-x86_64-syscalls.c
  arch-x32-syscalls.c
  arch-arm-syscalls.c
  arch-aarch64-syscalls.c
  arch-mips-syscalls.c
  arch-mips64-syscalls.c
  arch-mips64n32-syscalls.c
  arch-parisc-syscalls.c
  arch-ppc-syscalls.c
  arch-ppc64-syscalls.c
  arch-riscv64-syscalls.c
  arch-s390-syscalls.c
  arch-s390x-syscalls.c)
list(TRANSFORM _sandstorm_seccomp_sources
  PREPEND "${PROJECT_SOURCE_DIR}/deps/libseccomp/src/")

add_library(sandstorm_seccomp STATIC ${_sandstorm_seccomp_sources})
target_compile_definitions(sandstorm_seccomp PRIVATE PIC)
target_compile_options(sandstorm_seccomp PRIVATE -fvisibility=hidden)
target_include_directories(sandstorm_seccomp
  PUBLIC "${PROJECT_SOURCE_DIR}/src/libseccomp/include"
  PRIVATE
    "${PROJECT_SOURCE_DIR}/src/libseccomp"
    "${PROJECT_SOURCE_DIR}/deps/libseccomp/src")

add_library(sandstorm_build_options INTERFACE)
target_compile_definitions(sandstorm_build_options INTERFACE
  "SANDSTORM_BUILD=${SANDSTORM_BUILD}"
  KJ_STD_COMPAT
  KJ_HAS_LIBDL)
target_compile_features(sandstorm_build_options INTERFACE cxx_std_17)
target_compile_options(sandstorm_build_options INTERFACE
  "$<$<COMPILE_LANGUAGE:CXX>:-include;cstdint>")
target_link_libraries(sandstorm_build_options INTERFACE Threads::Threads)

add_library(sandstorm_warnings INTERFACE)
target_compile_options(sandstorm_warnings INTERFACE
  "$<$<COMPILE_LANGUAGE:CXX>:-Wall;-Wextra;-Wno-sign-compare;-Wno-unused-parameter>"
  "$<$<COMPILE_LANG_AND_ID:CXX,Clang,AppleClang>:-Wglobal-constructors>"
  "$<$<COMPILE_LANGUAGE:C>:-Wall>")
