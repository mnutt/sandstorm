import { Meteor } from "meteor/meteor";
import { Template } from "meteor/templating";
import { Tracker } from "meteor/tracker";
import { ReactiveVar } from "meteor/reactive-var";
import { Router } from "meteor/vlasky:galvanized-iron-router";

import { GrainView } from "/imports/client/grain/grainview";
import { moveGrainsToTrash } from "/imports/client/grain/trash";
import { globalDb } from "/imports/db-deprecated";
import { SandstormDb, SYSTEM_GRAIN_OWNER } from "/imports/sandstorm-db/db";
import { indexBy } from "/imports/shared/collection-utils";
import { TAPi18n } from "/imports/tapi18n";

const grains = globalDb.collections.grains;
const active = { userId: SYSTEM_GRAIN_OWNER, trashed: { $exists: false } };
const order = { sort: { title: 1, _id: 1 } };

function actionsForApp(appId) {
  return globalDb.collections.userActions.find({ userId: SYSTEM_GRAIN_OWNER, appId }).fetch();
}

Template.newAdminSystemGrains.onCreated(function () {
  this.subscribe("adminSystemGrains");
  this.subscribe("adminSystemApps");
  this.autorun(() => {
    const appIds = globalDb.userActions(SYSTEM_GRAIN_OWNER).map(action => action.appId);
    for (const appId of new Set(appIds)) this.subscribe("appIndex", appId);
  });
  this.error = new ReactiveVar("");
  this.showCreate = new ReactiveVar(false);
  this.dismissCreate = () => {
    if (!this.creating.get()) {
      this.showCreate.set(false);
      this.error.set("");
      this.find(".create-system-grain")?.focus();
    }
  };
  this.creating = new ReactiveVar(false);
  this.selectedAppId = new ReactiveVar("");
  this.autorun(() => {
    const packageIds = grains.find(active, { fields: { packageId: 1 } }).map(grain => grain.packageId);
    if (packageIds.length) this.subscribe("adminPackages", [...new Set(packageIds)]);
  });
});

Template.newAdminSystemGrains.helpers({
  apps() {
    const installed = indexBy(globalDb.userActions(SYSTEM_GRAIN_OWNER).fetch(), "appId");
    return Object.values(installed).map(action => ({
      _id: action.appId,
      packageId: action.packageId,
      version: action.appMarketingVersion?.defaultText || action.appVersion,
      appVersion: action.appVersion,
      title: action.appTitle?.defaultText || SandstormDb.appNameFromActionName(action.title?.defaultText),
    })).sort((a, b) => a.title.localeCompare(b.title));
  },
  updateUrl() {
    const entry = globalDb.collections.appIndex.findOne(this._id);
    const source = globalDb.getSetting("appIndexUrl");
    if (source && entry?.versionNumber > this.appVersion) {
      const url = source + "/packages/" + entry.packageId;
      return Router.path("install", { packageId: entry.packageId }, { query: { url } });
    }
    return null;
  },
  canUpgradeGrains() {
    return grains.findOne({
      userId: SYSTEM_GRAIN_OWNER, appId: this._id,
      packageId: { $ne: this.packageId }, appVersion: { $lte: this.appVersion },
    });
  },
  multipleActions() {
    const actions = actionsForApp(Template.instance().selectedAppId.get());
    return actions.length > 1 ? actions : null;
  },
  showCreate() { return Template.instance().showCreate.get(); },
  dismissCreate() { return Template.instance().dismissCreate; },
  creating() { return Template.instance().creating.get(); },
  grains() { return grains.find(active, order); },
  trashedGrains() { return grains.find({ userId: SYSTEM_GRAIN_OWNER, trashed: { $exists: true } }, order); },
  appName() {
    const pkg = globalDb.collections.packages.findOne(this.packageId);
    return pkg ? SandstormDb.appNameFromPackage(pkg) : "—";
  },
  error() { return Template.instance().error.get(); },
});

Template.newAdminSystemGrains.events({
  "click .upload-system-app"(event, instance) {
    globalThis.promptUploadApp(instance.find("input[type=file]"));
  },
  "click .upgrade-system-grains"() {
    if (window.confirm(TAPi18n.__("admin.systemGrains.upgradeConfirmation", { title: this.title }))) {
      Meteor.call("upgradeSystemGrains", this.packageId, reportMenuError);
    }
  },
  "click .uninstall-system-app"() {
    if (window.confirm(TAPi18n.__("admin.systemGrains.uninstallConfirmation", { title: this.title }))) {
      Meteor.call("uninstallSystemApp", this.packageId, reportMenuError);
    }
  },
  "click .create-system-grain"(event, instance) {
    instance.error.set("");
    instance.selectedAppId.set("");
    instance.showCreate.set(true);
    Tracker.afterFlush(() => instance.find('[name="appId"]')?.focus());
  },
  "change select[name=appId]"(event, instance) {
    instance.selectedAppId.set(event.currentTarget.value);
  },
  "submit form"(event, instance) {
    event.preventDefault();
    if (instance.creating.get()) return;
    const form = event.currentTarget;
    const actions = actionsForApp(form.elements.appId.value);
    const action = actions.length === 1 ? actions[0] :
        actions.find(candidate => candidate._id === form.elements.actionId?.value);
    const title = form.elements.title.value.trim();
    if (!action || !title) return;
    instance.creating.set(true);
    Meteor.call("newGrain", action.packageId, action._id, title, (err, id) => {
      instance.creating.set(false);
      instance.error.set(err ? err.message : "");
      if (!err) {
        instance.dismissCreate();
        Router.go("newAdminSystemGrain", { grainId: id });
      }
    });
  },
  "click .restore"(event, instance) {
    Meteor.call("moveGrainsOutOfTrash", [this._id], err => instance.error.set(err ? err.message : ""));
  },
  "click .system-grain-list tr.grain"(event) {
    if (!event.target.closest("a, button, [popover]")) {
      event.currentTarget.querySelector("a").click();
    }
  },
});

Template.newAdminSystemGrain.onCreated(function () {
  this.autorun(() => {
    const { grainId } = Router.current().params;
    if (grainId) this.subscribe("adminSystemGrains", grainId);
  });
});

Template.newAdminSystemGrain.helpers({
  currentGrain() {
    return grains.find({ ...active, _id: Router.current().params.grainId });
  },
});

function reportMenuError(err) {
  if (err) window.alert(err.reason || err.message);
}

Template.adminSystemGrainMenu.events({
  "click .rename"(event) {
    event.currentTarget.closest("[popover]").hidePopover();
    const title = window.prompt(TAPi18n.__("grains.grainTitlePopup.prompt"), this.title)?.trim();
    if (title) {
      Meteor.call("updateGrainTitle", this._id, title, reportMenuError);
    }
  },
  "click .publish-system-grain"(event) {
    event.currentTarget.closest("[popover]").hidePopover();
    const enabled = !this.systemPowerboxGrant;
    const message = enabled ? TAPi18n.__("admin.systemGrains.enableConfirmation", { title: this.title })
        : TAPi18n.__("admin.systemGrains.revokeConfirmation", { title: this.title });
    if (window.confirm(message)) {
      Meteor.call("setSystemGrainPowerboxAccess", this._id, enabled, reportMenuError);
    }
  },
  async "click .trash"(event) {
    event.currentTarget.closest("[popover]").hidePopover();
    if (window.confirm(TAPi18n.__("grains.grainDeletePopup.confirmationMessage"))) {
      if (await moveGrainsToTrash([this._id]) && Router.current().params.grainId === this._id) {
        Router.go("newAdminSystemGrains");
      }
    }
  },
});

Template.adminSystemGrainFrame.onCreated(function () {
  this.subscribe("packageByGrainId", this.data._id);
  this.viewOfGrain = new ReactiveVar(null);
});

Template.adminSystemGrainFrame.onRendered(function () {
  const view = Tracker.nonreactive(() =>
      new GrainView(null, globalDb, this.data._id, "/", null, this.find(".system-grain-frame")));
  this.viewOfGrain.set(view);
  view.setActive(true);
  view.openSession();
});

Template.adminSystemGrainFrame.helpers({
  view() { return Template.instance().viewOfGrain.get(); },
});

Template.adminSystemGrainFrame.onDestroyed(function () {
  const view = this.viewOfGrain.get();
  if (view) {
    view.setPowerboxRequest(undefined);
    view.destroy();
  }
});
