include(SandstormCapnp)
include(SandstormFrontend)
include(SandstormInstall)
include(SandstormNodeCapnp)
include(SandstormPackaging)

set(_sandstorm_schema_relative_paths
  activity.capnp
  api-session-impl.capnp
  api-session.capnp
  appid-replacements-test.capnp
  appid-replacements.capnp
  backend.capnp
  tls.capnp
  bridge-proxy.capnp
  control-socket.capnp
  email-impl.capnp
  email.capnp
  grain.capnp
  hack-session.capnp
  identity-impl.capnp
  identity.capnp
  ip.capnp
  mime.capnp
  package.capnp
  payments.capnp
  persistentuiview.capnp
  powerbox.capnp
  sandstorm-http-bridge-internal.capnp
  sandstorm-http-bridge.capnp
  supervisor.capnp
  update-tool.capnp
  util.capnp
  web-publishing.capnp
  web-session.capnp
  app-index/app-index.capnp
  app-index/keybase-api.capnp
  app-index/submit.capnp
  test-app/test-app.capnp)

list(TRANSFORM _sandstorm_schema_relative_paths
  PREPEND "${CMAKE_CURRENT_SOURCE_DIR}/"
  OUTPUT_VARIABLE _sandstorm_schemas)

sandstorm_generate_capnp(_sandstorm_schema_sources _sandstorm_schema_headers
  ${_sandstorm_schemas})
add_library(sandstorm_schemas STATIC
  ${_sandstorm_schema_sources}
  ${_sandstorm_schema_headers})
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
  bridge-powerbox.c++
  bridge-proxy.c++
  cgroup2.c++
  config.c++
  fuse.c++
  gateway.c++
  gateway-http.c++
  id-to-text.c++
  maildir.c++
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
sandstorm_make_static(sandstorm)

sandstorm_add_executable(spk spk-standalone.c++)

sandstorm_add_executable(sandstorm-http-bridge sandstorm-http-bridge.c++)
sandstorm_make_static(sandstorm-http-bridge)

sandstorm_add_executable(update-tool update-tool.c++)
sandstorm_add_executable(fuse-test-bind fuse-test-bind.c++)

add_library(sandstorm_app_index STATIC
  app-index/indexer.c++
  app-index/keybase.c++)
target_link_libraries(sandstorm_app_index
  PUBLIC sandstorm_core
  PRIVATE sandstorm_warnings)
add_executable(app-index app-index/app-index.c++)
target_link_libraries(app-index PRIVATE
  sandstorm_app_index
  sandstorm_warnings)

sandstorm_add_executable(test-app test-app/test-app.c++)
sandstorm_make_static(test-app)
sandstorm_add_executable(meteor-testapp-hooks "${PROJECT_SOURCE_DIR}/meteor-testapp/app-hooks.c++")
sandstorm_make_static(meteor-testapp-hooks)

if(BUILD_TESTING)
  add_executable(sandstorm-maildir-fixture maildir-fixture.c++)
  target_link_libraries(sandstorm-maildir-fixture PRIVATE sandstorm_core)
  add_test(NAME sandstorm/maildir COMMAND python3
    "${CMAKE_CURRENT_SOURCE_DIR}/maildir-test.py" "$<TARGET_FILE:sandstorm-maildir-fixture>")
  add_test(NAME sandstorm/backup-filenames COMMAND python3
    "${CMAKE_CURRENT_SOURCE_DIR}/backup-filenames-test.py" "$<TARGET_FILE:sandstorm>")
  find_program(BWRAP_EXECUTABLE bwrap)
  if(BWRAP_EXECUTABLE)
    add_executable(sandstorm-backend-lifecycle-test backend-lifecycle-test.c++)
    target_link_libraries(sandstorm-backend-lifecycle-test PRIVATE sandstorm_core)
    add_test(NAME sandstorm/backend-lifecycle COMMAND "${BWRAP_EXECUTABLE}"
      --ro-bind / / --dev /dev --tmpfs /var --dir /var/sandstorm/grains --dir /var/sandstorm/tmp
      --setenv SANDSTORM_BACKEND_TEST_PRIVATE_VAR 1 -- "$<TARGET_FILE:sandstorm-backend-lifecycle-test>")
    add_executable(sandstorm-backend-upgrade-test backend-upgrade-test.c++ cgroup2-test.c++)
    target_link_libraries(sandstorm-backend-upgrade-test PRIVATE sandstorm_core CapnProto::kj-test)
    add_test(NAME sandstorm/backend-upgrade COMMAND "${BWRAP_EXECUTABLE}"
      --ro-bind / / --dev /dev --tmpfs /var --dir /var/sandstorm/grains
      --setenv SANDSTORM_UPGRADE_TEST_PRIVATE_VAR 1 -- "$<TARGET_FILE:sandstorm-backend-upgrade-test>")
  endif()
  foreach(_test IN ITEMS appid-replacements backup-metadata bridge-powerbox config gateway-boundary native-upload id-to-text util)
    set(_target "sandstorm-${_test}-test")
    add_executable("${_target}" "${_test}-test.c++")
    target_link_libraries("${_target}" PRIVATE
      sandstorm_core
      CapnProto::kj-test)
    add_test(NAME "sandstorm/${_test}" COMMAND "$<TARGET_FILE:${_target}>")
  endforeach()
endif()

if(SANDSTORM_BUILD_NODE_CAPNP)
  sandstorm_add_node_capnp()
endif()

sandstorm_install_native()
sandstorm_add_frontend_targets()
sandstorm_add_packaging_targets()
