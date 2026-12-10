import { Meteor } from "meteor/meteor";
import { TAPi18n } from "/imports/tapi18n";

export async function moveGrainsToTrash(grainIds) {
  const confirmed = [];
  while (true) {
    try {
      await Meteor.callAsync("moveGrainsToTrash", grainIds, confirmed);
      return true;
    } catch (err) {
      if (err.error !== "confirm-system-grain-trash") {
        window.alert(err.reason || err.message);
        return false;
      }

      const providers = JSON.parse(err.details);
      const titles = providers.map(grain => grain.title).join("\n");
      if (!window.confirm(TAPi18n.__("admin.systemGrains.trashWarning") + "\n\n" + titles)) {
        return false;
      }

      confirmed.push(...providers.map(grain => grain._id));
    }
  }
}
