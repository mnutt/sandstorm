# Sandstorm - Personal Cloud Sandbox
# Copyright (c) 2026 Sandstorm contributors
# All rights reserved.
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#   http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

@0xbdfe4f3ea3cbf630;
$import "/capnp/c++.capnp".namespace("sandstorm::local");

struct VatId {
  id @0 :UInt64;  # Connection identity local to one RPC system.
}

struct Provision {
  token @0 :Data;
}

struct Contact {
  token @0 :Data;
  grainId @1 :Text;
  instance @2 :UInt64;  # A new supervisor connection invalidates any cached route.
}
