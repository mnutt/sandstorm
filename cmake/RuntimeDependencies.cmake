# Only packaging needs MongoDB. Fetch and extract each tool independently,
# in parallel with the native and Meteor builds.
function(sandstorm_mongo target url sha256)
  get_filename_component(filename "${url}" NAME)
  string(REGEX REPLACE "\\.(tar\\.xz|tgz)$" "" root "${filename}")
  set(archive "${PROJECT_SOURCE_DIR}/build/downloads/runtime/${filename}")
  set(work "${CMAKE_BINARY_DIR}/runtime/${target}")
  set(outputs)
  set(members)
  set(commands)
  foreach(pair IN LISTS ARGN)
    string(REPLACE "=" ";" names "${pair}")
    list(GET names 0 name)
    list(GET names 1 dest)
    set(member "${root}/bin/${name}")
    set(output "${CMAKE_BINARY_DIR}/runtime/bin/${dest}")
    list(APPEND members "${member}")
    list(APPEND outputs "${output}")
    list(APPEND commands COMMAND "${CMAKE_COMMAND}" -E rename "${member}" "${output}")
  endforeach()
  file(MAKE_DIRECTORY "${work}" "${CMAKE_BINARY_DIR}/runtime/bin")
  add_custom_command(
    OUTPUT ${outputs}
    COMMAND "${CMAKE_COMMAND}" "-DURL=${url}" "-DOUTPUT=${archive}" "-DSHA256=${sha256}"
      -P "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/Download.cmake"
    COMMAND "${SANDSTORM_TAR_EXECUTABLE}" -xf "${archive}" ${members}
    ${commands}
    COMMAND "${CMAKE_COMMAND}" -E touch ${outputs}
    WORKING_DIRECTORY "${work}"
    DEPENDS "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/Download.cmake"
    COMMENT "Preparing ${target}"
    VERBATIM)
  add_custom_target(${target} DEPENDS ${outputs})
  set(_mongo_bins ${_mongo_bins} ${outputs} PARENT_SCOPE)
endfunction()

include("${CMAKE_CURRENT_LIST_DIR}/pins/Mongo.cmake")
add_custom_target(mongo-runtime DEPENDS ${_mongo_bins})
