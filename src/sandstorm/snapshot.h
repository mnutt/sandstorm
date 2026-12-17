// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

#pragma once

#include "abstract-main.h"
#include <sandstorm/backend.capnp.h>

namespace sandstorm {

class SnapshotMain final: public AbstractMain {
public:
  explicit SnapshotMain(kj::ProcessContext& context): context(context) {}
  kj::MainFunc getMain() override;

private:
  kj::ProcessContext& context;
  bool run(kj::StringPtr grainDir);
};

// Only the backend chooses the grain directory. Run in a separate process
// so SQLite, compression and filesystem walks stay off the backend event loop.
void runSnapshot(kj::StringPtr grainDir, SnapshotRequest::Reader request,
                 SnapshotResult::Builder result);

}  // namespace sandstorm
