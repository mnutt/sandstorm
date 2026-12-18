cmake_minimum_required(VERSION 3.25)
include("${CMAKE_CURRENT_LIST_DIR}/../SandstormCapnp.cmake")

set(root "${CMAKE_CURRENT_BINARY_DIR}/schema-inputs")
file(MAKE_DIRECTORY "${root}/src")
set(PROJECT_SOURCE_DIR "${root}")
file(WRITE "${root}/src/root.capnp" [=[
# import "comment.capnp"
const example :Text = "escaped \"quote\" # import \"fake.capnp\""; using A = import "a.capnp";
using B = import "/b.capnp";
]=])
file(WRITE "${root}/src/a.capnp" "using B = import \"b.capnp\";\n")
file(WRITE "${root}/src/b.capnp" [=[
using Root = import "root.capnp";
const data :Data = embed "body.html";
]=])
_sandstorm_schema_inputs("${root}/src/root.capnp" inputs)
list(SORT inputs)
set(expected "${root}/src/a.capnp" "${root}/src/b.capnp" "${root}/src/body.html" "${root}/src/root.capnp")
if(NOT inputs STREQUAL expected)
  message(FATAL_ERROR "Unexpected schema inputs: ${inputs}")
endif()
