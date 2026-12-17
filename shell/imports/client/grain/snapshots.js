// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

import { Meteor } from "meteor/meteor";
import { Template } from "meteor/templating";
import { ReactiveVar } from "meteor/reactive-var";
import { Router } from "meteor/vlasky:galvanized-iron-router";
import { TAPi18n } from "/imports/tapi18n";
import { reloadGrainFrame } from "./grainview";

function request(grainId, operation, id = "") {
  // A restore may have committed before disconnect. Never replay it on reconnect.
  return new Promise((resolve, reject) => {
    Meteor.apply("grainSnapshots", [grainId, operation, id], { noRetry: true }, (err, result) => {
      if (err) reject(err);
      else resolve(result);
    });
  });
}

function snapshotTitle(item) {
  if (item.restoreVersion) {
    return TAPi18n.__("grains.snapshots.beforeRestore", String(item.restoreVersion));
  }
  if (item.beforeUpgrade) return TAPi18n.__("grains.snapshots.beforeUpgrade");
  return TAPi18n.__("grains.snapshots.manual");
}

Template.grainSnapshotsPopup.onCreated(function () {
  const grainId = globalThis.globalGrains.getActive().grainId();
  this.state = new ReactiveVar({ busy: true });

  this.refresh = async (undoVersion) => {
    this.state.set({ busy: true });
    try {
      const rows = await request(grainId, "list");
      if (this.view.isDestroyed) return;
      const snapshots = rows.map(item => ({
        id: item.id,
        version: item.version,
        date: new Date(item.created).toLocaleString(),
        title: snapshotTitle(item),
        added: globalThis.prettySize(item.addedBytes) || "0 B",
      }));
      this.state.set({ snapshots, undoVersion });
    } catch (err) {
      this.state.set({ error: err.reason || err.message });
    }
  };

  this.run = async (operation, id) => {
    this.state.set({ busy: true });
    let reload = operation === "create" || operation === "restore";
    try {
      const result = await request(grainId, operation, id);
      if (this.view.isDestroyed) return;
      if (operation === "copy") {
        this.data.reset();
        Router.go("/grain/" + result);
      } else {
        this.refresh(operation === "restore" ? result.version : undefined);
      }
    } catch (err) {
      // Account and quota checks happen before the app is stopped.
      if (err.error === 402 || err.error === 403) reload = false;
      this.state.set({ error: err.reason || err.message });
    } finally {
      if (reload) reloadGrainFrame(grainId);
    }
  };
  this.refresh();
});

Template.grainSnapshotsPopup.helpers({
  state() {
    return Template.instance().state.get();
  },
});

Template.grainSnapshotsPopup.events({
  "click button[name=create]"(event, instance) {
    instance.run("create");
  },

  "click button[name=restore]"(event, instance) {
    instance.state.set({ ...instance.state.get(), confirm: this, undoVersion: null });
  },

  "click button[name=cancelRollback]"(event, instance) {
    instance.state.set({ ...instance.state.get(), confirm: null });
  },

  "click button[name=confirmRollback]"(event, instance) {
    instance.run("restore", instance.state.get().confirm.id);
  },

  "click button[name=copy]"(event, instance) {
    instance.run("copy", this.id);
  },

  "click button[name=delete]"(event, instance) {
    if (window.confirm(TAPi18n.__("grains.snapshots.confirm", this.version, this.title))) {
      instance.run("delete", this.id);
    }
  },

  "click button[name=retry]"(event, instance) {
    instance.refresh();
  },
});
