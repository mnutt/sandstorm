function(sandstorm_add_packaging_targets)
  set(_package_dir "${CMAKE_BINARY_DIR}/packages")
  set(_spk_stage "${_package_dir}/spk-stage")
  file(MAKE_DIRECTORY "${_package_dir}")

  # These two SPKs are test fixtures. Use fast compression only for their xz subprocesses.
  set(_pack_test_spk "${CMAKE_COMMAND}" -E env XZ_OPT=-0 -- "$<TARGET_FILE:spk>" pack)

  set(_test_app_source "${PROJECT_SOURCE_DIR}/src/sandstorm/test-app")
  set(_test_app_stage "${_spk_stage}/sandstorm/test-app")
  set(_test_app_stage_stamp "${_test_app_stage}/.staged")
  set(_test_app_html
    "${_test_app_source}/test-app.html"
    "${_test_app_source}/test-powerbox.html"
    "${_test_app_source}/shutdown.html"
    "${_test_app_source}/static-index.html")
  add_custom_command(
    OUTPUT "${_test_app_stage_stamp}"
    BYPRODUCTS "${_test_app_stage}/test-app" "${_test_app_stage}/test-app.capnp"
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${_test_app_stage}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different
      "$<TARGET_FILE:test-app>"
      "${_test_app_source}/test-app.capnp"
      ${_test_app_html}
      "${_test_app_stage}"
    COMMAND "${CMAKE_COMMAND}" -E touch "${_test_app_stage_stamp}"
    DEPENDS
      test-app
      "${_test_app_source}/test-app.capnp"
      ${_test_app_html}
    COMMENT "Staging the Sandstorm test app package"
    VERBATIM)

  set(_test_app_spk "${_package_dir}/test-app.spk")
  add_custom_command(
    OUTPUT "${_test_app_spk}"
    COMMAND ${_pack_test_spk}
      -k "${_test_app_source}/test-app.key"
      -I "${PROJECT_SOURCE_DIR}/src"
      -I "${capnproto_SOURCE_DIR}/c++/src"
      -I "${_spk_stage}"
      -p "${_test_app_stage}/test-app.capnp:pkgdef"
      "${_test_app_spk}"
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    DEPENDS spk "${_test_app_stage_stamp}" "${_test_app_source}/test-app.key"
    COMMENT "Packing test-app.spk"
    VERBATIM)
  add_custom_target(test-app-spk DEPENDS "${_test_app_spk}")

  add_custom_target(test-app-dev
    COMMAND "$<TARGET_FILE:spk>" dev
      -I "${PROJECT_SOURCE_DIR}/src"
      -I "${capnproto_SOURCE_DIR}/c++/src"
      -I "${_spk_stage}"
      -p "${_test_app_stage}/test-app.capnp:pkgdef"
    DEPENDS spk "${_test_app_stage_stamp}"
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    USES_TERMINAL
    COMMENT "Running the Sandstorm test app in development mode"
    VERBATIM)

  if(NOT SANDSTORM_BUILD_FRONTEND OR NOT TARGET shell-build)
    return()
  endif()

  include(MeteorRuntime)
  sandstorm_meteor_runtime(shell-runtime "${CMAKE_BINARY_DIR}/shell-build"
    "${SANDSTORM_SHELL_BUILD_STAMP}" _shell_runtime)

  set(_meteor_testapp_source "${PROJECT_SOURCE_DIR}/meteor-testapp")
  set(_meteor_testapp_work "${_package_dir}/meteor-testapp-root")
  set(_meteor_testapp_stage "${_meteor_testapp_work}/.meteor-spk")
  set(_meteor_testapp_stage_stamp "${_package_dir}/meteor-testapp-stage.stamp")
  file(GLOB _bundle_capnp_schemas CONFIGURE_DEPENDS
    "${capnproto_SOURCE_DIR}/c++/src/capnp/*.capnp"
    "${PROJECT_SOURCE_DIR}/src/sandstorm/*.capnp")
  file(GLOB_RECURSE _meteor_testapp_sources CONFIGURE_DEPENDS
    "${_meteor_testapp_source}/capnp/*"
    "${_meteor_testapp_source}/client/*"
    "${_meteor_testapp_source}/server/*"
    "${_meteor_testapp_source}/rspack.config.js"
    "${PROJECT_SOURCE_DIR}/shell/packages/accounts-sandstorm/*")
  list(APPEND _meteor_testapp_sources
    "${_meteor_testapp_source}/.meteor/packages"
    "${_meteor_testapp_source}/.meteor/platforms"
    "${_meteor_testapp_source}/.meteor/release"
    "${_meteor_testapp_source}/.meteor/versions")
  list(FILTER _meteor_testapp_sources EXCLUDE REGEX
    "/(node_modules|\.meteor/local|_build|build-assets|build-chunks)/")
  file(CONFIGURE OUTPUT "${_package_dir}/meteor-testapp-sources.txt"
    CONTENT "@_meteor_testapp_sources@" @ONLY)
  list(APPEND _meteor_testapp_sources "${_package_dir}/meteor-testapp-sources.txt")
  set(_app_npm "${_meteor_testapp_source}/node_modules/.cmake-installed")
  set(_app_build "${_meteor_testapp_stage}/bundle/main.js")
  add_custom_command(
    OUTPUT "${_app_npm}"
    COMMAND "${SANDSTORM_METEOR_EXECUTABLE}" npm install
    COMMAND "${CMAKE_COMMAND}" -E touch "${_app_npm}"
    WORKING_DIRECTORY "${_meteor_testapp_source}"
    DEPENDS "${_meteor_testapp_source}/package.json"
      "${_meteor_testapp_source}/package-lock.json"
      "${_meteor_testapp_source}/.meteor/release"
      "${SANDSTORM_METEOR_DEV_BUNDLE}/bin/node"
    COMMENT "Installing Meteor test app dependencies"
    VERBATIM)
  add_custom_command(
    OUTPUT "${_app_build}"
    COMMAND "${SANDSTORM_METEOR_EXECUTABLE}" build --directory "${_meteor_testapp_stage}" --server-only
    WORKING_DIRECTORY "${_meteor_testapp_source}"
    DEPENDS "${_app_npm}" ${_meteor_testapp_sources}
    COMMENT "Building the Meteor test application"
    VERBATIM)
  sandstorm_meteor_runtime(meteor-testapp-runtime "${_meteor_testapp_stage}"
    "${_app_build}" _app_runtime)

  add_custom_command(
    OUTPUT "${_meteor_testapp_stage_stamp}"
    BYPRODUCTS "${_meteor_testapp_stage}/runtime/bin/node"
      "${_meteor_testapp_stage}/runtime/node_modules/capnp.node"
      "${_meteor_testapp_work}/sandstorm-pkgdef.capnp"
    COMMAND "${CMAKE_COMMAND}" -E make_directory "${_meteor_testapp_work}"
    COMMAND "${CMAKE_COMMAND}" -E copy_if_different
      "${_meteor_testapp_source}/sandstorm-pkgdef.capnp"
      "${_meteor_testapp_work}/sandstorm-pkgdef.capnp"
    # The package definition maps this directory to /usr/include in the grain.
    COMMAND "${CMAKE_COMMAND}" -E rm -rf "${_meteor_testapp_work}/capnp"
    COMMAND "${CMAKE_COMMAND}" -E copy_directory
      "${_meteor_testapp_source}/capnp" "${_meteor_testapp_work}/capnp"
    COMMAND "${CMAKE_COMMAND}" -E env
      "SANDSTORM_METEOR_TESTAPP_STAGE_DIR=${_meteor_testapp_stage}"
      "SANDSTORM_CAPNP_JS=${node_capnp_SOURCE_DIR}/src/node-capnp/capnp.js"
      "SANDSTORM_CAPNP_SCHEMAS=${capnproto_SOURCE_DIR}/c++/src/capnp"
      "SANDSTORM_CAPNP_NODE=$<TARGET_FILE:node_capnp>"
      --modify "PATH=path_list_prepend:${SANDSTORM_METEOR_DEV_BUNDLE}/bin" --
      "${_meteor_testapp_source}/scripts/stage-runtime-cmake.sh"
    COMMAND "${CMAKE_COMMAND}" -E touch "${_meteor_testapp_stage_stamp}"
    DEPENDS
      node_capnp
      ${_bundle_capnp_schemas}
      "${node_capnp_SOURCE_DIR}/src/node-capnp/capnp.js"
      "${_app_runtime}"
      "${_meteor_testapp_source}/scripts/stage-runtime-cmake.sh"
      "${_meteor_testapp_source}/scripts/start.js"
      "${_meteor_testapp_source}/sandstorm-pkgdef.capnp"
    COMMENT "Staging the Meteor system-test application"
    VERBATIM)
  add_custom_target(meteor-testapp-stage DEPENDS "${_meteor_testapp_stage_stamp}")

  set(_meteor_testapp_spk "${_package_dir}/meteor-testapp.spk")
  add_custom_command(
    OUTPUT "${_meteor_testapp_spk}"
    COMMAND ${_pack_test_spk}
      -k "${_meteor_testapp_source}/meteor-testapp.key"
      -I "${PROJECT_SOURCE_DIR}/src"
      -I "${capnproto_SOURCE_DIR}/c++/src"
      "${_meteor_testapp_spk}"
    WORKING_DIRECTORY "${_meteor_testapp_work}"
    DEPENDS
      spk sandstorm-http-bridge
      "${_meteor_testapp_stage_stamp}"
      "${_meteor_testapp_source}/meteor-testapp.key"
    COMMENT "Packing meteor-testapp.spk"
    VERBATIM)
  add_custom_target(meteor-testapp-spk DEPENDS "${_meteor_testapp_spk}")

  add_custom_target(meteor-testapp-dev
    COMMAND "$<TARGET_FILE:spk>" dev
      -I "${PROJECT_SOURCE_DIR}/src"
      -I "${capnproto_SOURCE_DIR}/c++/src"
      -s /opt/sandstorm
    DEPENDS spk sandstorm-http-bridge "${_meteor_testapp_stage_stamp}"
    WORKING_DIRECTORY "${_meteor_testapp_work}"
    USES_TERMINAL
    COMMENT "Running the Meteor test application in development mode"
    VERBATIM)

  find_program(SANDSTORM_TAR_EXECUTABLE NAMES tar REQUIRED)
  find_program(SANDSTORM_XZ_EXECUTABLE NAMES xz REQUIRED)

  include(RuntimeDependencies)
  set(_bundle_dir "${CMAKE_BINARY_DIR}/bundle")
  set(_bundle_stamp "${CMAKE_BINARY_DIR}/bundle.stamp")
  add_custom_command(
    OUTPUT "${_bundle_stamp}"
    BYPRODUCTS "${_bundle_dir}/sandstorm" "${_bundle_dir}/git-revision"
      "${_bundle_dir}/bin/sandstorm-http-bridge" "${_bundle_dir}/main.js"
    COMMAND "${CMAKE_COMMAND}" -E env
      "SANDSTORM_CAPNP_SCHEMAS=${capnproto_SOURCE_DIR}/c++/src/capnp"
      "CC=${CMAKE_C_COMPILER}"
      "SANDSTORM_SOURCE_ROOT=${PROJECT_SOURCE_DIR}"
      "SANDSTORM_NATIVE_STAGE=${CMAKE_BINARY_DIR}/stage"
      "SANDSTORM_SHELL_BUILD_DIR=${CMAKE_BINARY_DIR}/shell-build"
      "SANDSTORM_BUNDLE_DIR=${_bundle_dir}"
      "SANDSTORM_MONGO_DIR=${CMAKE_BINARY_DIR}/runtime/bin"
      "SANDSTORM_WORK_DIR=${CMAKE_BINARY_DIR}/bundle-work"
      "${PROJECT_SOURCE_DIR}/make-bundle-cmake.sh"
    COMMAND "${CMAKE_COMMAND}" -E touch "${_bundle_stamp}"
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    DEPENDS
      ${_mongo_bins}
      "${_shell_runtime}"
      "${SANDSTORM_NATIVE_STAGE_STAMP}"
      "${PROJECT_SOURCE_DIR}/make-bundle-cmake.sh"
      "${PROJECT_SOURCE_DIR}/find-meteor-dev-bundle.sh"
      "${PROJECT_SOURCE_DIR}/localedata-C"
      "${PROJECT_SOURCE_DIR}/keys/release-keyring.gpg"
      "${PROJECT_SOURCE_DIR}/keys/release-key-fingerprint"
      "${PROJECT_SOURCE_DIR}/meteor-bundle-main.js"
      ${_bundle_capnp_schemas}
    COMMENT "Assembling the Sandstorm bundle"
    VERBATIM)
  add_custom_target(bundle DEPENDS "${_bundle_stamp}")

  function(_sandstorm_add_tarball target suffix fast)
    set(_output "${_package_dir}/sandstorm-${SANDSTORM_BUILD}${suffix}.tar.xz")
    add_custom_command(
      OUTPUT "${_output}"
      COMMAND "${CMAKE_COMMAND}"
        "-DBUNDLE_DIR=${_bundle_dir}"
        "-DOUTPUT_FILE=${_output}"
        "-DBUILD_NUMBER=${SANDSTORM_BUILD}"
        "-DTAR=${SANDSTORM_TAR_EXECUTABLE}"
        "-DXZ=${SANDSTORM_XZ_EXECUTABLE}"
        "-DFAST=${fast}"
        -P "${PROJECT_SOURCE_DIR}/cmake/CreateTarball.cmake"
      DEPENDS "${_bundle_stamp}" "${PROJECT_SOURCE_DIR}/cmake/CreateTarball.cmake"
      COMMENT "Creating ${_output}"
      VERBATIM)
    add_custom_target("${target}" DEPENDS "${_output}")
  endfunction()

  _sandstorm_add_tarball(package "" FALSE)
  _sandstorm_add_tarball(package-fast "-fast" TRUE)

  set(_fast_package
    "${_package_dir}/sandstorm-${SANDSTORM_BUILD}-fast.tar.xz")
  add_custom_target(install-local
    COMMAND "${PROJECT_SOURCE_DIR}/install.sh" "${_fast_package}"
    DEPENDS package-fast
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    USES_TERMINAL
    COMMENT "Installing the locally-built Sandstorm package"
    VERBATIM)

  add_custom_target(update-local
    COMMAND sudo sandstorm update "${_fast_package}"
    DEPENDS package-fast
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    USES_TERMINAL
    COMMENT "Updating the local Sandstorm installation"
    VERBATIM)

  add_custom_target(release-gate-update-signature
    COMMAND "${PROJECT_SOURCE_DIR}/tests/release-gates/update-signature.sh" "${_bundle_dir}"
    DEPENDS bundle
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    USES_TERMINAL
    VERBATIM)

  include(TestEnvironment)
  add_custom_target(release-gate-upgrade-308
    COMMAND "${CMAKE_COMMAND}" -E env
      "SANDSTORM_UPGRADE_GATE_BUNDLE=${_fast_package}"
      "SANDSTORM_METEOR_TESTAPP_PATH=${_meteor_testapp_spk}"
      --modify "PATH=path_list_prepend:${SANDSTORM_METEOR_DEV_BUNDLE}/bin" --
      "${PROJECT_SOURCE_DIR}/tests/release-gates/upgrade-from-308.sh"
    DEPENDS package-fast meteor-testapp-spk test-environment
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    USES_TERMINAL
    VERBATIM)

  add_custom_target(system-test
    COMMAND "${CMAKE_COMMAND}" -E env
      "SANDSTORM_NODE_MODULES_DIR=${CMAKE_BINARY_DIR}/stage/node_modules"
      "SANDSTORM_METEOR_TESTAPP_PATH=${_meteor_testapp_spk}"
      "SANDSTORM_TEST_DEPS_READY=1"
      "${PROJECT_SOURCE_DIR}/tests/run-local.sh"
      "${_fast_package}"
      "${_test_app_spk}"
    DEPENDS package-fast test-app-spk meteor-testapp-spk test-environment
    WORKING_DIRECTORY "${PROJECT_SOURCE_DIR}"
    USES_TERMINAL
    COMMENT "Running Sandstorm system tests"
    VERBATIM)
endfunction()
