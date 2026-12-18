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

sandstorm_mongo(legacy-mongo
  https://dl.sandstorm.org/sandstorm-171.tar.xz
  ebffd643dffeba349f139bee34e4ce33fd9b1298fafc1d6a31eb35a191059a99
  mongo=mongo mongod=mongod)
sandstorm_mongo(mongo26-tools
  https://fastdl.mongodb.org/linux/mongodb-linux-x86_64-2.6.12.tgz
  6d6415ac068825d1aed23f9482080ce3551bfac828d9570be1d72990d5f441b0
  mongodump=mongodump)
sandstorm_mongo(mongo7
  https://fastdl.mongodb.org/linux/mongodb-linux-x86_64-ubuntu2004-7.0.45.tgz
  9a9c20d284f91f12ba142b730085a97db7e86ad8d9676d71f88a0f0f005cfd2e
  mongod=mongod7)
sandstorm_mongo(mongo-tools
  https://fastdl.mongodb.org/tools/db/mongodb-database-tools-ubuntu2004-x86_64-100.10.0.tgz
  74583f31eb2fefa4b7016b525b0f50209a4e20364f41719cc8c93b7156e49937
  mongorestore=mongorestore7)
sandstorm_mongo(mongosh
  https://downloads.mongodb.com/compass/mongosh-2.3.8-linux-x64.tgz
  23edb768189663aaa9732a2340a25b5fc05a314940538809a7840be7f2ce221f
  mongosh=mongosh)
add_custom_target(mongo-runtime DEPENDS ${_mongo_bins})
