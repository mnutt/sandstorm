import { Meteor } from "meteor/meteor";
import { formatBuildNumber } from "/imports/shared/build-number";

function getBuildInfo() {
  let build = Meteor.settings && Meteor.settings.public && Meteor.settings.public.build;
  const isNumber = typeof build === "number";
  if (!build) {
    build = "(unknown)";
  } else if (isNumber) {
    build = formatBuildNumber(build);
  }

  return {
    build: build,
    isUnofficial: !isNumber,
  };
}

export default getBuildInfo;
