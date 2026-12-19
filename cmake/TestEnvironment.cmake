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
  # Ninja creates output directories before executing the rule. Install
  # into a private cache first so Puppeteer never sees an empty install.
  set(cache "${CMAKE_BINARY_DIR}/browser-downloads/${product}")
  set(dir "${product}/linux-${_version}/${product}-linux64")
  set(ready "${_tests}/.browsers/${dir}/${product}")
  add_custom_command(
    OUTPUT "${ready}"
    COMMAND ${_env} sh -ec
      [=[test -x "$1" || (./node_modules/.bin/browsers install "$2" --path "$3" && cp -a "$3/$4/." "$5/")]=]
      sh "${ready}" "${product}@${_version}" "${cache}" "${dir}" "${_tests}/.browsers/${dir}"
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

include("${CMAKE_CURRENT_LIST_DIR}/pins/Fixtures.cmake")
add_custom_target(test-fixtures DEPENDS ${_fixtures})
add_custom_target(test-environment DEPENDS browser-tools test-fixtures)
