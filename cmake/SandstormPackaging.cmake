function(sandstorm_add_packaging_targets)
  set(_package_dir "${CMAKE_BINARY_DIR}/packages")
  file(MAKE_DIRECTORY "${_package_dir}")

  if(NOT SANDSTORM_BUILD_FRONTEND OR NOT TARGET shell-build)
    return()
  endif()

  include(MeteorRuntime)
  sandstorm_meteor_runtime(shell-runtime "${CMAKE_BINARY_DIR}/shell-build"
    "${SANDSTORM_SHELL_BUILD_STAMP}" _shell_runtime)

  file(GLOB _bundle_capnp_schemas CONFIGURE_DEPENDS
    "${capnproto_SOURCE_DIR}/c++/src/capnp/*.capnp"
    "${PROJECT_SOURCE_DIR}/src/sandstorm/*.capnp")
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

endfunction()
