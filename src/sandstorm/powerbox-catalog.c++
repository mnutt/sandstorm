// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2014 Sandstorm Development Group, Inc. and contributors
// All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

#include "powerbox-catalog.h"
#include <kj/vector.h>
#include <set>
#include <map>

namespace sandstorm {
namespace {

using Definition = spk::PowerboxCatalog::TypeDefinition;

struct Member {
  kj::String text;
  kj::Vector<uint64_t> fieldTypes;
  bool unionCase = false;
};

struct TypeGraph {
  kj::Vector<capnp::Schema> pending;
  std::map<uint64_t, uint> indexes;

  uint64_t add(capnp::Schema schema) {
    auto id = schema.getProto().getId();
    if (indexes.emplace(id, pending.size()).second) pending.add(schema.getGeneric());
    return id;
  }
};

kj::String typeName(capnp::Type type, TypeGraph& graph, kj::Vector<uint64_t>& refs) {
  if (type.isList()) {
    return kj::str("List(", typeName(type.asList().getElementType(), graph, refs), ")");
  }
  kj::Maybe<capnp::Schema> named;
  if (type.isStruct()) named = type.asStruct();
  if (type.isInterface()) named = type.asInterface();
  if (type.isEnum()) named = type.asEnum();
  KJ_IF_MAYBE(schema, named) {
    refs.add(graph.add(*schema));
    return kj::str(schema->getUnqualifiedName());
  }
  refs.add(0);
  static const char* const names[] = {"Void", "Bool", "Int8", "Int16", "Int32", "Int64",
    "UInt8", "UInt16", "UInt32", "UInt64", "Float32", "Float64", "Text", "Data"};
  auto kind = static_cast<uint>(type.which());
  return kj::str(kind < kj::size(names) ? names[kind] : "AnyPointer");
}

kj::String describeField(capnp::StructSchema::Field field, TypeGraph& graph, Member& member) {
  return kj::str(field.getProto().getName(), ": ", typeName(field.getType(), graph, member.fieldTypes));
}

kj::String signatureType(capnp::StructSchema schema, TypeGraph& graph, Member& member) {
  // Only inline parameter and result lists have compiler-generated structs with no scope.
  if (schema.getProto().getScopeId() != 0) return typeName(schema, graph, member.fieldTypes);
  auto fields = KJ_MAP(field, schema.getFields()) { return describeField(field, graph, member); };
  return kj::str("(", kj::strArray(fields, ", "), ")");
}

void collectMethods(capnp::InterfaceSchema schema, std::set<uint64_t>& seen,
                    TypeGraph& graph, kj::Vector<Member>& members) {
  if (!seen.insert(schema.getProto().getId()).second) return;
  for (auto method: schema.getMethods()) {
    auto& member = members.add();
    auto params = signatureType(method.getParamType(), graph, member);
    auto results = method.isStreaming() ? kj::str("stream")
                                        : signatureType(method.getResultType(), graph, member);
    member.text = kj::str(method.getProto().getName(), params.startsWith("(") ? "" : " ",
                          params, " -> ", results);
  }
  for (auto parent: schema.getSuperclasses()) collectMethods(parent, seen, graph, members);
}

kj::Vector<Member> describeMembers(capnp::Schema schema, TypeGraph& graph) {
  kj::Vector<Member> members;
  if (schema.getProto().isInterface()) {
    std::set<uint64_t> seen;
    collectMethods(schema.asInterface(), seen, graph, members);
  } else if (schema.getProto().isStruct()) {
    for (auto field: schema.asStruct().getFields()) {
      auto& member = members.add();
      member.text = describeField(field, graph, member);
      member.unionCase = field.getProto().getDiscriminantValue() != capnp::schema::Field::NO_DISCRIMINANT;
    }
  } else {
    for (auto item: schema.asEnum().getEnumerants()) members.add().text = kj::str(item.getProto().getName());
  }
  return members;
}

}  // namespace

void describePowerboxCatalog(spk::PowerboxCatalog::Builder catalog,
                             kj::ArrayPtr<const PowerboxTagSchema> declarations) {
  TypeGraph graph;
  auto tags = catalog.initTags(declarations.size());
  for (auto i: kj::indices(declarations)) {
    const auto& decl = declarations[i];
    tags[i].setId(graph.add(decl.type));
    tags[i].setName(decl.name);
    KJ_IF_MAYBE(payload, decl.payload) { tags[i].setValueTypeId(graph.add(*payload)); }
  }

  // Describing a member may append another type. Recording IDs before walking their fields
  // makes cycles ordinary references and avoids recursion through chains of definitions.
  kj::Vector<kj::Vector<Member>> bodies;
  for (uint i = 0; i < graph.pending.size(); ++i) {
    bodies.add(describeMembers(graph.pending[i], graph));
  }
  auto types = catalog.initTypes(bodies.size());
  for (auto i: kj::indices(bodies)) {
    auto schema = graph.pending[i];
    auto type = types[i];
    type.setId(schema.getProto().getId());
    type.setName(schema.getUnqualifiedName());
    type.setKind(schema.getProto().isInterface() ? Definition::Kind::INTERFACE_TYPE :
        schema.getProto().isEnum() ? Definition::Kind::ENUM_TYPE : Definition::Kind::STRUCT_TYPE);
    auto members = type.initMembers(bodies[i].size());
    for (auto j: kj::indices(members)) {
      auto& member = bodies[i][j];
      members[j].setText(member.text);
      members[j].setFieldTypes(member.fieldTypes.asPtr());
      members[j].setUnionCase(member.unionCase);
    }
  }

  // Preserve the existing display strings for shells that only read tag summaries.
  for (auto tag: tags) {
    auto root = graph.indexes.at(tag.getId());
    if (graph.pending[root].getProto().isInterface()) {
      auto methods = tag.initMethods(bodies[root].size());
      for (auto i: kj::indices(methods)) methods.set(i, bodies[root][i].text);
    }
    if (tag.getValueTypeId() != 0) {
      auto& fields = bodies[graph.indexes.at(tag.getValueTypeId())];
      auto output = tag.initFields(fields.size());
      for (auto i: kj::indices(output)) output.set(i, fields[i].text);
    }
  }
}

}  // namespace sandstorm
