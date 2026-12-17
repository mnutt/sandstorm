// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

import { Meteor } from "meteor/meteor";
import { Template } from "meteor/templating";
import { ReactiveVar } from "meteor/reactive-var";
import { Tracker } from "meteor/tracker";
import { Router } from "meteor/vlasky:galvanized-iron-router";
import { TAPi18n } from "/imports/tapi18n";
import { onOverlayBlur } from "/imports/client/overlay-focus";
import { reloadGrainFrame } from "./grainview";

function request(grainId, operation, id = "", title = "") {
  // A restore may have committed before disconnect. Never replay it on reconnect.
  return new Promise((resolve, reject) => {
    Meteor.apply("grainSnapshots", [grainId, operation, id, title], { noRetry: true }, (err, result) => {
      if (err) reject(err);
      else resolve(result);
    });
  });
}

function snapshotTitle(item) {
  if (item.title) return item.title;
  if (item.restoreVersion) {
    return TAPi18n.__("grains.snapshots.beforeRestore", String(item.restoreVersion));
  }
  if (item.beforeUpgrade) return TAPi18n.__("grains.snapshots.beforeUpgrade");
  return TAPi18n.__("grains.snapshots.manual");
}

Template.grainSnapshotsPopup.onCreated(function () {
  const grainId = globalThis.globalGrains.getActive().grainId();
  this.state = new ReactiveVar({ busy: true });
  this.editing = new ReactiveVar(null);
  this.editTitle = (id) => {
    this.editing.set(id);
    Tracker.afterFlush(() => {
      if (this.view.isDestroyed || this.editing.get() !== id) return;
      const input = this.find("input.snapshot-title-input");
      if (input) {
        input.focus();
        input.select();
      }
    });
  };

  this.renameError = new ReactiveVar(false);
  this.saveTitle = async (item, value) => {
    if (this.editing.get() === item.id) this.editing.set(null);
    const title = value.trim();
    const previous = item.title.get();
    if (!title || title === previous) return;

    // Update only this cell so blur won't replace the button being clicked.
    this.renameError.set(false);
    item.title.set(title);
    try {
      await request(grainId, "rename", item.id, title);
    } catch (err) {
      if (item.title.get() === title) {
        item.title.set(previous);
        this.renameError.set(true);
      }
    }
  };

  this.refresh = async ({ editId, undoVersion } = {}) => {
    this.state.set({ busy: true });
    try {
      const rows = await request(grainId, "list");
      if (this.view.isDestroyed) return;
      const snapshots = rows.map(item => ({
        id: item.id,
        version: item.version,
        date: new Date(item.created).toLocaleString(),
        title: new ReactiveVar(snapshotTitle(item)),
        added: globalThis.prettySize(item.addedBytes) || "0 B",
      }));
      this.state.set({ snapshots, undoVersion });
      if (editId) this.editTitle(editId);
    } catch (err) {
      this.state.set({ error: err.reason || err.message });
    }
  };

  this.run = async (operation, id) => {
    this.state.set({ busy: true });
    this.renameError.set(false);
    let reload = operation === "create" || operation === "restore";
    try {
      const result = await request(grainId, operation, id);
      if (this.view.isDestroyed) return;
      if (operation === "copy") {
        this.data.reset();
        Router.go("/grain/" + result);
      } else if (operation === "create") {
        this.refresh({ editId: result.id });
      } else if (operation === "restore") {
        this.refresh({ undoVersion: result.version });
      } else {
        this.refresh();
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
  editingTitle() {
    return Template.instance().editing.get() === this.id;
  },

  renameError() {
    return Template.instance().renameError.get();
  },

  state() {
    return Template.instance().state.get();
  },
});

Template.grainSnapshotsPopup.events({
  "click .edit-snapshot-title"(event, instance) {
    instance.editTitle(this.id);
  },

  "keydown .snapshot-title-input"(event) {
    if (event.isComposing) return;
    if (event.key === "Escape" || event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      if (event.key === "Escape") event.currentTarget.value = this.title.get();
      event.currentTarget.blur();
    }
  },

  "blur .snapshot-title-input"(event, instance) {
    onOverlayBlur(event, value => instance.saveTitle(this, value));
  },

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
    if (window.confirm(TAPi18n.__("grains.snapshots.confirm", this.version, this.title.get()))) {
      instance.run("delete", this.id);
    }
  },

  "click button[name=retry]"(event, instance) {
    instance.refresh();
  },
});
