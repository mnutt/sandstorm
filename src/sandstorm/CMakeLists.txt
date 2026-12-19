include(SandstormFrontend)
include(SandstormInstall)
include(SandstormNodeCapnp)
include(SandstormPackaging)

# Compile all schemas together so imports and embedded HTML need no dependency scanner.
file(GLOB schemas CONFIGURE_DEPENDS "*.capnp" "test-app/*.capnp")
file(GLOB schema_inputs CONFIGURE_DEPENDS
  "*.html" "test-app/*.html" "${capnproto_SOURCE_DIR}/c++/src/capnp/*.capnp")
set(generated_dir "${CMAKE_BINARY_DIR}/generated")
set(generated_files)
foreach(schema IN LISTS schemas)
  file(RELATIVE_PATH path "${PROJECT_SOURCE_DIR}/src" "${schema}")
  list(APPEND generated_files "${generated_dir}/${path}.c++" "${generated_dir}/${path}.h")
endforeach()

add_custom_command(
  OUTPUT ${generated_files}
  COMMAND "${CMAKE_COMMAND}" -E make_directory "${generated_dir}/sandstorm/test-app"
  COMMAND capnp_tool compile
    -o "$<TARGET_FILE:capnpc_cpp>:${generated_dir}"
    --src-prefix "${PROJECT_SOURCE_DIR}/src"
    -I "${PROJECT_SOURCE_DIR}/src"
    -I "${capnproto_SOURCE_DIR}/c++/src"
    ${schemas}
  DEPENDS ${schemas} ${schema_inputs} capnp_tool capnpc_cpp
  COMMENT "Generating Sandstorm schemas"
  VERBATIM)

add_library(sandstorm_schemas STATIC ${generated_files})
target_include_directories(sandstorm_schemas PUBLIC
  "${CMAKE_BINARY_DIR}/generated"
  "${PROJECT_SOURCE_DIR}/src")
target_link_libraries(sandstorm_schemas PUBLIC
  sandstorm_build_options
  CapnProto::capnp-rpc)

add_library(sandstorm_core STATIC
  appid-replacements.c++
  backend.c++
  backup.c++
  bridge-proxy.c++
  cgroup2.c++
  config.c++
  fuse.c++
  gateway.c++
  id-to-text.c++
  release-signature.c++
  sandbox.c++
  send-fd.c++
  smtp-proxy.c++
  spk.c++
  supervisor.c++
  union-fs.c++
  util.c++
  util/http.c++
  web-session-bridge.c++
  "${PROJECT_SOURCE_DIR}/src/joyent-http/http_parser.c++"
  "${SANDSTORM_BPF_FILTER_HEADER}")
add_dependencies(sandstorm_core sandstorm_seccomp_filter)
target_include_directories(sandstorm_core PUBLIC
  "${PROJECT_SOURCE_DIR}/src"
  "${CMAKE_BINARY_DIR}/generated")
target_link_libraries(sandstorm_core
  PUBLIC
    sandstorm_build_options
    sandstorm_schemas
  PRIVATE
    sandstorm_warnings
    CapnProto::capnp-json
    capnpc
    CapnProto::kj-http
    CapnProto::kj-tls
    CapnProto::kj-gzip
    sodium
    sandstorm_seccomp
    "${CMAKE_DL_LIBS}"
    rt)

function(sandstorm_add_executable target source)
  add_executable("${target}" "${source}")
  target_link_libraries("${target}" PRIVATE
    sandstorm_core
    sandstorm_warnings)
endfunction()

function(sandstorm_make_static target)
  if(SANDSTORM_STATIC_RUNTIME_BINARIES)
    target_link_options("${target}" PRIVATE -static)
    set_target_properties("${target}" PROPERTIES
      LINK_SEARCH_START_STATIC ON
      LINK_SEARCH_END_STATIC ON)
  endif()
endfunction()

sandstorm_add_executable(sandstorm run-bundle.c++)
target_link_libraries(sandstorm PRIVATE sodium)
sandstorm_make_static(sandstorm)

sandstorm_add_executable(spk spk-standalone.c++)

sandstorm_add_executable(sandstorm-http-bridge sandstorm-http-bridge.c++)
sandstorm_make_static(sandstorm-http-bridge)

sandstorm_add_executable(fuse-test-bind fuse-test-bind.c++)

sandstorm_add_executable(test-app test-app/test-app.c++)
sandstorm_make_static(test-app)

if(BUILD_TESTING)
  foreach(_test IN ITEMS appid-replacements id-to-text release-signature util)
    set(_target "sandstorm-${_test}-test")
    add_executable("${_target}" "${_test}-test.c++")
    target_link_libraries("${_target}" PRIVATE
      sandstorm_core
      CapnProto::kj-test)
    add_test(NAME "sandstorm/${_test}" COMMAND "$<TARGET_FILE:${_target}>")
  endforeach()
  target_link_libraries(sandstorm-id-to-text-test PRIVATE sodium)
endif()

if(SANDSTORM_BUILD_NODE_CAPNP)
  sandstorm_add_node_capnp()
endif()

sandstorm_install_native()
sandstorm_add_frontend_targets()
sandstorm_add_packaging_targets()
