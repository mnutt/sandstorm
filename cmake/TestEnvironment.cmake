# Prepare the same resources the standalone runner would fetch, so CI can
# overlap downloads with compilation. Leave test execution uncached.
set(_tests "${PROJECT_SOURCE_DIR}/tests")
set(_bin "${SANDSTORM_METEOR_DEV_BUNDLE}/bin")
set(_env "${CMAKE_COMMAND}" -E env --modify "PATH=path_list_prepend:${_bin}" --)
set(_installed "${_tests}/node_modules/.cmake-installed")
add_custom_command(
  OUTPUT "${_installed}"
  COMMAND ${_env} "${_bin}/npm" ci --no-fund --no-audit
  COMMAND "${CMAKE_COMMAND}" -E touch "${_installed}"
  WORKING_DIRECTORY "${_tests}"
  DEPENDS "${_tests}/package.json" "${_tests}/package-lock.json"
    "${PROJECT_SOURCE_DIR}/shell/.meteor/release" "${_bin}/npm" "${_bin}/node"
  COMMENT "Installing system test dependencies"
  VERBATIM)
add_custom_target(test-node-dependencies DEPENDS "${_installed}")

# The runner is the source of truth for the supported browser version.
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_tests}/run-tests.sh")
file(STRINGS "${_tests}/run-tests.sh" _pin REGEX "^chrome_version=[0-9.]+$")
string(REPLACE "chrome_version=" "" _version "${_pin}")
if(NOT _version)
  message(FATAL_ERROR "Missing Chrome version in tests/run-tests.sh")
endif()
set(_browsers)
foreach(product chrome chromedriver)
  set(ready "${_tests}/.browsers/${product}-${_version}.ready")
  add_custom_command(
    OUTPUT "${ready}"
    COMMAND ${_env} ./node_modules/.bin/browsers install "${product}@${_version}"
      --path "${_tests}/.browsers"
    COMMAND "${CMAKE_COMMAND}" -E touch "${ready}"
    WORKING_DIRECTORY "${_tests}"
    DEPENDS test-node-dependencies
    COMMENT "Preparing ${product} ${_version}"
    VERBATIM)
  list(APPEND _browsers "${ready}")
endforeach()
add_custom_target(browser-tools DEPENDS test-node-dependencies ${_browsers})

function(sandstorm_test_fixture name sha256)
  set(path "${_tests}/assets/${name}.spk")
  add_custom_command(
    OUTPUT "${path}"
    COMMAND "${CMAKE_COMMAND}" "-DURL=https://dl.sandstorm.org/testapps/${name}.spk"
      "-DOUTPUT=${path}" "-DSHA256=${sha256}" -P "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/Download.cmake"
    DEPENDS "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/Download.cmake"
    COMMENT "Preparing ${name}.spk"
    VERBATIM)
  set(_fixtures ${_fixtures} "${path}" PARENT_SCOPE)
endfunction()

sandstorm_test_fixture(ssjekyll5 c551ac859564c996bf301627481b727334a2801ddf6a1165b71714e6be5fe0b6)
sandstorm_test_fixture(ssjekyll6 851f6e25c527b3c713c8424573b0214ae254a8eb107e8a8a90076d60649615e8)
sandstorm_test_fixture(ssjekyll7 9bb0068c51f20fea26688db0fc0647bee6ea42e5105668ede3af104dcea199c1)
add_custom_target(test-fixtures DEPENDS ${_fixtures})
add_custom_target(test-environment DEPENDS browser-tools test-fixtures)
