import { grainNotificationPath } from "../shared/grain-notification-path.mjs";

export function nativeNotificationPath(notification) {
  if (notification.grainId) return grainNotificationPath(notification.grainId, notification.path);
  return notification.appUpdates ? "/install" : "";
}

export function nativeNotificationAction(notification) {
  if (notification.grainId || notification.appUpdates) return "";
  if (notification.admin) return notification.admin.type === "reportStats" ? "stats" : "";
  if (notification.referral) return "referrals";
  if (notification.identityChanges) return "identity";
  return "";
}
