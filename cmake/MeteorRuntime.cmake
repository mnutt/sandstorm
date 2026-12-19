# Meteor's generated server installs native modules inside the bundle. A
# rebuild replaces that directory, so repeat installation only after a new
# Meteor build or a change to the runtime recipe or toolchain.
function(sandstorm_meteor_runtime target directory build_stamp result)
  set(server "${directory}/bundle/programs/server")
  set(stamp "${directory}/.runtime-ready")
  set(bin "${SANDSTORM_METEOR_DEV_BUNDLE}/bin")
  set(npm "${CMAKE_COMMAND}" -E env "METEOR_NPM_REBUILD_FLAGS= "
    --modify "PATH=path_list_prepend:${bin}"
    --modify "PATH=path_list_prepend:${SANDSTORM_METEOR_DEV_BUNDLE}/lib/node_modules/.bin"
    -- "${bin}/npm")
  # The test app retains its retry policy and tree validation in stage-runtime.sh.
  set(audit)
  if(target STREQUAL "shell-runtime")
    set(audit COMMAND ${npm} audit --omit=dev --audit-level=high)
  endif()
  add_custom_command(
    OUTPUT "${stamp}"
    BYPRODUCTS "${server}/node_modules/underscore/package.json"
    COMMAND chmod u+w package.json npm-shrinkwrap.json
    COMMAND ${npm} pkg set overrides.tar=8.0.5 dependencies.underscore=1.13.8
      dependencies.node-gyp=12.4.0 dependencies.@mapbox/node-pre-gyp=2.0.3
    COMMAND ${npm} install --omit=dev --no-audit
    ${audit}
    COMMAND "${CMAKE_COMMAND}" -E touch "${stamp}"
    WORKING_DIRECTORY "${server}"
    DEPENDS "${build_stamp}" "${bin}/npm" "${bin}/node" "${CMAKE_CURRENT_FUNCTION_LIST_FILE}"
    COMMENT "Installing production dependencies for ${target}"
    VERBATIM)
  add_custom_target(${target} DEPENDS "${stamp}")
  set(${result} "${stamp}" PARENT_SCOPE)
endfunction()
