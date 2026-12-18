include(FetchContent)

if(SANDSTORM_OFFICIAL_RELEASE)
  if(NOT BUILD_TESTING OR NOT SANDSTORM_BUILD_NODE_CAPNP OR NOT SANDSTORM_BUILD_FRONTEND
      OR NOT SANDSTORM_PINNED_CLANG OR SANDSTORM_USE_CACHED_SODIUM)
    message(FATAL_ERROR "Official releases require native tests, frontend and pinned dependencies")
  endif()
  get_cmake_property(_settings VARIABLES)
  foreach(_setting IN LISTS _settings)
    if(_setting MATCHES "^FETCHCONTENT_SOURCE_DIR_" AND NOT "${${_setting}}" STREQUAL "")
      message(FATAL_ERROR "Local dependency override ${_setting} is forbidden for official releases")
    endif()
  endforeach()
endif()

# Populate sources only. SandstormDependencies configures upstream projects
# with project-specific options and builds the non-CMake libraries separately.
function(sandstorm_source name repository revision sha256)
  FetchContent_Declare(${name}
    URL "https://github.com/${repository}/archive/${revision}.tar.gz"
    URL_HASH "SHA256=${sha256}"
    TLS_VERIFY ON
    DOWNLOAD_DIR "${PROJECT_SOURCE_DIR}/build/downloads/native"
    SOURCE_SUBDIR sandstorm-no-configure)
  FetchContent_MakeAvailable(${name})
  set(${name}_SOURCE_DIR "${${name}_SOURCE_DIR}" PARENT_SCOPE)
endfunction()

sandstorm_source(boringssl google/boringssl
  c22d9ea073e623b6232a25fa51aa468f733e81fe
  0bc2f4788c621c43dfba0ff56fe1bf3cbf166c447ea65f55e8f6a5ec90c457dd)
sandstorm_source(capnproto capnproto/capnproto
  fd508f325ed65f9d6cdf10a0f4511aa53b5659fc
  4c349d4d5a7b7033712dd70e3aaeb01392f5e56904fb5080545ba817b63ad022)
sandstorm_source(libseccomp seccomp/libseccomp
  9cb642afdf6baa7f6aa7bf8bcec9f642953c380b
  4e3d21d3447bed6fbba4202aa0c5ccff07448b74cb16a6b66a1a7ddc2f020c5a)
sandstorm_source(libsodium jedisct1/libsodium
  045bdc0782e6b3f428db91f52a604da1505f7ed8
  5273a2b768871bc61ae89937eb819270edc5ddd16e10c5196d3a36b43cc32600)
sandstorm_source(node_capnp sandstorm-org/node-capnp
  de5ca7e02ca0f8dca55804d70f0301f878790da3
  bb4a3c5a20e950879d50e29f20f58ad26b528f3a943289e55a879a14f4489083)
