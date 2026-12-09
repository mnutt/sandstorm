import { TAPi18n } from "/imports/tapi18n";
import { Meteor } from "meteor/meteor";
import { Mongo } from "meteor/mongo";
import { Template } from "meteor/templating";
import type { Blaze } from "meteor/blaze";
import { ReactiveVar } from "meteor/reactive-var";
import { Router } from "meteor/vlasky:galvanized-iron-router";
import { check } from "meteor/check";
import { globalDb } from "/imports/db-deprecated";
import { computeTitleFromTokenOwnerUser } from "/imports/client/model-helpers";
import { externalHttpMethods } from "/imports/shared/external-http-methods";
import { GrainView } from "/imports/client/grain/grainview";

interface LocalizedText {
  defaultText?: string;
  localizations?: Array<{ locale: string; text: string }>;
}

function appText(value?: LocalizedText) {
  if (!value?.localizations?.length) return value?.defaultText;
  for (const language of navigator.languages || [navigator.language]) {
    for (const candidate of [language, language.split("-")[0]]) {
      const match = value.localizations.find(item => item.locale?.toLowerCase() === candidate.toLowerCase());
      if (match?.text) return match.text;
    }
  }
  return value?.defaultText;
}

interface SavedDetails {
  kind: string;
  providerId?: string;
  httpOrigin?: string;
  auth?: string;
  transport?: string;
  services?: string[] | null;
  role?: { title?: LocalizedText; roleId?: number; allAccess: boolean; added: string[]; removed: string[] };
}

interface ReceivedCapability {
  _id: string;
  grainId: string;
  label?: LocalizedText;
  kind?: string;
  details?: SavedDetails;
  revoked?: boolean;
  expires?: Date;
  expiresIfUnused?: Date;
  created?: Date;
}

const receivedCapabilities = new Mongo.Collection<ReceivedCapability>("grainReceivedCapabilities");
const capabilityKey = "grains.capabilities.";
interface CatalogTag {
  id: string;
  name?: string;
  methods?: string[];
  fields?: string[];
}

interface Descriptor {
  quality?: string;
  tags: Array<{
    id: string;
    interfaceName?: string;
    api?: { canonicalUrl?: string; authentication?: string; oauthScopes?: string[] };
    unreadable?: boolean;
  }>;
}

const offeredCapabilities = new Mongo.Collection<{ _id: string; offers: Descriptor[] }>(
    "grainOfferedCapabilities");

function providerLink(id?: string) {
  if (!id) return;
  const accountId = Meteor.userId();
  const available = { trashed: { $exists: false }, suspended: { $ne: true } };
  const grain = globalDb.collections.grains.findOne(id);
  if (grain && grain.userId === accountId && !grain.trashed && !grain.suspended) {
    return { id, title: grain.title || TAPi18n.__(capabilityKey + "openProvider") };
  }

  const share = globalDb.collections.apiTokens.findOne({
    grainId: id, "owner.user.accountId": accountId, revoked: { $ne: true }, ...available,
  }, { sort: { created: 1 } });
  if (share) {
    const { title } = computeTitleFromTokenOwnerUser(share.owner.user);
    return { id, title: title || TAPi18n.__(capabilityKey + "openProvider") };
  }
}

function capabilityLabel(capability: ReceivedCapability) {
  const text = appText(capability.label);
  const kind = capability.details?.kind || capability.kind;
  const label = kind === "grainView" ? text?.replace(/^Grain with title: /, "") : text;
  return label || TAPi18n.__(capabilityKey + "unnamed", { id: capability._id.slice(0, 8) });
}

function savedCapabilityRow(cap: ReceivedCapability) {
  const details = cap.details;
  const label = capabilityLabel(cap);
  const typeDetails: string[] = [];
  if (details?.auth) typeDetails.push(TAPi18n.__(capabilityKey + "auth." + details.auth));
  if (details?.transport) typeDetails.push(TAPi18n.__(capabilityKey + "transport." + details.transport));
  const role = details?.role;
  if (role) {
    const roleTitle = appText(role.title) || (role.allAccess && TAPi18n.__(capabilityKey + "allAccess"));
    if (roleTitle) typeDetails.push(TAPi18n.__(capabilityKey + "assignedRole", { role: roleTitle }));
    else if (role.roleId !== undefined) typeDetails.push(TAPi18n.__(capabilityKey + "roleId", { id: role.roleId }));
    if (role.added.length) typeDetails.push(TAPi18n.__(capabilityKey + "adds", { names: role.added.join(", ") }));
    if (role.removed.length) typeDetails.push(TAPi18n.__(capabilityKey + "removes", { names: role.removed.join(", ") }));
  }

  let verifierServices;
  if (details?.kind === "emailVerifier") {
    verifierServices = details.services == null ? TAPi18n.__(capabilityKey + "allServices") :
        details.services.join(", ") || TAPi18n.__(capabilityKey + "noServices");
  }

  const status: string[] = [];
  if (cap.revoked) status.push(TAPi18n.__(capabilityKey + "revoked"));
  if (cap.expires) status.push(TAPi18n.__(capabilityKey + "expires", { date: cap.expires.toLocaleString() }));
  if (cap.expiresIfUnused) status.push(TAPi18n.__(capabilityKey + "expiresIfUnused", {
    date: cap.expiresIfUnused.toLocaleString(),
  }));

  return {
    _id: cap._id, label,
    provider: providerLink(details?.providerId), httpOrigin: details?.httpOrigin, verifierServices,
    type: TAPi18n.__(capabilityKey + "kinds." + (details?.kind || cap.kind || "unknown")),
    typeDetails, status, created: cap.created,
  };
}

Template.sandstormGrainCapabilities.onCreated(function() {
  const instance = Template.instance();
  instance.autorun(() => {
    const data = Template.currentData();
    check(data, { grain: GrainView });
    instance.subscribe("grainCapabilities", data.grain.grainId());
  });
});

Template.sandstormGrainCapabilities.helpers({
  httpMethods() {
    return Object.values(externalHttpMethods).join("/");
  },

  savedCapabilitiesTable() {
    const grainId = Template.currentData().grain.grainId();
    const rows = receivedCapabilities.find({ grainId },
        { sort: { created: -1, _id: 1 } }).map(savedCapabilityRow);
    return { rows, showStatus: rows.some(row => row.status.length > 0) };
  },

  offeredCapabilitiesTable() {
    const grainId = Template.currentData().grain.grainId();
    const descriptors: Descriptor[] = offeredCapabilities.findOne(grainId)?.offers || [];
    const grain = globalDb.collections.grains.findOne(grainId);
    const pkg = grain && (globalDb.collections.devPackages.findOne({ appId: grain.appId }) ||
        globalDb.collections.packages.findOne(grain.packageId));
    const catalog: CatalogTag[] = pkg?.manifest?.powerboxCatalog?.tags || [];
    const definitions = new Map(catalog.map(tag => [tag.id, tag]));
    const offers = descriptors.map(descriptor => {
      const tags = descriptor.tags.map((tag, index) => {
        const definition = definitions.get(tag.id);
        return {
          first: index === 0,
          id: "0x" + BigInt(tag.id).toString(16),
          name: definition?.name || tag.interfaceName,
          methods: definition?.methods,
          fields: definition?.fields,
          hasDetails: !!(definition?.methods?.length || definition?.fields?.length || tag.api?.canonicalUrl || tag.api?.authentication ||
              tag.api?.oauthScopes || tag.unreadable),
          canonicalUrl: tag.api?.canonicalUrl,
          authentication: tag.api?.authentication,
          oauthScopes: tag.api?.oauthScopes?.join(", "),
          hasOAuth: tag.api?.oauthScopes !== undefined,
          unreadable: tag.unreadable,
        };
      });
      return {
        tags,
        preferred: descriptor.quality === "preferred",
        quality: TAPi18n.__(capabilityKey + (descriptor.quality === "preferred" ? "preferred" : "acceptable")),
      };
    });
    const tags = offers.flatMap(offer => offer.tags);
    const columns = {
      details: tags.some(tag => tag.hasDetails),
      quality: offers.some(offer => offer.preferred),
    };
    const columnCount = 1 + Object.values(columns).filter(Boolean).length;
    return { offers, columns, columnCount, untaggedColspan: columnCount - Number(columns.quality) };
  },
});

Template.sandstormGrainCapabilities.events({
  "click .drop-grain-capability"(event: MouseEvent) {
    const button = event.currentTarget as HTMLButtonElement;
    const tokenId = button.dataset.tokenId;
    const grainId = Template.currentData().grain.grainId();
    const cap = receivedCapabilities.findOne({ _id: tokenId, grainId });
    if (!cap) return;
    const message = TAPi18n.__(capabilityKey + "confirmDrop", { label: capabilityLabel(cap) });
    if (!window.confirm(message)) return;

    button.disabled = true;
    Meteor.call("dropGrainCapabilityAndRestart", grainId, tokenId, (err: Meteor.Error | undefined) => {
      button.disabled = false;
      if (err?.error === "grain-restart-failed") {
        window.alert(TAPi18n.__(capabilityKey + "restartFailedAfterDrop"));
      } else if (err) {
        window.alert(TAPi18n.__(capabilityKey + "dropFailed", { message: err.message }));
      }
    });
  },
});

interface AdvertisedTagDetails {
  canonicalUrl?: string;
  authentication?: string;
  oauthScopes?: string[];
  unreadable?: boolean;
}

interface AdvertisedApi {
  grainId?: string;
  preferred?: boolean;
  tags: Array<CatalogTag & AdvertisedTagDetails>;
}

interface AdvertisedApiList {
  definitions: CatalogTag[];
  rows: Array<{ grainId?: string; preferred?: boolean; tags: number[]; details?: Array<AdvertisedTagDetails | null> }>;
}

interface ApiBrowser extends Blaze.TemplateInstance {
  result: ReactiveVar<AdvertisedApi[] | null | undefined>;
  filter: ReactiveVar<string>;
  refresh: ReactiveVar<number>;
}

const advertisedApis = Template.sandstormAdvertisedApis as Blaze.Template<unknown, ApiBrowser>;
const apiBrowser = () => Template.instance() as ApiBrowser;

advertisedApis.onCreated(function () {
  this.result = new ReactiveVar<AdvertisedApi[] | null | undefined>(undefined);
  this.filter = new ReactiveVar("");
  this.refresh = new ReactiveVar(0);
  this.autorun(computation => {
    let stale = false;
    computation.onInvalidate(() => { stale = true; });
    const accountId = Meteor.userId();
    this.refresh.get();
    this.result.set(undefined);
    if (!accountId) return;
    Meteor.call("listAdvertisedApis", (err: Meteor.Error | undefined, list: AdvertisedApiList) => {
      if (stale || Meteor.userId() !== accountId) return;
      if (err) {
        this.result.set(null);
        return;
      }
      this.result.set(list.rows.map(row => ({
        grainId: row.grainId, preferred: row.preferred,
        tags: row.tags.map((index, i) => ({ ...list.definitions[index], ...row.details?.[i] })),
      })));
    });
  });
});

advertisedApis.helpers({
  loading: () => apiBrowser().result.get() === undefined,
  failed: () => apiBrowser().result.get() === null,
  searching: () => !!apiBrowser().filter.get(),
  table() {
    const instance = apiBrowser();
    const terms = instance.filter.get().toLowerCase().split(/\s+/).filter(Boolean);
    const result = instance.result.get() || [];
    const rows = result.flatMap(({ grainId, preferred, tags }) => {
      const provider = grainId ? providerLink(grainId)?.title : TAPi18n.__("grains.advertisedApis.shell");
      if (!provider) return [];
      const displayTags = tags.map(tag => ({ ...tag, id: "0x" + BigInt(tag.id).toString(16) }));
      const label = displayTags.map(tag => tag.name || tag.id).join(" + ") || TAPi18n.__(capabilityKey + "untagged");
      const text = [provider, label, ...displayTags.flatMap(tag => [
        tag.id, tag.canonicalUrl, tag.authentication, ...(tag.oauthScopes || []),
        ...(tag.methods || []), ...(tag.fields || []),
      ])].join(" ").toLowerCase();
      if (!terms.every(term => text.includes(term))) return [];
      return [{ grainId, provider, preferred, label,
        multipleTags: tags.length > 1, tags: tags.length ? displayTags : [{ id: "", name: label }] }];
    });
    rows.sort((a, b) => a.label.localeCompare(b.label) || a.provider.localeCompare(b.provider));
    const tags = rows.flatMap(row => row.tags);
    const columns = {
      fields: tags.some(tag => tag.fields?.length),
      url: tags.some(tag => tag.canonicalUrl),
      auth: tags.some(tag => tag.authentication),
      scopes: tags.some(tag => tag.oauthScopes !== undefined),
      quality: rows.some(row => row.preferred),
    };
    return { rows, columns, width: 2 + Object.values(columns).filter(Boolean).length };
  },
});

advertisedApis.events({
  "click .view-grains-list"() {
    Router.go("grains", {}, { hash: "" });
  },
  "input .search-bar"(event: Event, instance) {
    instance.filter.set((event.target as HTMLInputElement).value.trim());
  },
  "click .refresh"(_event: Event, instance) {
    instance.refresh.set(instance.refresh.get() + 1);
  },
});

interface ApiOfferInstance extends Blaze.TemplateInstance {
  selectedTag: ReactiveVar<number | null>;
}
const apiOffer = Template.advertisedApiOffer as Blaze.Template<unknown, ApiOfferInstance>;
apiOffer.onCreated(function () {
  this.selectedTag = new ReactiveVar<number | null>(null);
});
apiOffer.helpers({
  expandedTag() {
    const instance = Template.instance() as ApiOfferInstance;
    const index = instance.selectedTag.get();
    return index === null ? undefined : instance.data.row.tags[index];
  },
  ariaExpanded(index: number) {
    return String((Template.instance() as ApiOfferInstance).selectedTag.get() === index);
  },
  scopesText(tag: AdvertisedTagDetails) {
    if (!tag.oauthScopes) return "—";
    return tag.oauthScopes.join(", ") || TAPi18n.__(capabilityKey + "noNamedScopes");
  },
});
apiOffer.events({
  "click .toggle-methods"(event, instance) {
    const index = Number((event.currentTarget as HTMLButtonElement).dataset.index);
    instance.selectedTag.set(instance.selectedTag.get() === index ? null : index);
  },
});

Template.powerboxSchemaCode.helpers({
  tokens() {
    const { text, method } = Template.currentData();
    let code: string = text;
    // spk emits name(fields) -> (fields). Nested List types contain no commas.
    // Keep short signatures inline and put long argument lists on indented lines.
    if (method && code.length > 88) {
      const group = (fields: string) => fields.includes(", ")
          ? "(\n  " + fields.split(", ").join(",\n  ") + "\n)" : "(" + fields + ")";
      const signature = /^([A-Za-z_][A-Za-z_0-9]*)\((.*?)\) -> \((.*)\)$/.exec(code);
      if (signature) code = signature[1] + group(signature[2]) + " -> " + group(signature[3]);
    }
    const parts = code.match(/[A-Za-z_][A-Za-z_0-9]*|[^A-Za-z_]+/g) || [];
    return parts.map((part, i) => {
      let kind;
      if (/^[A-Za-z_]/.test(part)) {
        if (method && i === 0) {
          kind = "method";
        } else if (parts[i + 1]?.trimStart().startsWith(":")) {
          kind = "field";
        } else {
          kind = "type";
        }
      }
      return { text: part, kind };
    });
  },
});
