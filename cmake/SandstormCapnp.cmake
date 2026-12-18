# Follow literal imports transitively, including cycles. Re-scan when a
# schema changes so additions and removals update Ninja's dependency graph.
function(_sandstorm_schema_inputs schema result)
  set(pending "${schema}")
  set(inputs)
  while(pending)
    list(POP_FRONT pending file)
    if(file IN_LIST inputs)
      continue()
    endif()
    list(APPEND inputs "${file}")
    set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${file}")
    get_filename_component(dir "${file}" DIRECTORY)
    file(READ "${file}" text)
    string(REGEX REPLACE "#[^\n]*" "" text "${text}")
    string(REGEX MATCHALL "(import|embed)[ \t\r\n]+\"[^\"]+\"" refs "${text}")
    foreach(ref IN LISTS refs)
      string(REGEX REPLACE [[^[^"]+"([^"]+)"]] "\\1" path "${ref}")
      if(path MATCHES "^/capnp/")
        set(path "${capnproto_SOURCE_DIR}/c++/src${path}")
      elseif(IS_ABSOLUTE "${path}")
        set(path "${PROJECT_SOURCE_DIR}/src${path}")
      else()
        cmake_path(ABSOLUTE_PATH path BASE_DIRECTORY "${dir}" NORMALIZE)
      endif()
      if(ref MATCHES "^import")
        list(APPEND pending "${path}")
      else()
        list(APPEND inputs "${path}")
      endif()
    endforeach()
  endwhile()
  set(${result} "${inputs}" PARENT_SCOPE)
endfunction()

function(sandstorm_generate_capnp output_sources output_headers)
  set(_source_root "${PROJECT_SOURCE_DIR}/src")
  set(_output_root "${CMAKE_BINARY_DIR}/generated")
  file(MAKE_DIRECTORY "${_output_root}")

  set(_sources)
  set(_headers)
  foreach(_schema IN LISTS ARGN)
    file(RELATIVE_PATH _relative_schema "${_source_root}" "${_schema}")
    set(_output_base "${_output_root}/${_relative_schema}")
    get_filename_component(_output_dir "${_output_base}" DIRECTORY)
    file(MAKE_DIRECTORY "${_output_dir}")

    set(_source "${_output_base}.c++")
    set(_header "${_output_base}.h")
    _sandstorm_schema_inputs("${_schema}" _inputs)
    add_custom_command(
      OUTPUT "${_source}" "${_header}"
      COMMAND $<TARGET_FILE:capnp_tool> compile
        -o "$<TARGET_FILE:capnpc_cpp>:${_output_root}"
        --src-prefix "${_source_root}"
        -I "${_source_root}"
        -I "${capnproto_SOURCE_DIR}/c++/src"
        "${_schema}"
      DEPENDS ${_inputs} capnp_tool capnpc_cpp
      COMMENT "Compiling Cap'n Proto schema ${_relative_schema}"
      VERBATIM)
    list(APPEND _sources "${_source}")
    list(APPEND _headers "${_header}")
  endforeach()

  set_source_files_properties(${_sources} ${_headers} PROPERTIES GENERATED TRUE)
  set(${output_sources} "${_sources}" PARENT_SCOPE)
  set(${output_headers} "${_headers}" PARENT_SCOPE)
endfunction()
