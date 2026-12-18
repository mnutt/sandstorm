include(GNUInstallDirs)

function(sandstorm_install_native)
  set(_native_targets
    sandstorm
    spk
    sandstorm-http-bridge
    capnp_tool
    capnpc_cpp
    capnpc_capnp)

  install(TARGETS ${_native_targets}
    RUNTIME DESTINATION "${CMAKE_INSTALL_BINDIR}"
    COMPONENT native)

  set(_sandstorm_node_schemas
    activity.capnp
    api-session-impl.capnp
    api-session.capnp
    backend.capnp
    email-impl.capnp
    email.capnp
    grain.capnp
    hack-session.capnp
    identity-impl.capnp
    identity.capnp
    ip.capnp
    package.capnp
    payments.capnp
    persistentuiview.capnp
    powerbox.capnp
    supervisor.capnp
    util.capnp
    web-session.capnp)
  list(TRANSFORM _sandstorm_node_schemas
    PREPEND "${CMAKE_CURRENT_SOURCE_DIR}/")
  install(FILES ${_sandstorm_node_schemas}
    DESTINATION node_modules/sandstorm
    COMPONENT node)

  set(_capnp_node_schemas
    c++.capnp
    persistent.capnp
    rpc-twoparty.capnp
    rpc.capnp
    schema.capnp
    stream.capnp)
  list(TRANSFORM _capnp_node_schemas
    PREPEND "${capnproto_SOURCE_DIR}/c++/src/capnp/")
  install(FILES ${_capnp_node_schemas}
    DESTINATION node_modules/capnp
    COMPONENT node)

  if(SANDSTORM_BUILD_NODE_CAPNP)
    install(TARGETS node_capnp
      LIBRARY DESTINATION node_modules
      COMPONENT node)
    install(FILES
      "${node_capnp_SOURCE_DIR}/src/node-capnp/capnp.js"
      DESTINATION node_modules
      COMPONENT node)
    set(_node_inputs node_capnp "${node_capnp_SOURCE_DIR}/src/node-capnp/capnp.js")
  endif()

  set(_node_stamp "${CMAKE_BINARY_DIR}/stage/.node.stamp")
  add_custom_command(
    OUTPUT "${_node_stamp}"
    COMMAND "${CMAKE_COMMAND}" --install "${CMAKE_BINARY_DIR}"
      --prefix "${CMAKE_BINARY_DIR}/stage" --component node
    COMMAND "${CMAKE_COMMAND}" -E touch "${_node_stamp}"
    DEPENDS ${_node_inputs} ${_sandstorm_node_schemas} ${_capnp_node_schemas}
      "${CMAKE_CURRENT_FUNCTION_LIST_FILE}"
    COMMENT "Staging Node addon and schemas"
    VERBATIM)
  set(SANDSTORM_NODE_STAGE_STAMP "${_node_stamp}" PARENT_SCOPE)

  set(_native_stage_stamp "${CMAKE_BINARY_DIR}/stage/.native.stamp")
  add_custom_command(
    OUTPUT "${_native_stage_stamp}"
    COMMAND "${CMAKE_COMMAND}" --install "${CMAKE_BINARY_DIR}"
      --prefix "${CMAKE_BINARY_DIR}/stage"
      --component native
    COMMAND "${CMAKE_COMMAND}" -E touch "${_native_stage_stamp}"
    DEPENDS ${_native_targets} "${_node_stamp}" "${CMAKE_CURRENT_FUNCTION_LIST_FILE}"
    COMMENT "Staging native Sandstorm build outputs"
    VERBATIM)
  add_custom_target(stage-native DEPENDS "${_native_stage_stamp}")
  set(SANDSTORM_NATIVE_STAGE_STAMP "${_native_stage_stamp}" PARENT_SCOPE)
endfunction()
