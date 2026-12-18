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
  message(STATUS "Preparing ${name} at ${revision}")
  FetchContent_Declare(${name}
    URL "https://github.com/${repository}/archive/${revision}.tar.gz"
    URL_HASH "SHA256=${sha256}"
    TLS_VERIFY ON
    DOWNLOAD_DIR "${PROJECT_SOURCE_DIR}/build/downloads/native"
    SOURCE_SUBDIR sandstorm-no-configure)
  FetchContent_MakeAvailable(${name})
  set(${name}_SOURCE_DIR "${${name}_SOURCE_DIR}" PARENT_SCOPE)
endfunction()

include("${CMAKE_CURRENT_LIST_DIR}/pins/Native.cmake")
include("${CMAKE_CURRENT_LIST_DIR}/pins/Sodium.cmake")
