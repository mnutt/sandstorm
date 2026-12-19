# A new pin or toolchain needs fresh configure and build stamps. For a
# local source tree let upstream Make check modified files on every build.
file(SHA256 "${CMAKE_CURRENT_LIST_DIR}/pins/Sodium.cmake" _pin)
file(SHA256 "${CMAKE_CURRENT_LIST_FILE}" _recipe)
string(SHA256 _identity
  "${_pin}:${_recipe}:${libsodium_SOURCE_DIR}:${CMAKE_C_COMPILER}:${CMAKE_C_COMPILER_VERSION}")
string(SUBSTRING "${_identity}" 0 16 _id)
set(_sodium_build "${CMAKE_BINARY_DIR}/_deps/sodium-${_id}")
set(_sodium_include "${_sodium_build}/src/libsodium/include")
set(_sodium_library "${_sodium_build}/src/libsodium/.libs/libsodium.a")
file(MAKE_DIRECTORY "${_sodium_include}")

add_library(sodium STATIC IMPORTED GLOBAL)
set_target_properties(sodium PROPERTIES
  IMPORTED_LOCATION "${_sodium_library}"
  INTERFACE_INCLUDE_DIRECTORIES
    "${libsodium_SOURCE_DIR}/src/libsodium/include;${_sodium_include}")

# CI restores only the finished library and generated header on an exact cache hit.
if(FETCHCONTENT_SOURCE_DIR_LIBSODIUM OR NOT SANDSTORM_USE_CACHED_SODIUM OR NOT EXISTS "${_sodium_library}" OR
    NOT EXISTS "${_sodium_include}/sodium/version.h")
  find_program(SANDSTORM_MAKE_EXECUTABLE NAMES gmake make REQUIRED)
  set(_check_sources OFF)
  if(FETCHCONTENT_SOURCE_DIR_LIBSODIUM)
    set(_check_sources ON)
  endif()
  ExternalProject_Add(sandstorm_libsodium_external
    PREFIX "${_sodium_build}/external"
    BUILD_ALWAYS ${_check_sources}
    SOURCE_DIR "${libsodium_SOURCE_DIR}"
    BINARY_DIR "${_sodium_build}"
    CONFIGURE_COMMAND
      "${libsodium_SOURCE_DIR}/configure"
        --disable-shared
        --enable-static
        --with-pic
        "CC=${CMAKE_C_COMPILER}"
    BUILD_COMMAND "${SANDSTORM_MAKE_EXECUTABLE}" -j2
    INSTALL_COMMAND ""
    BUILD_BYPRODUCTS "${_sodium_library}" "${_sodium_include}/sodium/version.h")
  add_dependencies(sodium sandstorm_libsodium_external)
endif()
