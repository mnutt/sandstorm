import { Mongo } from "meteor/mongo";
import { Meteor } from "meteor/meteor";
import { Template } from "meteor/templating";
import { ReactiveVar } from "meteor/reactive-var";

import { TAPi18n } from "/imports/tapi18n";

const systemGrains = new Mongo.Collection("adminSystemGrains");

function initSystemGrainControls() {
  this.error = new ReactiveVar("");
  this.subscribe("adminSystemGrains", this.data?.grainId || null);
  this.setSystemGrain = (id, enabled) => {
    const message = enabled
      ? TAPi18n.__("admin.systemGrains.enableConfirmation")
      : TAPi18n.__("admin.systemGrains.revokeConfirmation", { title: systemGrains.findOne(id)?.title || id });
    if (!window.confirm(message)) return;

    Meteor.call("setSystemGrain", id, enabled, err => this.error.set(err ? err.message : ""));
  };
}

Template.newAdminSystemGrains.onCreated(initSystemGrainControls);
Template.systemGrainSetting.onCreated(initSystemGrainControls);

Template.systemGrainSetting.helpers({
  marked() { return !!systemGrains.findOne(this.grainId); },
  error() { return Template.instance().error.get(); },
});

Template.systemGrainSetting.events({
  "click .mark-system-grain"(event, instance) {
    instance.setSystemGrain(this.grainId, true);
  },
  "click .unmark-system-grain"(event, instance) {
    instance.setSystemGrain(this.grainId, false);
  },
});

Template.newAdminSystemGrains.helpers({
  grains() { return systemGrains.find({}, { sort: { title: 1 } }); },
  error() { return Template.instance().error.get(); },
});

Template.newAdminSystemGrains.events({
  "submit form"(event, instance) {
    event.preventDefault();
    instance.setSystemGrain(event.currentTarget.elements.grainId.value.trim(), true);
  },
  "click .remove"(event, instance) {
    instance.setSystemGrain(this._id, false);
  },
});
