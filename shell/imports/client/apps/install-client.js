import { Meteor } from "meteor/meteor";
import { Template } from "meteor/templating";
import { ReactiveVar } from "meteor/reactive-var";
import { TAPi18n } from "/imports/tapi18n";
import { Router } from "meteor/vlasky:galvanized-iron-router";

import { SandstormDb } from "/imports/sandstorm-db/db";

const INSTALL_STEPS = ["download", "verify", "unpack", "analyze", "ready", "failed", "delete"];
const checkStep = function (step) {
  if (INSTALL_STEPS.indexOf(step) === -1) throw new Error("Invalid step " + step + ".");
};

export class SandstormAppInstall {
  constructor(packageId, packageUrl, db) {
    this._packageId = packageId;
    this._packageUrl = packageUrl;
    this._db = db;
    this._error = new ReactiveVar("");
    this._recoverable = new ReactiveVar(true);
  }

  download(retry) {
    Meteor.call("ensureInstalled", this._packageId, this._packageUrl, retry, err => {
      if (err) this.setError(err.message);
    });
  }

  pkg() {
    return this._packageId && this._db.collections.packages.findOne(this._packageId);
  }

  appId() {
    const pkg = this.pkg();
    return pkg && pkg.appId;
  }

  packageId() {
    return this._packageId;
  }

  packageUrl() {
    return this._packageUrl;
  }

  setUnrecoverableError(error) {
    this._error.set(error);
    this._recoverable.set(false);
  }

  setError(error) {
    this._error.set(error);
  }

  mismatchedApp() {
    const pkg = this.embedded && this.pkg();
    return pkg?.status === "ready" && pkg.appId !== this.expectedAppId;
  }

  canRetry() {
    return this._recoverable.get() && !this.mismatchedApp();
  }

  error() {
    if (this.embedded) {
      const pkg = this.pkg();
      if (this.mismatchedApp()) return TAPi18n.__("packages.powerbox.mismatchedApp");
      if (pkg?.status === "failed") return pkg.error || TAPi18n.__("packages.powerbox.downloadFailed");
    }

    return this._error.get();
  }

  appVersion() {
    const pkg = this.pkg();
    return pkg && pkg.manifest && pkg.manifest.appVersion;
  }

  step() {
    if (this.error()) return "error"; // Some error not associated with the package in the DB
    const pkg = this.pkg();
    if (!pkg) return "wait"; // Awaiting write access
    checkStep(pkg.status); // Expect no novel package statuses.
    if (pkg.status !== "ready") return pkg.status;
    return this.isInstalled() ? "run" : "confirm";
  }

  isInstalled() {
    return this._db.collections.userActions.findOne({ userId: Meteor.userId(), packageId: this.packageId() });
  }

  hasOlderVersion() {
    const existingGrains = this._db.collections.grains.find({ userId: Meteor.userId(), appId: this.appId() }).fetch();
    const thisVersion = this.appVersion();
    for (let i in existingGrains) {
      const grain = existingGrains[i];
      if (grain.packageId !== this.packageId()) {
        // Some other package version.
        if (grain.appVersion <= thisVersion) {
          return true;
        }
      }
    }

    return false;
  }

  hasNewerVersion() {
    const existingGrains = this._db.collections.grains.find({ userId: Meteor.userId(), appId: this.appId() }).fetch();
    const thisVersion = this.appVersion();
    for (let i in existingGrains) {
      const grain = existingGrains[i];
      if (grain.packageId !== this.packageId()) {
        // Some other package version.
        if (grain.appVersion > thisVersion) {
          return true;
        }
      }
    }

    return false;
  }

  hasFractionalProgress() {
    const pkg = this.pkg();
    const progress = pkg && pkg.progress;
    return (progress > 0 && progress < 1);
  }

  progressFraction() {
    const pkg = this.pkg();
    const progress = pkg && pkg.progress;
    return progress;
  }

  progressText() {
    const pkg = this.pkg();
    const progress = pkg && pkg.progress;
    if (!progress) return "";
    if (progress < 0) return ""; // -1 means no progress to report
    if (progress > 1) {
      // Progress outside [0,1] indicates a byte count rather than a fraction.
      // TODO(cleanup):  This is pretty ugly.  What if exactly 1 byte had been downloaded?
      return Math.round(progress / 1024) + " KiB";
    }

    // Value between 0 and 1 indicates fractional progress.
    return Math.round(progress * 100) + "%";
  }
}
globalThis.SandstormAppInstall = SandstormAppInstall;

Template.sandstormAppInstallPage.onCreated(function () {
  const ref = Template.instance().data;
  this.autorun(() => {
    const pkg = ref.pkg();
    if (pkg?.authorPgpKeyFingerprint) this.subscribe("keybaseProfile", pkg.authorPgpKeyFingerprint);
    if (pkg?.appId) this.subscribe("appIndex", pkg.appId);
  });
});

Template.sandstormAppInstallPage.helpers({
  setDocumentTitle() {
    const ref = Template.instance().data;
    document.title = "Installing app · " + ref._db.getServerTitle();
  },

  error() {
    const ref = Template.instance().data;
    return ref.error();
  },

  canRetry() {
    return Template.instance().data.canRetry();
  },

  step() {
    const ref = Template.instance().data;
    return ref.step();
  },

  ready() {
    return !!Template.instance().data;
  },

  packageId() {
    const ref = Template.instance().data;
    return ref.packageId();
  },

  packageUrl() {
    const ref = Template.instance().data;
    return ref.packageUrl();
  },

  isCurrentStep(step) {
    const ref = Template.instance().data;
    return ref.step() === step;
  },

  hasFractionalProgress() {
    const ref = Template.instance().data;
    return ref.hasFractionalProgress();
  },

  progressFraction() {
    const ref = Template.instance().data;
    return ref.progressFraction();
  },

  progressText() {
    const ref = Template.instance().data;
    return ref.progressText();
  },

  pkg() {
    const ref = Template.instance().data;
    return ref.pkg();
  },

  staticHost() {
    const ref = Template.instance().data;
    return ref._db.makeWildcardHost("static");
  },

  keybaseProfile() {
    const ref = Template.instance().data;
    const pkg = ref.pkg();
    const fingerprint = pkg && pkg.authorPgpKeyFingerprint;
    const profile = fingerprint && ref._db.getKeybaseProfile(fingerprint);
    return profile;
  },

  lastUpdated() {
    const ref = Template.instance().data;
    const pkg = ref.pkg();
    if (!pkg) return undefined;
    if (pkg.dev) return new Date(); // Might as well just indicate 'now'
    const db = ref._db;
    const appIndexEntry = db.collections.appIndex.findOne({ packageId: pkg._id });
    return appIndexEntry && appIndexEntry.createdAt && new Date(appIndexEntry.createdAt);
  },

  appTitle() {
    const ref = Template.instance().data;
    const pkg = ref.pkg();
    return pkg && SandstormDb.appNameFromPackage(pkg);
  },

  appId() {
    const ref = Template.instance().data;
    return ref.appId();
  },
});

Template.sandstormAppInstallPage.events({
  "click #retry": function (event) {
    const ref = Template.instance().data;
    if (!ref.canRetry()) return;
    if (ref.embedded) {
      ref.setError("");
      ref.download(true);
    } else {
      globalThis.callMeteor("ensureInstalled", ref._packageId, ref._packageUrl, true);
    }
  },

  "click #cancelDownload": function (event) {
    const ref = Template.instance().data;
    Meteor.call("cancelDownload", ref.packageId());
    if (ref.embedded) ref.onClose();
    else Router.go("apps");
  },

  "click #confirmInstall": function (event) {
    const ref = Template.instance().data;
    if (ref.embedded) {
      if (ref.step() !== "confirm") return;
      event.currentTarget.disabled = true;
      Meteor.call("addUserActions", ref.packageId(), err => {
        if (err) ref.setError(err.message);
        else ref.onClose();
      });
    } else {
      globalThis.callMeteor("addUserActions", ref.packageId());
    }
  },
});
