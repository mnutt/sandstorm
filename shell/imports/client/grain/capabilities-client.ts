import { TAPi18n } from "/imports/tapi18n";
import { Meteor } from "meteor/meteor";
import { Mongo } from "meteor/mongo";
import { Template } from "meteor/templating";
import { Blaze } from "meteor/blaze";
import { Tracker } from "meteor/tracker";
import { ReactiveVar } from "meteor/reactive-var";
import { Router } from "meteor/vlasky:galvanized-iron-router";
import { check } from "meteor/check";
import { globalDb } from "/imports/db-deprecated";
import { computeTitleFromTokenOwnerUser } from "/imports/client/model-helpers";
import { packageVersion } from "/imports/shared/package-version";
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
interface SchemaMember {
  text: string;
  fieldTypes?: string[];
  typeOffsets?: number[];
  unionCase?: boolean;
}

interface SchemaType {
  id: string;
  name: string;
  kind: "structType" | "enumType" | "interfaceType";
  members?: SchemaMember[];
}

interface CatalogTag {
  valueTypeId?: string;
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

const offeredCapabilities = new Mongo.Collection<{ _id: string; offers: Descriptor[]; packageVersion?: string }>(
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
    const cached = offeredCapabilities.findOne(grainId);
    const grain = globalDb.collections.grains.findOne(grainId);
    const pkg = grain && (globalDb.collections.devPackages.findOne({ appId: grain.appId }) ||
        globalDb.collections.packages.findOne(grain.packageId));
    const stale = cached?.packageVersion && cached.packageVersion !== packageVersion(pkg?._id, pkg?.devRevision);
    const descriptors = stale ? [] : cached?.offers || [];
    const catalog: CatalogTag[] = cached?.packageVersion ? pkg?.manifest?.powerboxCatalog?.tags || [] : [];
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
  definitions: Array<CatalogTag & { typeTable?: number }>;
  typeTables: SchemaType[][];
  rows: Array<{ grainId?: string; preferred?: boolean; tags: number[]; details?: Array<AdvertisedTagDetails | null> }>;
}

interface InspectedTag extends CatalogTag {
  typesById: Map<string, SchemaType>;
}

type TypeStep = { type: SchemaType; label: string };

interface Inspection {
  tag: InspectedTag;
  path: TypeStep[];
  outgoing?: TypeStep[]; // Keep departing columns visible until Back finishes scrolling.
}

interface ApiBrowser extends Blaze.TemplateInstance {
  inspection: ReactiveVar<Inspection | null>;
  result: ReactiveVar<AdvertisedApi[] | null | undefined>;
  filter: ReactiveVar<string>;
  refresh: ReactiveVar<number>;
}

const advertisedApis = Template.sandstormAdvertisedApis as Blaze.Template<unknown, ApiBrowser>;
const apiBrowser = () => Template.instance() as ApiBrowser;

advertisedApis.onCreated(function () {
  this.result = new ReactiveVar<AdvertisedApi[] | null | undefined>(undefined);
  this.inspection = new ReactiveVar<Inspection | null>(null);
  this.filter = new ReactiveVar("");
  this.refresh = new ReactiveVar(0);
  this.autorun(computation => {
    let stale = false;
    computation.onInvalidate(() => { stale = true; });
    const accountId = Meteor.userId();
    this.refresh.get();
    this.inspection.set(null);
    this.result.set(undefined);
    if (!accountId) return;
    Meteor.call("listAdvertisedApis", (err: Meteor.Error | undefined, list: AdvertisedApiList) => {
      if (stale || Meteor.userId() !== accountId) return;
      if (err) {
        this.result.set(null);
        return;
      }
      const typeTables = list.typeTables.map(types => new Map(types.map(type => [type.id, type])));
      const definitions = list.definitions.map(tag => {
        const types = tag.typeTable === undefined ? undefined : typeTables[tag.typeTable];
        return { ...tag, typesById: types, methodMembers: types?.get(tag.id)?.members,
          fieldMembers: tag.valueTypeId && types?.get(tag.valueTypeId)?.members };
      });
      this.result.set(list.rows.map(row => ({
        grainId: row.grainId, preferred: row.preferred,
        tags: row.tags.map((index, i) => ({ ...definitions[index], ...row.details?.[i] })),
      })));
    });
  });
});

advertisedApis.helpers({
  loading: () => apiBrowser().result.get() === undefined,
  failed: () => apiBrowser().result.get() === null,
  searching: () => !!apiBrowser().filter.get(),
  inspector() {
    const inspection = apiBrowser().inspection.get();
    if (!inspection) return;
    const { tag, path } = inspection;
    const columns = path.concat(inspection.outgoing || []).map(({ type }, index) => {
      const members = type.members || [];
      return { _id: index, name: type.name, departing: index >= path.length,
        kind: { interfaceType: "interface", structType: "struct", enumType: "enum" }[type.kind],
        method: type.kind === "interfaceType", selected: path[index + 1],
        members: members.filter(member => !member.unionCase), cases: members.filter(member => member.unionCase) };
    });
    return { tag, title: (tag.name || tag.id) + "." + path[0].label, columns, back: path.length > 1 };
  },
  table() {
    const instance = apiBrowser();
    const terms = instance.filter.get().toLowerCase().split(/\s+/).filter(Boolean);
    const result = instance.result.get() || [];
    const rows = result.flatMap(({ grainId, preferred, tags }, index) => {
      const provider = grainId ? providerLink(grainId)?.title : TAPi18n.__("grains.advertisedApis.shell");
      if (!provider) return [];
      const displayTags = tags.map(tag => ({ ...tag, id: "0x" + BigInt(tag.id).toString(16) }));
      const label = displayTags.map(tag => tag.name || tag.id).join(" + ") || TAPi18n.__(capabilityKey + "untagged");
      const text = [provider, label, ...displayTags.flatMap(tag => [
        tag.id, tag.canonicalUrl, tag.authentication, ...(tag.oauthScopes || []),
        ...(tag.methods || []), ...(tag.fields || []),
      ])].join(" ").toLowerCase();
      if (!terms.every(term => text.includes(term))) return [];
      return [{ _id: index, grainId, provider, preferred, label,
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

// Keep the newest column in view without moving the page behind the modal.
function showInspection(instance: ApiBrowser, inspection: Inspection) {
  instance.inspection.set(inspection);
  Tracker.afterFlush(() => {
    const dialog = instance.find(".type-inspector") as HTMLDialogElement | null;
    if (!dialog || instance.inspection.get() !== inspection) return;
    if (!dialog.open) {
      dialog.addEventListener("close", () => instance.inspection.set(null), { once: true });
      dialog.showModal();
    }

    const strip = dialog.querySelector<HTMLElement>(".type-columns")!;
    const column = strip.children[inspection.path.length - 1] as HTMLElement;
    column.querySelector("h3")!.focus({ preventScroll: true });

    // Align the selected column's right edge. The parent stays beside it on wide screens.
    const left = Math.max(0, column.offsetLeft + column.offsetWidth - strip.clientWidth);
    const distance = left - strip.scrollLeft;
    const animate = Math.abs(distance) > 1 && window.matchMedia("(prefers-reduced-motion: no-preference)").matches;
    const started = performance.now();
    function slide(now: number) {
      if (!strip.isConnected || instance.inspection.get() !== inspection) return;
      const progress = animate ? Math.min(1, (now - started) / 160) : 1;
      strip.scrollLeft = left - distance * (1 - progress) ** 3;
      if (progress < 1) {
        requestAnimationFrame(slide);
      } else if (inspection.outgoing) {
        instance.inspection.set({ tag: inspection.tag, path: inspection.path });
      }
    }
    slide(started);
  });
}

advertisedApis.events({
  "click .type-inspector"(event: MouseEvent) {
    // Browsers without closedby report backdrop clicks on the dialog itself.
    if ("closedBy" in HTMLDialogElement.prototype || event.target !== event.currentTarget) return;
    const dialog = event.currentTarget as HTMLDialogElement;
    const { left, top, right, bottom } = dialog.getBoundingClientRect();
    if (event.clientX < left || event.clientX >= right || event.clientY < top || event.clientY >= bottom) {
      dialog.close();
    }
  },
  "click .schema-type-link"(event, instance) {
    const button = event.currentTarget as HTMLButtonElement;
    const { tag } = Blaze.getData(button.closest("code")!) as { tag: InspectedTag };
    const type = tag.typesById.get(button.dataset.typeId!)!;
    const column = button.closest<HTMLElement>(".type-column");
    const path = column ? instance.inspection.get()!.path.slice(0, Number(column.dataset.index) + 1) : [];
    if (!column) button.focus({ preventScroll: true }); // Native dialogs restore focus to their opener.
    showInspection(instance, { tag, path: [...path, { type, label: button.dataset.label! }] });
  },
  "click .back-type"(_event, instance) {
    const { tag, path, outgoing = [] } = instance.inspection.get()!;
    showInspection(instance, { tag, path: path.slice(0, -1), outgoing: path.slice(-1).concat(outgoing) });
  },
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
    const { text, method, tag, index, member, selected } = Template.currentData();
    const definition = member || (method ? tag?.methodMembers : tag?.fieldMembers)?.[index];
    const refs = definition?.fieldTypes;
    const offsets = definition?.typeOffsets;
    let refIndex = 0;
    let sourceOffset = 0;
    let code: string = text;
    if (method && code.length > 88) {
      // Only inline field lists have commas followed by another field name and a colon.
      const separator = /, (?=[A-Za-z_]\w*:)/g;
      code = code.split(" -> ").map(side => side.search(separator) < 0 ? side
          : side.replace("(", "(\n  ").replace(separator, ",\n  ").replace(/\)$/, "\n)")).join(" -> ");
    }
    const parts = code.match(/[A-Za-z_][A-Za-z_0-9]*|[^A-Za-z_]+/g) || [];
    let field = "";
    return parts.map((part, i) => {
      let kind;
      let typeId;
      if (/^[A-Za-z_]/.test(part)) {
        // Line wrapping changes only whitespace. Links refer to names in the original text.
        const start = text.indexOf(part, sourceOffset);
        sourceOffset = start + part.length;
        if (method && i === 0) {
          kind = "method";
        } else if (parts[i + 1]?.trimStart().startsWith(":")) {
          kind = "field";
          field = part;
        } else {
          kind = "type";
        }
        if (offsets ? offsets[refIndex] === start
                    : kind === "type" && !(part === "List" && parts[i + 1]?.startsWith("("))) {
          const id = refs?.[refIndex++];
          if (tag?.typesById?.has(id)) typeId = id;
        }
      }
      let label = field;
      if (method) {
        if (parts[i - 1]?.includes("->")) label = `${parts[0]}() -> ${part}`;
        else if (!field) label = `${parts[0]} ${part}`;
        else label = `${parts[0]}(${field})`;
      }
      return { text: part, kind, typeId, label, current: selected?.type.id === typeId && selected?.label === label };
    });
  },
});
