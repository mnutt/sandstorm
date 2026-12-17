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

import { Meteor } from "meteor/meteor";
import { Match, check } from "meteor/check";

import { PersistentImpl, hashSturdyRef } from "/imports/server/persistent";
import { atDeadline, SandstormPermissions } from "/imports/sandstorm-permissions/permissions";
import { NetworkGrant, addressToString, connectTcp, listenTcp, listenUdp, sendUdp } from "./ip-sockets.mjs";
import Capnp from "/imports/server/capnp";

const IpRpc = Capnp.importSystem("sandstorm/ip.capnp");

function networkGrant(db, template) {
  const requirements = [...(template.requirements || [])];
  if (template.parentToken) requirements.push({ tokenValid: template.parentToken });
  return new NetworkGrant(async revoke => {
    const proof = await SandstormPermissions.observeRequirements(db, requirements, revoke);
    if (!proof.permissions) {
      proof.observeHandle?.stop();
      throw new Meteor.Error(403, "Network access has ended.");
    }
    return () => proof.observeHandle?.stop();
  }, revoke => template.expires ? atDeadline(+template.expires, revoke) : null, Capnp.sameCapability);
}

class PersistentIpGrant extends PersistentImpl {
  constructor(db, saveTemplate) {
    super(db, saveTemplate);
    this.db = db;
    this.grant = networkGrant(db, saveTemplate);
    this.close = this.grant.retain();
  }

  async save(params) {
    const lease = await this.grant.acquire();
    try {
      lease.signal.throwIfAborted();
      const result = await super.save(params);
      if (lease.signal.aborted) {
        await this.db.removeApiTokens({ _id: hashSturdyRef(result.sturdyRef) });
        lease.signal.throwIfAborted();
      }
      return result;
    } finally {
      lease.release();
    }
  }
}

class IpInterfaceImpl extends PersistentIpGrant {
  listenTcp(portNum, port) { return listenTcp(this.grant, portNum, port); }
  listenUdp(portNum, port) { return listenUdp(this.grant, portNum, port); }
}

// TODO(cleanup): Meteor.startup() needed because 00-startup.js runs *after* code in subdirectories
//   (ugh).
Meteor.startup(() => {
  globalThis.globalFrontendRefRegistry.register({
    frontendRefField: "ipInterface",
    typeId: IpRpc.IpInterface.typeId,

    restore(db, saveTemplate) {
      return new Capnp.Capability(new IpInterfaceImpl(db, saveTemplate),
                                  IpRpc.PersistentIpInterface);
    },

    validate(db, session, value) {
      check(value, true);

      if (!session.userId) {
        throw new Meteor.Error(403, "Not logged in.");
      }

      return {
        descriptor: { tags: [{ id: IpRpc.IpInterface.typeId }] },
        requirements: [{ userIsAdmin: session.userId }],
        frontendRef: value,
      };
    },

    async query(db, userId, value) {
      const user = userId && await Meteor.users.findOneAsync(userId, { fields: { isAdmin: 1 } });
      if (user && user.isAdmin) {
        return [
          {
            _id: "frontendref-ipinterface",
            frontendRef: { ipInterface: true },
            cardTemplate: "ipInterfacePowerboxCard",
          },
        ];
      } else {
        return [];
      }
    },
  });
});

class IpNetworkImpl extends PersistentIpGrant {
  constructor(db, saveTemplate, tls) {
    super(db, saveTemplate);
    this.tls = tls;
  }

  getRemoteHost(address) {
    // Note that TLS typically authenticates hostnames, not raw IP addresses. So if `this.tls`
    // is true, then the returned `IpRemoteHost` will likely refuse to make any connections.
    // However, we keep that code path active because there is in principle no reason why it
    // should always fail, and we wish to allow for a possible future in which we let users
    // specify custom certificate authorities, in which case it might be more likely for TLS
    // to be expected to authenticate raw IP addresses.

    return { host: new IpRemoteHostImpl(this.grant, addressToString(address), this.tls) };
  }

  getRemoteHostByName(address) {
    return { host: new IpRemoteHostImpl(this.grant, address, this.tls) };
  }
}

// TODO(cleanup): Meteor.startup() needed because 00-startup.js runs *after* code in subdirectories
//   (ugh).
Meteor.startup(() => {
  globalThis.globalFrontendRefRegistry.register({
    frontendRefField: "ipNetwork",
    typeId: IpRpc.IpNetwork.typeId,

    restore(db, saveTemplate, value) {
      return new Capnp.Capability(
        new IpNetworkImpl(db, saveTemplate, "tls" in value.encryption),
        IpRpc.PersistentIpNetwork);
    },

    validate(db, session, value) {
      check(value, { encryption: Match.OneOf({ none: null }, { tls: null }) });

      if (!session.userId) {
        throw new Meteor.Error(403, "Not logged in.");
      }

      return {
        descriptor: {
          tags: [
            {
              id: IpRpc.IpNetwork.typeId,
              value: Capnp.serialize(
                IpRpc.IpNetwork.PowerboxTag,
                value),
            },
          ],
        },
        requirements: [{ userIsAdmin: session.userId }],
        frontendRef: value,
      };
    },

    async query(db, userId, value) {
      let encryption = { none: null };
      if (value) {
        encryption = Capnp.parse(IpRpc.IpNetwork.PowerboxTag, value).encryption || encryption;
      }

      const user = userId && await Meteor.users.findOneAsync(userId, { fields: { isAdmin: 1 } });
      if (user && user.isAdmin) {
        return [
          {
            _id: "frontendref-ipnetwork",
            frontendRef: { ipNetwork: { encryption } },
            cardTemplate: "ipNetworkPowerboxCard",
          },
        ];
      } else {
        return [];
      }
    },
  });
});

class IpRemoteHostImpl {
  constructor(grant, address, tls) {
    this.grant = grant;
    this.close = grant.retain();
    this.address = address;
    this.tls = tls;
  }

  getTcpPort(portNum) {
    return { port: {
      connect: downstream => connectTcp(this.grant, this.address, portNum, this.tls, downstream),
      close: this.grant.retain(),
    } };
  }

  getUdpPort(portNum) {
    if (this.tls) {
      const error = new Error("Datagram Transport Layer Security is not yet supported");
      error.kjType = "unimplemented";
      throw error;
    }

    return { port: {
      send: (message, target) => sendUdp(this.grant, this.address, portNum, message, target),
      close: this.grant.retain(),
    } };
  }
}
