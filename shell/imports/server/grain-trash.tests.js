import assert from "node:assert/strict";
import { Meteor } from "meteor/meteor";
import { Mongo } from "meteor/mongo";
import "/imports/server/grain-server";

describe("system grain trash confirmation", function () {
  it("leaves a provider running when an admin marks it between the read and write", async function () {
    const grains = new Mongo.Collection(null);
    await grains.insertAsync({ _id: "provider", userId: "owner", title: "Provider" });
    const db = { managedGrainOwners: async id => [id], collections: { grains: {
      find: (...args) => grains.find(...args),
      async updateAsync(...args) {
        await grains.updateAsync("provider", { $set: { systemPowerboxGrant: "system-first" } });
        return grains.updateAsync(...args);
      },
    } } };
    let shutdown = false;
    const connection = {
      sandstormDb: db,
      sandstormBackend: { shutdownGrain() { shutdown = true; } },
    };
    const handlers = Meteor.server.method_handlers || Meteor.server.methodHandlers;
    await assert.rejects(handlers.moveGrainsToTrash.call({ connection, userId: "owner" }, ["provider"]),
        err => err.error === "confirm-system-grain-trash");
    assert.equal((await grains.findOneAsync("provider")).trashed, undefined);
    assert.equal(shutdown, false);
  });
});
