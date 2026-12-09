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
#include <capnp/compiler/module-loader.h>
#include <capnp/message.h>
#include <kj/vector.h>
#include <set>
#include <map>

namespace sandstorm {
namespace {

using Definition = spk::PowerboxCatalog::TypeDefinition;

struct Member {
  kj::Vector<kj::String> parts;
  kj::Vector<uint64_t> fieldTypes;
  kj::Vector<uint32_t> offsets;
  uint32_t size = 0;
  bool unionCase = false;

  void append(kj::StringPtr text, uint64_t id = 0) {
    if (id != 0) {
      offsets.add(size);
      fieldTypes.add(id);
    }
    size += text.size();
    parts.add(kj::str(text));
  }
};

struct TypeGraph {
  const capnp::SchemaLoader& loader;
  kj::Vector<capnp::Schema> pending;
  std::map<uint64_t, uint> indexes;

  uint64_t add(capnp::Schema schema) {
    auto id = schema.getProto().getId();
    if (indexes.emplace(id, pending.size()).second) pending.add(loader.getUnbound(id));
    return id;
  }
};

using Parameters = capnp::List<capnp::schema::Node::Parameter>::Reader;

void describeType(capnp::Type type, TypeGraph& graph, Member& member, Parameters implicit);

void describeNamedType(capnp::Schema scope, capnp::Schema binding, TypeGraph& graph,
                       Member& member, Parameters implicit) {
  auto proto = scope.getProto();
  if (proto.getIsGeneric()) {
    KJ_IF_MAYBE(parent, graph.loader.tryGet(proto.getScopeId())) {
      if (parent->getProto().getIsGeneric()) {
        describeNamedType(*parent, binding, graph, member, implicit);
        member.append(".");
      }
    }
  }
  member.append(scope.getUnqualifiedName(), graph.add(scope));
  auto params = proto.getParameters();
  if (params.size()) {
    auto args = binding.getBrandArgumentsAtScope(proto.getId());
    member.append("(");
    for (auto i: kj::indices(params)) {
      if (i) member.append(", ");
      describeType(args[i], graph, member, implicit);
    }
    member.append(")");
  }
}

void describeType(capnp::Type type, TypeGraph& graph, Member& member, Parameters implicit) {
  if (type.isList()) {
    member.append("List(");
    describeType(type.asList().getElementType(), graph, member, implicit);
    member.append(")");
    return;
  }
  kj::Maybe<capnp::Schema> named;
  if (type.isStruct()) named = type.asStruct();
  if (type.isInterface()) named = type.asInterface();
  if (type.isEnum()) named = type.asEnum();
  KJ_IF_MAYBE(schema, named) {
    describeNamedType(*schema, *schema, graph, member, implicit);
    return;
  }
  if (type.isAnyPointer()) {
    KJ_IF_MAYBE(param, type.getBrandParameter()) {
      member.append(graph.loader.get(param->scopeId).getProto().getParameters()[param->index].getName());
      return;
    }
    KJ_IF_MAYBE(param, type.getImplicitParameter()) {
      member.append(implicit[param->index].getName());
      return;
    }
  }
  static const char* const names[] = {"Void", "Bool", "Int8", "Int16", "Int32", "Int64",
    "UInt8", "UInt16", "UInt32", "UInt64", "Float32", "Float64", "Text", "Data"};
  auto kind = static_cast<uint>(type.which());
  member.append(kind < kj::size(names) ? names[kind] : "AnyPointer");
}

void describeField(capnp::StructSchema::Field field, TypeGraph& graph, Member& member,
                   Parameters implicit = {}) {
  member.append(field.getProto().getName());
  member.append(": ");
  describeType(field.getType(), graph, member, implicit);
}

void signatureType(capnp::StructSchema schema, TypeGraph& graph, Member& member, Parameters implicit) {
  if (schema.getProto().getScopeId() != 0) {
    describeType(schema, graph, member, implicit);
  } else {
    member.append("(");
    for (auto field: schema.getFields()) {
      if (field.getIndex()) member.append(", ");
      describeField(field, graph, member, implicit);
    }
    member.append(")");
  }
}

capnp::StructSchema methodStruct(capnp::StructSchema type, capnp::schema::Brand::Reader brand,
                                 capnp::InterfaceSchema owner, TypeGraph& graph) {
  auto proto = type.getProto();
  if (proto.getScopeId() != 0 || !proto.getParameters().size()) return type;
  // The compiler declares method-local parameters on each inline struct. Bind those names
  // explicitly, keeping any enclosing interface bindings (including inherited ones).
  capnp::MallocMessageBuilder message;
  auto bound = message.initRoot<capnp::schema::Brand>();
  auto original = brand.getScopes();
  auto scopes = bound.initScopes(original.size() + 1);
  for (auto i: kj::indices(original)) scopes.setWithCaveats(i, original[i]);
  auto local = scopes[original.size()];
  local.setScopeId(proto.getId());
  auto args = local.initBind(proto.getParameters().size());
  for (auto i: kj::indices(args)) {
    args[i].initType().initAnyPointer().initImplicitMethodParameter().setParameterIndex(i);
  }
  return graph.loader.get(proto.getId(), bound, owner).asStruct();
}

void collectMethods(capnp::InterfaceSchema schema, std::set<uint64_t>& seen,
                    TypeGraph& graph, kj::Vector<Member>& members) {
  if (!seen.insert(schema.getProto().getId()).second) return;
  for (auto method: schema.getMethods()) {
    auto& member = members.add();
    auto implicit = method.getProto().getImplicitParameters();
    member.append(method.getProto().getName());
    if (implicit.size()) {
      auto names = KJ_MAP(param, implicit) { return param.getName(); };
      member.append(kj::str(" [", kj::strArray(names, ", "), "]"));
    }
    auto proto = method.getProto();
    auto params = methodStruct(method.getParamType(), proto.getParamBrand(), schema, graph);
    if (params.getProto().getScopeId() != 0) member.append(" ");
    signatureType(params, graph, member, implicit);
    member.append(" -> ");
    if (method.isStreaming()) member.append("stream");
    else signatureType(methodStruct(method.getResultType(), proto.getResultBrand(), schema, graph),
                       graph, member, implicit);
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
      describeField(field, graph, member);
      member.unionCase = field.getProto().getDiscriminantValue() != capnp::schema::Field::NO_DISCRIMINANT;
    }
  } else {
    for (auto item: schema.asEnum().getEnumerants()) members.add().append(item.getProto().getName());
  }
  return members;
}

class SchemaErrors final: public capnp::compiler::GlobalErrorReporter {
public:
  void addError(const kj::ReadableDirectory&, kj::PathPtr path, SourcePos start, SourcePos,
                kj::StringPtr message) override {
    KJ_FAIL_REQUIRE("invalid public tag schema", path.toString(), start.line + 1, message);
  }
  bool hadErrors() override { return false; }
};

capnp::Type resolveType(capnp::compiler::Compiler::CompiledType scope, kj::StringPtr name) {
  KJ_IF_MAYBE(dot, name.findFirst('.')) {
    return resolveType(KJ_REQUIRE_NONNULL(scope.getMember(kj::heapString(name.slice(0, *dot))),
                                         "unknown public tag scope", name).clone(), name.slice(*dot + 1));
  }
  auto type = KJ_REQUIRE_NONNULL(scope.getMember(name), "unknown public tag type", name).clone();
  return KJ_REQUIRE_NONNULL(type.getSchema(), "expected a type", name);
}

}  // namespace

void describePowerboxCatalog(spk::PowerboxCatalog::Builder catalog,
                             kj::ArrayPtr<const PowerboxTagSchema> declarations,
                             kj::StringPtr sourceDir, kj::ArrayPtr<const kj::StringPtr> imports) {
  auto fs = kj::newDiskFilesystem();
  auto base = fs->getCurrentPath().evalNative(sourceDir);
  SchemaErrors errors;
  kj::Vector<kj::Own<const kj::ReadableDirectory>> dirs;
  capnp::compiler::ModuleLoader modules(errors);
  for (auto path: imports) {
    KJ_IF_MAYBE(dir, fs->getRoot().tryOpenSubdir(fs->getCurrentPath().evalNative(path))) {
      modules.addImportPath(**dir);
      dirs.add(kj::mv(*dir));
    }
  }
  capnp::compiler::Compiler compiler(capnp::compiler::Compiler::DROP_ANNOTATIONS);
  TypeGraph graph{compiler.getLoader(), {}, {}};
  auto tags = catalog.initTags(declarations.size());
  std::set<uint64_t> ids;
  for (auto i: kj::indices(declarations)) {
    const auto& decl = declarations[i];
    kj::Maybe<capnp::compiler::Module&> module;
    if (decl.file.startsWith("/")) {
      auto path = kj::Path::parse(decl.file.slice(1));
      for (auto& dir: dirs) {
        module = modules.loadModule(*dir, path);
        if (module != nullptr) break;
      }
    } else {
      module = modules.loadModule(fs->getRoot(), base.evalNative(decl.file));
    }
    auto scope = compiler.add(KJ_REQUIRE_NONNULL(module, "public tag schema not found", decl.file));
    auto type = resolveType(scope.getRoot(), decl.name);
    KJ_REQUIRE(type.isStruct() || type.isInterface(), "expected an interface or struct", decl.name);
    auto id = type.isStruct() ? graph.add(type.asStruct()) : graph.add(type.asInterface());
    KJ_REQUIRE(ids.insert(id).second, "duplicate public tag", decl.name);
    tags[i].setId(id);
    tags[i].setName(decl.name);
    KJ_IF_MAYBE(payload, decl.payload) {
      KJ_REQUIRE(type.isInterface(), "only interface tags can override the payload type");
      tags[i].setValueTypeId(graph.add(resolveType(scope.getRoot(), *payload).asStruct()));
    } else if (type.isStruct()) {
      tags[i].setValueTypeId(id);
    }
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
    auto parameters = KJ_MAP(param, schema.getProto().getParameters()) { return param.getName(); };
    type.setName(parameters.size() ? kj::str(schema.getUnqualifiedName(), "(", kj::strArray(parameters, ", "), ")")
                                   : kj::str(schema.getUnqualifiedName()));
    type.setKind(schema.getProto().isInterface() ? Definition::Kind::INTERFACE_TYPE :
        schema.getProto().isEnum() ? Definition::Kind::ENUM_TYPE : Definition::Kind::STRUCT_TYPE);
    auto members = type.initMembers(bodies[i].size());
    for (auto j: kj::indices(members)) {
      auto& member = bodies[i][j];
      members[j].setText(kj::strArray(member.parts, ""));
      members[j].setTypeOffsets(member.offsets.asPtr());
      members[j].setFieldTypes(member.fieldTypes.asPtr());
      members[j].setUnionCase(member.unionCase);
    }
  }

  // Preserve the existing display strings for shells that only read tag summaries.
  for (auto tag: tags) {
    auto root = graph.indexes.at(tag.getId());
    if (graph.pending[root].getProto().isInterface()) {
      auto methods = tag.initMethods(bodies[root].size());
      for (auto i: kj::indices(methods)) methods.set(i, types[root].getMembers()[i].getText());
    }
    if (tag.getValueTypeId() != 0) {
      auto fields = types[graph.indexes.at(tag.getValueTypeId())].getMembers();
      auto output = tag.initFields(fields.size());
      for (auto i: kj::indices(output)) output.set(i, fields[i].getText());
    }
  }
}

}  // namespace sandstorm
