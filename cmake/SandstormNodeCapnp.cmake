function(sandstorm_add_node_capnp)
  # Re-evaluate the pinned toolchain when the project changes Meteor releases.
  set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS
    "${PROJECT_SOURCE_DIR}/shell/.meteor/release"
    "${PROJECT_SOURCE_DIR}/find-meteor-dev-bundle.sh")
  if(NOT SANDSTORM_METEOR_DEV_BUNDLE AND
      (SANDSTORM_BUILD_FRONTEND OR NOT SANDSTORM_NODE_EXECUTABLE OR NOT SANDSTORM_NODE_INCLUDE_DIR))
    execute_process(
      COMMAND "${PROJECT_SOURCE_DIR}/find-meteor-dev-bundle.sh"
      OUTPUT_VARIABLE SANDSTORM_METEOR_DEV_BUNDLE
      OUTPUT_STRIP_TRAILING_WHITESPACE
      COMMAND_ERROR_IS_FATAL ANY)
  endif()
  set(SANDSTORM_METEOR_DEV_BUNDLE "${SANDSTORM_METEOR_DEV_BUNDLE}" PARENT_SCOPE)
  if(NOT SANDSTORM_NODE_EXECUTABLE)
    set(SANDSTORM_NODE_EXECUTABLE "${SANDSTORM_METEOR_DEV_BUNDLE}/bin/node")
  endif()
  if(NOT SANDSTORM_NODE_INCLUDE_DIR)
    set(SANDSTORM_NODE_INCLUDE_DIR "${SANDSTORM_METEOR_DEV_BUNDLE}/include/node")
  endif()

  if(NOT EXISTS "${SANDSTORM_NODE_EXECUTABLE}")
    message(FATAL_ERROR
      "Node executable not found at ${SANDSTORM_NODE_EXECUTABLE}")
  endif()
  if(NOT EXISTS "${SANDSTORM_NODE_INCLUDE_DIR}/node.h")
    message(FATAL_ERROR
      "Node headers not found in ${SANDSTORM_NODE_INCLUDE_DIR}")
  endif()

  add_library(node_capnp MODULE
    "${PROJECT_SOURCE_DIR}/deps/node-capnp/src/node-capnp/capnp.cc")
  set_target_properties(node_capnp PROPERTIES
    OUTPUT_NAME capnp
    PREFIX ""
    SUFFIX ".node")
  target_compile_features(node_capnp PRIVATE cxx_std_20)
  target_compile_options(node_capnp PRIVATE
    "-include${PROJECT_SOURCE_DIR}/deps/node-capnp/src/node-capnp/sandstorm-kj-compat.h")
  target_include_directories(node_capnp PRIVATE
    "${SANDSTORM_NODE_INCLUDE_DIR}")
  target_link_libraries(node_capnp PRIVATE
    sandstorm_build_options
    CapnProto::capnp-rpc
    capnpc
    sodium
    ZLIB::ZLIB)

  if(BUILD_TESTING)
    set(_node_test_dir "${CMAKE_BINARY_DIR}/node-capnp")
    set_target_properties(node_capnp PROPERTIES
      LIBRARY_OUTPUT_DIRECTORY "${_node_test_dir}")

    set(_node_capnp_source_dir
      "${PROJECT_SOURCE_DIR}/deps/node-capnp/src/node-capnp")
    set(_node_test_data
      binary
      flat
      packedbinary
      packedflat)
    list(TRANSFORM _node_test_data
      PREPEND "${_node_capnp_source_dir}/testdata/")
    set(_node_test_stamp "${_node_test_dir}/stage.stamp")
    add_custom_command(
      OUTPUT "${_node_test_stamp}"
      COMMAND "${CMAKE_COMMAND}" -E make_directory "${_node_test_dir}"
      COMMAND "${CMAKE_COMMAND}" -E copy_if_different
        "${_node_capnp_source_dir}/capnp.js"
        "${_node_capnp_source_dir}/capnp-test.js"
        "${_node_capnp_source_dir}/test.capnp"
        "${_node_test_dir}"
      COMMAND "${CMAKE_COMMAND}" -E copy_directory
        "${_node_capnp_source_dir}/testdata"
        "${_node_test_dir}/node-capnp/testdata"
      COMMAND "${CMAKE_COMMAND}" -E touch "${_node_test_stamp}"
      DEPENDS
        node_capnp
        "${_node_capnp_source_dir}/capnp.js"
        "${_node_capnp_source_dir}/capnp-test.js"
        "${_node_capnp_source_dir}/test.capnp"
        ${_node_test_data}
      COMMENT "Staging node-capnp tests"
      VERBATIM)
    add_custom_target(node_capnp_test_stage ALL DEPENDS "${_node_test_stamp}")

    add_test(NAME node-capnp
      COMMAND "${SANDSTORM_NODE_EXECUTABLE}" capnp-test.js)
    set_tests_properties(node-capnp PROPERTIES
      WORKING_DIRECTORY "${_node_test_dir}"
      ENVIRONMENT "NODE_PATH=${PROJECT_SOURCE_DIR}/src")
  endif()
endfunction()
