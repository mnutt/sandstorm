// Sandstorm - Personal Cloud Sandbox
// Copyright (c) 2020 Sandstorm Development Group, Inc. and contributors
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

import Crypto from "crypto";
import { inMeteor } from "/imports/server/async-helpers";
import { createAcmeAccount, installCertificate, renewCertificateNow } from "/imports/server/acme";
import { SandstormDb } from "/imports/sandstorm-db/db";
import { globalDb } from "/imports/db-deprecated";

import Capnp from "/imports/server/capnp";
const ShellCli = Capnp.importSystem("sandstorm/backend.capnp").ShellCli;

class ShellCliImpl {
  createAcmeAccount(directory, email, agreeToTerms) {
    return inMeteor(async () => {
      await createAcmeAccount(directory, email, agreeToTerms);
    });
  }

  setAcmeChallenge(module, options) {
    return inMeteor(async () => {
      options = SandstormDb.escapeMongoObject(JSON.parse(options));
      await globalDb.collections.settings.upsertAsync({ _id: "acmeChallenge" },
          { $set: { value: { module, options } } });
    });
  }

  installCertificate(key, certChain) {
    return inMeteor(async () => {
      // The gateway's TLS library can silently discard a mismatched private key.
      let leaf;
      let privateKey;
      try {
        leaf = new Crypto.X509Certificate(certChain);
      } catch {
        throw new Error("Expected a PEM certificate chain with the leaf certificate first.");
      }

      try {
        privateKey = Crypto.createPrivateKey(key);
      } catch {
        throw new Error("Expected an unencrypted PEM private key. Encrypted keys are unsupported.");
      }

      if (!leaf.checkPrivateKey(privateKey)) {
        throw new Error("The private key does not match the first certificate in the chain.");
      }

      await installCertificate(key, certChain, { requireGateway: true });
    });
  }

  renewCertificateNow() {
    return inMeteor(async () => {
      await renewCertificateNow();
    });
  }
}

export function makeShellCli() {
  return new Capnp.Capability(new ShellCliImpl, ShellCli);
}
