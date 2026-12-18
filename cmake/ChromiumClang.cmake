# Run before project() so compiler detection sees the pinned toolchain.
set(_clang_version llvmorg-22-init-20115-g2a8be8bd-1)
set(_clang_dir "${CMAKE_CURRENT_LIST_DIR}/../build/toolchains/${_clang_version}")
if(NOT EXISTS "${_clang_dir}/bin/clang++" OR NOT EXISTS "${_clang_dir}/bin/clang")
  set(_archive "${_clang_dir}.tar.xz")
  file(DOWNLOAD
    "https://commondatastorage.googleapis.com/chromium-browser-clang/Linux_x64/clang-${_clang_version}.tar.xz"
    "${_archive}" TLS_VERIFY ON
    EXPECTED_HASH SHA256=37fd5b95c161932533a52e8f09ecdf75ca68d9c54cc787e7d85f16e6faa99a20)
  file(ARCHIVE_EXTRACT INPUT "${_archive}" DESTINATION "${_clang_dir}")
  if(NOT EXISTS "${_clang_dir}/bin/clang++")
    file(CREATE_LINK clang "${_clang_dir}/bin/clang++" SYMBOLIC)
  endif()
endif()
set(CMAKE_C_COMPILER "${_clang_dir}/bin/clang")
set(CMAKE_CXX_COMPILER "${_clang_dir}/bin/clang++")
