// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2017 Sandstorm Development Group, Inc. and contributors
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

#include "bridge-powerbox.h"
#include <capnp/message.h>

namespace sandstorm {
namespace {

enum class Comparison {
  MATCH,    // A null on either side matches.
  COVERS,   // Is the first query at least as general as the second?
};

bool compareValue(capnp::AnyPointer::Reader query, capnp::AnyPointer::Reader other,
                  Comparison mode);

bool compareStruct(capnp::AnyStruct::Reader query, capnp::AnyStruct::Reader other,
                   Comparison mode) {
  auto a = query.getDataSection();
  auto b = other.getDataSection();
  // Older encodings omit trailing default fields.
  for (size_t i = 0; i < kj::max(a.size(), b.size()); ++i) {
    if ((i < a.size() ? a[i] : 0) != (i < b.size() ? b[i] : 0)) return false;
  }
  auto fields = query.getPointerSection();
  auto values = other.getPointerSection();
  for (auto i: kj::indices(fields)) {
    if (!compareValue(fields[i], i < values.size() ? values[i] : capnp::AnyPointer::Reader(),
                      mode)) return false;
  }
  return true;
}

bool compareValue(capnp::AnyPointer::Reader query, capnp::AnyPointer::Reader other,
                  Comparison mode) {
  if (query.isNull()) return true;
  if (other.isNull()) return mode == Comparison::MATCH;
  if (query.isStruct() && other.isStruct()) {
    return compareStruct(query.getAs<capnp::AnyStruct>(), other.getAs<capnp::AnyStruct>(), mode);
  }
  if (!query.isList() || !other.isList()) return false;
  auto a = query.getAs<capnp::AnyList>();
  auto b = other.getAs<capnp::AnyList>();
  if (a.getElementSize() != b.getElementSize()) return false;
  if (a.getElementSize() != capnp::ElementSize::INLINE_COMPOSITE) {
    return a.equals(b) == capnp::Equality::EQUAL;
  }

  for (auto needed: a.as<capnp::List<capnp::AnyStruct>>()) {
    bool found = false;
    for (auto supplied: b.as<capnp::List<capnp::AnyStruct>>()) {
      if (compareStruct(needed, supplied, mode)) {
        found = true;
        break;
      }
    }
    if (!found) return false;
  }
  return true;
}

bool compareDescriptor(PowerboxDescriptor::Reader query, PowerboxDescriptor::Reader other,
                       Comparison mode) {
  for (auto needed: query.getTags()) {
    bool found = false;
    for (auto supplied: other.getTags()) {
      if (needed.getId() == supplied.getId() &&
          compareValue(needed.getValue(), supplied.getValue(), mode)) {
        found = true;
        break;
      }
    }
    if (!found) return false;
  }
  return true;
}

bool apiMatches(capnp::List<PowerboxDescriptor>::Reader query,
                spk::BridgeConfig::PowerboxApi::Reader api) {
  capnp::MallocMessageBuilder message;
  auto offer = message.initRoot<PowerboxDescriptor>();
  auto tag = offer.initTags(1)[0];
  tag.setId(capnp::typeId<ApiSession>());
  tag.getValue().setAs<ApiSession::PowerboxTag>(api.getTag());

  kj::Vector<PowerboxDescriptor::Reader> accepted;
  kj::Vector<PowerboxDescriptor::Reader> excluded;
  for (auto clause: query) {
    if (!compareDescriptor(clause, offer, Comparison::MATCH)) continue;
    switch (clause.getQuality()) {
      case PowerboxDescriptor::MatchQuality::PREFERRED:
      case PowerboxDescriptor::MatchQuality::ACCEPTABLE:
        accepted.add(clause);
        break;
      default:
        excluded.add(clause);
        break;
    }
  }
  // The best quality among equally specific or incomparable clauses wins.
  for (auto positive: accepted) {
    bool allowed = true;
    for (auto negative: excluded) {
      if (compareDescriptor(positive, negative, Comparison::COVERS) &&
          !compareDescriptor(negative, positive, Comparison::COVERS)) {
        allowed = false;
        break;
      }
    }
    if (allowed) return true;
  }
  return false;
}

}  // namespace

kj::Vector<spk::BridgeConfig::PowerboxApi::Reader> selectPowerboxApis(
    capnp::List<spk::BridgeConfig::PowerboxApi>::Reader apis,
    capnp::List<PowerboxDescriptor>::Reader query, capnp::List<bool>::Reader permissions) {
  kj::Vector<spk::BridgeConfig::PowerboxApi::Reader> selected;
  for (auto api: apis) {
    auto required = api.getPermissions();
    bool permitted = true;
    for (auto i: kj::indices(required)) {
      if (required[i] && (i >= permissions.size() || !permissions[i])) {
        permitted = false;
        break;
      }
    }
    if (permitted && apiMatches(query, api)) selected.add(api);
  }
  return selected;
}

}  // namespace sandstorm
