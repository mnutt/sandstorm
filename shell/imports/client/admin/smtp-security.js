import { ReactiveVar } from "meteor/reactive-var";
import { Template } from "meteor/templating";

export function smtpSecurityForm(template) {
  template.helpers({
    smtpImplicit() { return Template.instance().smtpTlsMode.get() === "implicit"; },
    smtpStarttls() { return Template.instance().smtpTlsMode.get() === "starttls"; },
    smtpCaPem() { return Template.instance().smtpCaPem.get(); },
  });

  template.events({
    "change select[name=smtp-tls-mode]"(event, instance) {
      instance.smtpTlsMode.set(event.currentTarget.value);
      instance.modeEdited.set(true);
      instance.formChanged?.set(true);
    },
    "input textarea[name=smtp-ca-pem]"(event, instance) {
      instance.smtpCaPem.set(event.currentTarget.value);
      instance.caEdited.set(true);
      instance.formChanged?.set(true);
    },
  });
}

export function initSmtpSecurity(instance, config) {
  instance.modeEdited = new ReactiveVar(false);
  instance.caEdited = new ReactiveVar(false);
  const mode = config?.secure === undefined ? "" : config.secure ? "implicit" : "starttls";
  instance.smtpTlsMode = new ReactiveVar(mode);
  instance.smtpCaPem = new ReactiveVar(config?.caPem || "");
}

export function smtpSecurityEdit(instance) {
  const edit = {};
  if (instance.modeEdited.get()) edit.smtpTlsMode = instance.smtpTlsMode.get();
  if (instance.caEdited.get()) edit.caPem = instance.smtpCaPem.get();
  return edit;
}
