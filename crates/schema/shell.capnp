@0xf912e784d076ea86;

using Fixture = import "fixture.capnp".Fixture;

# Experimental account-scoped projection API. Backend authority is never exported.
struct Notification {
  id @0 :UInt32;
  title @1 :Text;
  body @2 :Text;
  key @3 :Text;
  unread @4 :Bool;
  ongoing @5 :Bool;
  href @6 :Text;
  timestamp @7 :Text;
  senderName @8 :Text;
  nativePath @9 :Text;
  nativeAction @10 :Text;
  senderPictureUrl @11 :Text;
  preview @12 :Text;
  # Only supported, validated Rust-shell destinations; empty uses legacy href.
}

struct Grain {
  key @0 :Text;
  title @1 :Text;
  href @2 :Text;
  owned @3 :Bool;
  lastUsed @4 :Text;
  appTitle @5 :Text;
  ownerTitle @6 :Text;
  iconSrc @7 :Text;
  appId @8 :Text;
  unread @9 :Bool;
  sizeBytes @10 :UInt64;
  hasSize @11 :Bool;  # Only owned grains with a storage measurement.
}

# Every list update is atomic: reset on the first delivery, then consecutive
# revisions. Rows contain only upserts; order is the complete ordered membership
# of this page. Removed keys leave the page, not necessarily the underlying DB.
struct ListDelta {
  revision @0 :UInt64;
  reset @1 :Bool;
  removed @2 :List(Text);
  order @3 :List(Text);
}

struct Snapshot {
  revision @0 :UInt32;
  entries @1 :NotificationPage;
  grains @2 :GrainPage;
  profileVersion @3 :Text;
  accountPictureUrl @4 :Text;
  hasUnread @5 :Bool;
  appsVersion @6 :Text; # Account-scoped material app-list version.
  isAdmin @7 :Bool;
  configurationJson @8 :Text; # Initial presentation settings and subsequent replacements. Empty if unchanged.
  # Each callback replaces scalar fields and applies both list deltas atomically.
  # First callback means ready.
  # Reconnecting replaces state with an authorized snapshot and a new revision sequence.
}

interface Observer {
  replace @0 (snapshot :Snapshot) -> ();
}

interface Subscription {
  cancel @0 () -> ();
  # Dropping this capability also cancels observation.
  whenClosed @1 () -> ();
  # Pending while observation is healthy. Resolves on explicit cancellation or
  # after a terminal application failure has been delivered to the observer.
  # Rejects on delivery/transport failure. Reconnect for a fresh authorized snapshot.
}

# Presence opts into short-lived recovery. Empty fields request a new lease.
# Keep the key only in the shell document. Increment generation before each
# attempt, even if the preceding response never arrived.
struct Resume { lease @0 :Text; key @1 :Text; generation @2 :UInt32; }
const grainLeaseSeconds :UInt32 = 45;
const grainRecoverySeconds :UInt32 = 86400;

struct GrainView {
  grainId @0 :Text;
  origin @1 :Text;
  url @2 :Text;
  title @3 :Text;
  mainHref @4 :Text;
  ownerTitle @5 :Text;
  iconSrc @6 :Text;
  owned @7 :Bool; # Advisory UI hint; management operations recheck ownership.
  backupWarning @8 :Text;
  pinIconSrc @9 :Text; # App-grid artwork for Home Screen shortcuts. Falls back to iconSrc.
}
struct ViewOffer {
  union {
    grainId @0 :Text;     # A grain view saved to the viewer's account.
    sharedToken @1 :Text; # A shared grain view accepted by an anonymous viewer.
  }
}
interface GrainSession {
  sharing @0 () -> (sharing :Sharing);
  whenClosed @1 () -> ();
  # Lifetime signal: revocation or lease failure closes only this grain.
  # Waiting does not retain the lease. Reopening always requires a new session.
  beginPowerbox @2 (query :List(Text)) -> (request :PowerboxRequest, result :Result(PowerboxState));
  close @3 () -> ();
  renderTemplate @4 (options :TemplateOptions) -> (result :Result(TemplateToken));
  rename @5 (title :Text) -> (result :Result(GrainTitle));
  whenReady @6 () -> (result :Result(Empty));
  # Resolves on the gateway first response, including error responses.
  # Waiting does not retain the lease and ends when the session closes.
  # Owners rename the grain; recipients rename their own share. No automatic replay.
  # Sensitive result for the trusted shell only. Apps receive an opaque frame URL.
  # Explicit close, release, or browser disconnect ends the UI session lease.
  waitForViewOffer @7 () -> (result :Result(ViewOffer));
  # Wait for and consume one grain navigation offered to this lease.
}
struct AppAction {
  key @0 :Text;
  title @1 :Text;
  appTitle @2 :Text;
  appId @3 :Text;
  iconSrc @4 :Text;
  lastUsed @5 :Text;
  shortDescription @6 :Text;
  grainCount @7 :UInt32;
  development @8 :Bool;
  version @9 :Text;
  nounPhrase @10 :Text;
}
enum ProfilePronoun { neutral @0; male @1; female @2; robot @3; }
struct ProfileEdit {
  expectedVersion @3 :Text;
  name @0 :Text;
  handle @1 :Text;
  pronoun @2 :ProfilePronoun;
}
struct AccountProfile {
  name @0 :Text;
  handle @1 :Text;
  pronoun @2 :ProfilePronoun;
  pictureUrl @3 :Text;
  version @4 :Text;
}

interface Shell {
  saveSharedGrain @15 (webkey :Text) -> (result :Result(CreatedGrain));
  # Redeem a sharing link before opening the identified account session.
  watchGrains @0 (query :GrainQuery, observer :GrainObserver) -> (subscription :Subscription);
  watchNotifications @1 (page :UInt32, observer :NotificationObserver, unreadOnly :Bool, grainId :Text, language :Text, summaryOnly :Bool, desktop :Bool) -> (subscription :Subscription);

  installer @2 () -> (installer :Installer);
  account @3 () -> (account :Account);

  notification @4 (key :Text) -> (notice :NotificationHandle);
  watch @5 (observer :Observer) -> (subscription :Subscription);
  dismiss @6 (id :UInt32) -> ();
  addFixture @7 () -> ();
  # Fixture state is private to this connection.
  interop @8 () -> (fixture :Fixture);
  # Available only when the operator sets RUST_SHELL_FIXTURE_SOCKET.
  # The browser never chooses a socket or receives Sandstorm Backend authority.
  markAllRead @9 () -> (result :Result(Empty));
  grainView @10 (grainId :Text) -> (view :ViewReference);
  listApps @11 (page :UInt32, appId :Text, catalog :Bool, search :Text) -> (result :Result(AppPage));
  action @12 (key :Text) -> (action :AppActionHandle);
  grain @13 (grainId :Text) -> (handle :GrainHandle);
  beginBackupRestore @14 () -> (result :Result(BackupUpload));
  # Never replay creation after a transport failure. The outcome may be unknown.
}

# Separate public bootstrap. Possession of a shared webkey never exposes Shell.
struct SharedInfo {
  saved @5 :Bool; # Compatibility with the original two-step viewer.
  existingGrainId @7 :Text; # Open through the signed-in account instead of the shared viewer.
  recipientOnly @8 :Bool; # A direct share requires the intended recipient's account.
  canSave @6 :Bool;
  title @0 :Text;
  guestsAllowed @1 :Bool;
  signedIn @2 :Bool;
  accountName @3 :Text;
  accountPictureUrl @4 :Text;
}
interface SharedSession {
  acknowledgeActivity @3 () -> (result :Result(Empty));
  close @0 () -> ();
  whenReady @1 () -> (result :Result(Empty));
  waitForViewOffer @2 () -> (result :Result(ViewOffer));
}
interface SharedShell {
  inspect @0 (webkey :Text) -> (result :Result(SharedInfo));
  open @1 (webkey :Text, revealIdentity :Bool, resume :Resume) -> (result :Result(OpenedSharedGrain));
}

# Expected application failures are values. Transport/internal failures remain
# RPC exceptions: callers must not infer that an interrupted mutation rolled back.
enum FailureCode {
  invalidInput @0;
  signInRequired @1;
  permissionDenied @2;
  notFound @3;
  conflict @4;
  rateLimited @5;
  expired @6;
  quotaExceeded @7;
  externalServiceFailed @8;
  # An external effect failed; safe explanatory text is available. Never auto-retry.
}
struct Failure {
  code @0 :FailureCode;
  message @1 :Text;
  # Safe fallback text. UI behavior must use code, not parse message.
}
struct Empty {}
struct Url { url @0 :Text; }

# Advisory account policy, not a grant. Every mutation revalidates authority.
struct InstallPermissions {
  canInstall @0 :Bool;
  canUpload @1 :Bool;
  installReason @2 :Text;
  uploadReason @3 :Text;
}
struct InstallCatalog {
  marketUrl @0 :Text;
  updates @1 :List(AppUpdate);
  permissions @2 :InstallPermissions;
}
struct AppUpdate {
  packageId @0 :Text;
  title @1 :Text;
  version @2 :Text;
  url @3 :Text;
}
enum PackageStage {
  unknown @0;
  missing @1;
  download @2;
  verify @3;
  unpack @4;
  analyze @5;
  ready @6;
  failed @7;
  delete @8;
}
struct InstallationState {
  packageId @0 :Text;
  stage @1 :PackageStage;
  progress @2 :Float64;
  # Legacy installer progress: fraction (0,1], or bytes when greater than one.
  error @3 :Text;
  appId @4 :Text;
  title @5 :Text;
  description @6 :Text;
  version @7 :Text;
  fingerprint @8 :Text;
  iconSrc @9 :Text;
  installed @10 :Bool;
  newerInstalled @11 :Bool;
  olderGrains @12 :UInt32;
  permissions @13 :InstallPermissions;
  newerGrains @14 :UInt32;
}
interface Installer {
  open @0 (packageId :Text, url :Text) -> (installation :Installation);
  # Opening observes a package; it does not initiate a download or installation.

  catalog @1 () -> (result :Result(InstallCatalog));
  upload @2 () -> (result :Result(Url));
}
struct EmailAddress {
  email @0 :Text;
  verified @1 :Bool;
  primary @2 :Bool;
}
struct Credential {
  id @0 :Text;
  service @1 :Text;
  name @2 :Text;
  pictureUrl @3 :Text;
  login @4 :Bool;
}
struct AuthorizationState {
  request @0 :Text;
  url @1 :Text;
  pending @2 :Bool;
}
enum OAuthProvider { github @0; google @1; oidc @2; }
struct AccountState {
  emailEnabled @0 :Bool;
  githubEnabled @1 :Bool;
  emails @2 :List(EmailAddress);
  credentials @3 :List(Credential);
  authorization @4 :AuthorizationState;
  googleEnabled @5 :Bool;
  oidcEnabled @6 :Bool;
  samlEnabled @7 :Bool;
  canInvite @8 :Bool;
  canDeleteOwnAccount @10 :Bool;
  ldapEnabled @9 :Bool;
}
enum DirectAccess { none @0; member @1; administrator @2; }
enum AccountStateChange { activate @0; suspend @1; scheduleDeletion @2; }
struct ManagedUser {
  deletionPending @8 :Bool;
  purging @9 :Bool;
  deletionEligibleAt @10 :Text;
  suspensionInitiator @11 :Text;
  id @0 :Text;
  name @1 :Text;
  handle @2 :Text;
  picture @3 :Text;
  access @4 :DirectAccess;
  suspended @5 :Bool;
  demo @6 :Bool;
  ownAccount @7 :Bool;
  createdAt @12 :Text;
  lastActive @13 :Text;
  credentials @14 :List(Identity);
  effectiveAccess @15 :DirectAccess;
  struct Identity {
    id @0 :Text;
    service @1 :Text;
    name @2 :Text;
    emails @3 :List(EmailAddress);
    createdAt @4 :Text;
    lastActive @5 :Text;
    login @6 :Bool;
    organizationMember @7 :Bool;
  }
}
struct UserDirectory {
  users @0 :List(ManagedUser);
  next @1 :Text;
  admins @2 :UInt32;
  members @3 :UInt32;
  visitors @4 :UInt32;
  enum Sort { id @0; created @1; lastActive @2; }
  struct Options {
    sort @0 :Sort;
    descending @1 :Bool;
    admins @2 :Bool = true;
    members @3 :Bool = true;
    visitors @4 :Bool = true;
  }
}

interface AdminConfiguration {
  struct AppSources {
    appMarketUrl @0 :Text;
    appUpdatesEnabled @1 :Bool;
    appIndexUrl @2 :Text;
    revision @3 :Text;
  }
  struct Maintenance {
    adminAlert @0 :Text;
    adminAlertTime @1 :Text;
    adminAlertUrl @2 :Text;
    revision @3 :Text;
  }
  struct Networking {
    ipBlacklist @0 :Text;
    revision @1 :Text;
    disableWebPush @2 :Bool;
  }
  struct Personalization {
    serverTitle @0 :Text;
    splashUrl @1 :Text;
    signupDialog @2 :Text;
    termsUrl @3 :Text;
    privacyUrl @4 :Text;
    whitelabelCustomLoginProviderName @5 :Text;
    whitelabelHideSendFeedback @6 :Bool;
    whitelabelHideTroubleshooting @7 :Bool;
    whiteLabelHideAbout @8 :Bool;
    whitelabelUseServerTitleForHomeText @9 :Bool;
    revision @10 :Text;
  }
  struct Organization {
    emailEnabled @0 :Bool;
    emailDomain @1 :Text;
    googleEnabled @2 :Bool;
    googleDomain @3 :Text;
    ldapEnabled @4 :Bool;
    samlEnabled @5 :Bool;
    oidcEnabled @6 :Bool;
    disallowGuests @7 :Bool;
    shareContacts @8 :Bool;
    revision @9 :Text;
  }
  struct HostingManagement {
    quotaEnabled @0 :Bool;
    quotaLdapAttribute @1 :Text;
    reserved @2 :Void;
    revision @3 :Text;
  }
  struct Providers {
    emailToken @0 :Bool;
    google @1 :Bool;
    ldap @2 :Bool;
    saml @3 :Bool;
    oidc @4 :Bool;
  }
  struct State {
    appSources @0 :AppSources;
    maintenance @1 :Maintenance;
    networking @2 :Networking;
    personalization @3 :Personalization;
    organization @4 :Organization;
    hostingManagement @5 :HostingManagement;
    providers @6 :Providers;
    logoUrl @7 :Text;
    defaultIpBlacklist @8 :Text;
  }
  read @0 () -> (result :Result(State));
  saveAppSources @1 (settings :AppSources) -> (result :Result(Empty));
  saveMaintenance @2 (settings :Maintenance) -> (result :Result(Empty));
  saveNetworking @3 (settings :Networking) -> (result :Result(Empty));
  savePersonalization @4 (settings :Personalization) -> (result :Result(Empty));
  saveOrganization @5 (settings :Organization) -> (result :Result(Empty));
  saveHostingManagement @6 (settings :HostingManagement) -> (result :Result(Empty));
  uploadLogo @7 (content :Data) -> (result :Result(Empty));
  resetLogo @8 () -> (result :Result(Empty));
}

interface AdminIdentity {
  enum Kind { emailToken @0; google @1; github @2; ldap @3; oidc @4; saml @5; smtp @6; }

  struct Configuration {
    kind @0 :Kind;
    clientId @1 :Text;
    serverUrl @2 :Text;
    clientAuthMethod @3 :Text;
    ldapNamespace @20 :Text;
    ldapUrl @4 :Text;
    ldapBase @5 :Text;
    ldapSearchUsername @6 :Text;
    ldapFilter @7 :Text;
    ldapNameField @8 :Text;
    ldapEmailField @9 :Text;
    ldapSearchBindDn @10 :Text;
    ldapCaCert @11 :Text;
    samlEntryPoint @12 :Text;
    samlLogout @13 :Text;
    samlEntityId @14 :Text;
    samlPublicCert @15 :Text;
    hostname @16 :Text;
    port @17 :UInt16 = 25;
    username @18 :Text;
    returnAddress @19 :Text;
    smtpTlsMode @21 :Text; # Empty = legacy automatic, otherwise implicit or starttls.
    smtpCaPem @22 :Text;
  }
  struct Saved {
    config @0 :Configuration;
    enabled @1 :Bool;
    hasSecret @2 :Bool;
    resetFrom @3 :Text;
  }
  struct State { entries @0 :List(Saved); mainUrl @1 :Text; }
  struct Edit {
    config @0 :Configuration;
    union { keepSecret @1 :Void; replaceSecret @2 :Text; }
    refreshDiscovery @3 :Bool;
  }
  read @0 () -> (result :Result(State));
  save @1 (edit :Edit) -> (result :Result(Empty));
  disable @2 (kind :Kind) -> (result :Result(Empty));
  testSend @3 (edit :Edit, recipient :Text) -> (result :Result(Empty));
  # Match login credentials, regardless of which provider started each session.
  # SMTP is not a sign-in method and is rejected if the caller omits kind.
  signOutProvider @4 (kind :Kind = smtp) -> (result :Result(Empty));
}

interface AdminCertificates {
  struct Status {
    expiresMillis @0 :Int64;
    renewAtMillis @1 :Int64;
    currentlyRenewing @2 :Bool;
    hasAccount @3 :Bool;
    directory @4 :Text;
    email @5 :Text;
    provider @6 :Text;
    managedDomain @7 :Text;
  }
  read @0 () -> (result :Result(Status));
  terms @1 (directory :Text) -> (result :Result(Url));
  createAccount @2 (directory :Text, email :Text, agreeToTerms :Bool) -> (result :Result(Empty));
  forgetAccount @3 () -> (result :Result(Empty));
  configureProvider @4 (provider :Text, options :Text) -> (result :Result(Empty));
  forgetProvider @5 () -> (result :Result(Empty));
  upload @6 (chain :Text, key :Text) -> (result :Result(Empty));
  renew @7 () -> (result :Result(Empty));
}

interface AdminMonitoring {
  struct Counts { users @0 :Float64; grains @1 :Float64; }
  struct Status { active @0 :Counts; wildcardUrl @1 :Text; }
  struct Usage { reporting @0 :Reporting; recent @1 :Counts; today @2 :Counts; statsToken @3 :Text; }
  enum Reporting { undecided @0; enabled @1; disabled @2; }
  struct Sample { id @0 :Text; timestamp @1 :Text; periods @2 :List(Counts); }
  struct History { samples @0 :List(Sample); hasMore @1 :Bool; }
  struct AppCounts { owners @0 :Float64; sharedUsers @1 :Float64; grains @2 :Float64; }
  struct App { id @0 :Text; title @1 :Text; periods @2 :List(AppCounts); }
  struct Apps { rows @0 :List(App); }
  status @0 () -> (result :Result(Status));
  usage @1 () -> (result :Result(Usage));
  history @2 (beforeId :Text) -> (result :Result(History));
  apps @3 (sampleId :Text) -> (result :Result(Apps));
  setReporting @4 (enabled :Bool) -> (result :Result(Empty));
  rotateStatsToken @5 () -> (result :Result(Empty));
  listScheduledTasks @6 (after :Text) -> (result :Result(ScheduledTaskPage));
}

interface AdminResources {
  struct App {
    id @0 :Text;
    name @1 :Text;
    description @2 :Text;
    packageId @3 :Text;
    selected @4 :Bool;
    selectedPackage @5 :Text;
    suite @6 :Text;
    status @7 :Text;
    progress @8 :Float64;
  }
  struct AppChange {
    id @0 :Text;
    expectedSelected @1 :Bool;
    expectedPackage @2 :Text;
    select @3 :Bool;
    packageId @4 :Text;
  }
  enum Kind { outbound @0; tls @1; inbound @2; }
  struct Grant {
    id @0 :Text;
    kind @1 :Kind;
    revoked @2 :Bool;
    created @3 :Text;
    introducer @4 :Text;
    introducerId @5 :Text;
    recipient @6 :Text;
    owner @7 :Text;
    grainId @8 :Text;
    appId @9 :Text;
    appTitle @10 :Text;
    icon @11 :Text;
    introducerPicture @12 :Text;
    ownerPicture @13 :Text;
  }
  struct Link { url @0 :Text; }
  apps @0 () -> (result :Result(List(App)));
  saveApps @1 (changes :List(AppChange)) -> (result :Result(Empty));
  grants @2 (after :Text) -> (result :Result(List(Grant)), next :Text);
  grant @3 (kind :Kind) -> (result :Result(Link));
  revoke @4 (id :Text) -> (result :Result(Empty));
}

struct LinkProgress {
  union {
    pending @0 :Void;
    completed @1 :AccountState;
  }
}

interface Account {
  deleteOwnAccount @31 (feedback :Text) -> (result :Result(Empty));
  linkLdap @28 (username :Text, password :Text) -> (result :Result(AccountState));
  pollOAuth @29 (provider :OAuthProvider, request :Text) -> (result :Result(LinkProgress));
  pollSaml @30 (request :Text) -> (result :Result(LinkProgress));
  logoutOtherSessions @27 () -> (result :Result(Empty));
  changeUserState @21 (id :Text, expected :AccountStateChange, change :AccountStateChange) -> (result :Result(ManagedUser));
  adminConfiguration @22 () -> (service :AdminConfiguration);
  adminIdentity @23 () -> (service :AdminIdentity);
  adminCertificates @24 () -> (service :AdminCertificates);
  adminMonitoring @25 () -> (service :AdminMonitoring);
  adminResources @26 () -> (service :AdminResources);
  listUsers @18 (search :Text, after :Text, options :UserDirectory.Options) -> (result :Result(UserDirectory));
  readUser @19 (id :Text) -> (result :Result(ManagedUser));
  setUserAccess @20 (id :Text, expected :DirectAccess, access :DirectAccess) -> (result :Result(ManagedUser));
  createInvitation @15 () -> (result :Result(Url));
  emailInvitation @17 (recipient :Text, subject :Text, message :Text) -> (result :Result(Empty));
  acceptInvitation @16 (key :Text) -> (result :Result(Empty));
  readProfile @9 () -> (result :Result(AccountProfile));
  updateProfile @10 (profile :ProfileEdit) -> (result :Result(AccountProfile));
  preparePictureUpload @11 () -> (result :Result(Url));
  # Returns an account-bound, same-origin image upload URL; POST with the session cookie.
  # Account authority is revalidated for every operation. Never replay mutations.

  read @0 () -> (result :Result(AccountState));
  setPrimaryEmail @1 (email :Text) -> (result :Result(AccountState));
  sendEmail @2 (email :Text, allowLogin :Bool) -> (result :Result(AccountState));
  verifyEmail @3 (email :Text, code :Text, allowLogin :Bool) -> (result :Result(AccountState));
  unlink @4 (credentialId :Text) -> (result :Result(AccountState));
  setLoginAllowed @5 (credentialId :Text, allowed :Bool) -> (result :Result(AccountState));
  startSaml @12 () -> (result :Result(AccountState));
  finishSaml @13 (request :Text) -> (result :Result(AccountState));
  cancelSaml @14 (request :Text) -> (result :Result(AccountState));
  startOAuth @6 (provider :OAuthProvider) -> (result :Result(AccountState));
  finishOAuth @7 (provider :OAuthProvider, request :Text) -> (result :Result(AccountState));
  cancelOAuth @8 (provider :OAuthProvider, request :Text) -> (result :Result(AccountState));
}


struct PowerboxRole { key @0 :Text; title @1 :Text; }
enum HttpOAuthProvider { none @0; github @1; google @2; }
struct PowerboxCandidate {
  key @0 :Text;
  title @1 :Text;
  detail @2 :Text;
  iconSrc @3 :Text;
  uiView @4 :Bool;
  hostedObject @5 :Bool;
  urlInput @6 :Bool;
  emailInput @7 :Bool;
  oauthProvider @8 :HttpOAuthProvider;
  roles @9 :List(PowerboxRole);
  identity @10 :Bool;
  disabledReason @11 :Text;
  reserved @12 :Void;
  preferred @13 :Bool;
  appTitle @14 :Text;
}
struct PowerboxChoices { candidates @0 :List(PowerboxCandidate); limited @1 :Bool; reserved @2 :Void; hasMore @3 :Bool; }
struct PowerboxProvider { title @0 :Text; origin @1 :Text; url @2 :Text; }
struct PowerboxCompletion { token @0 :Text; descriptor @1 :Text; }
struct PowerboxState {
  union {
    waiting @0 :Void;
    choices @1 :PowerboxChoices;
    provider @2 :PowerboxProvider;
    oauth @3 :AuthorizationState;
    email @4 :Text;
    complete @5 :PowerboxCompletion;
    closed @6 :Void;
  }
}
struct PowerboxSelection {
  key @0 :Text;
  union {
    direct @1 :Void;
    view @2 :Text;
    # Permission role key supplied by the selected candidate; "all" grants all access.
    hosted @3 :Void;
    reserved @4 :Void; # Retired manual capability link selection.
    url @5 :Text;
    sendEmail @6 :Text;
    verifyEmail @7 :Text;
    startOAuth @8 :Void;
    finishOAuth @9 :Void;
    identity @10 :Text; # Permission role for sharing the requesting grain with a person.
  }
}
interface PowerboxRequest {
  select @0 (selection :PowerboxSelection) -> (result :Result(PowerboxState));
  poll @1 () -> (result :Result(PowerboxState));
  cancel @2 () -> ();
  nested @3 (query :List(Text)) -> (request :PowerboxRequest, result :Result(PowerboxState));
  acknowledge @4 (token :Text) -> ();
  # One-based continuation page. Zero advances the original unfiltered cursor.
  more @5 (page :UInt32, search :Text) -> (result :Result(PowerboxState));
  # Child authority is derived from the active provider session, never a browser ID.
  # Explicit cancellation invalidates descendants. Release also cleans up when
  # there are no in-flight calls or child capabilities retaining this object.
}

struct Result(T) {
  union {
    unset @0 :Void;
    value @1 :T;
    failure @2 :Failure;
  }
}

interface InstallationObserver { changed @0 (result :Result(InstallationState)) -> (); }
interface Installation {
  read @0 () -> (result :Result(InstallationState));
  download @1 (retry :Bool = false) -> (result :Result(InstallationState));
  confirm @2 (allowDowngrade :Bool = false) -> (result :Result(InstallationState));
  upgrade @3 () -> (result :Result(InstallationState));
  watch @4 (observer :InstallationObserver) -> (subscription :Subscription);
  downgradeGrains @5 () -> (result :Result(InstallationState));
  # Only grains running a newer version are affected.
  # Release/cancel ends observation only. Confirmed installations and shared
  # package downloads persist. There is deliberately no cancel-download method.
}

enum GrainSort { recent @0; title @1; }
enum GrainOwnership { all @0; owned @1; shared @2; }
struct GrainQuery {
  search @0 :Text;
  appId @1 :Text;
  sort @2 :GrainSort;
  ownership @3 :GrainOwnership;
  page @4 :UInt32;
  trash @5 :Bool;
  # Live offset pages of 100 rows. Membership may shift as data changes.
}
struct GrainPage { upserts @0 :List(Grain); hasMore @1 :Bool; page @2 :UInt32; delta @3 :ListDelta; }
struct NotificationPage { upserts @0 :List(Notification); total @1 :UInt32; page @2 :UInt32; delta @3 :ListDelta; desktop @4 :List(Text); }
interface GrainObserver { update @0 (result :Result(GrainPage)) -> (); }
interface NotificationObserver { update @0 (result :Result(NotificationPage)) -> (); }

# Sharing authority is restricted to the parent grain lease. Closing that lease
# invalidates retained Sharing capabilities. Grant IDs are scoped selectors,
# never authority by themselves. The server revalidates every operation.
struct ShareRole {
  union {
    none @0 :Void;
    all @1 :Void;
    roleId @2 :UInt32;
  }
}
struct ShareLabelEdit { expected @0 :Text; value @1 :Text; }
struct ShareRoleEdit { expectedVersion @0 :Text; value @1 :ShareRole; }
struct ShareRoleDefinition {
  id @0 :UInt32;
  title @1 :Text;
  description @2 :Text;
  obsolete @3 :Bool;
}
enum ShareGrantKind { link @0; person @1; grain @2; }
struct ShareGrant {
  id @0 :Text;
  label @1 :Text;
  union {
    role @2 :ShareRole;
    custom @3 :Void;
  }
  kind @4 :ShareGrantKind;
  recipient @5 :Text;
  recipientPictureUrl @6 :Text;
  editable @7 :Bool;
  inherited @8 :Bool;
  created @9 :Text;
  revocable @10 :Bool;
  roleVersion @11 :Text;
}
struct SharingState {
  roles @0 :List(ShareRoleDefinition);
  defaultRole @1 :ShareRole;
  grants @2 :List(ShareGrant);
  owner @3 :Bool;
  private @4 :Bool;
}
struct ShareLink { token @0 :Text; }
interface Sharing {
  read @0 () -> (result :Result(SharingState));
  create @1 (label :Text, role :ShareRole) -> (result :Result(ShareLink));
  # This bearer token is for trusted shell UI only; never forward it to the app.
  edit @2 (id :Text, label :ShareLabelEdit, role :ShareRoleEdit) -> (result :Result(Empty));
  # An absent edit preserves the field. Each changed field compares its original value.
  revoke @3 (id :Text) -> (result :Result(Empty));
  # Mutation outcomes must not be replayed automatically after transport failure.
}


# An account-bound notice handle is a selector, not an enduring permission grant.
# Every call rechecks the linked account and applies the notification policy.
# Details and reporting preferences also check notice type and administrator authority.
enum ReportingPreference { unset @0; disabled @1; enabled @2; }
struct StatisticsDetails {
  preference @0 :ReportingPreference;
  sample @1 :Text;
  # A formatted report for display, not a JSON-encoded RPC result.
}
struct ReferralPerson { name @0 :Text; pictureUrl @1 :Text; }
struct ReferralDetails {
  enabled @0 :Bool;
  pending @1 :List(ReferralPerson);
  completed @2 :List(ReferralPerson);
}
struct NotificationDetails {
  union {
    statistics @0 :StatisticsDetails;
    referrals @1 :ReferralDetails;
    identity @2 :Void;
  }
}
interface NotificationHandle {
  read @0 () -> (result :Result(NotificationDetails));
  setStatisticsReporting @1 (enabled :Bool) -> (result :Result(StatisticsDetails));
  # Only valid for a statistics notice owned by a current administrator.
  # Success deletes reporting notices. Never replay an uncertain write.
  dismiss @2 () -> (result :Result(Empty));
  markRead @3 () -> (result :Result(Empty));
  # These act only on this notice. Missing/foreign markRead is a harmless no-op,
  # matching Meteor; an empty selector never means all notices.
}

# Options for app-requested API credentials. Pointer presence preserves optional
# discovery fields. The server validates the request and enforces token policy.
struct TemplateOptions {
  petname @0 :Text;
  role @1 :TemplateRole;
  forSharing @2 :Bool;
  unauthenticated @3 :TemplateDiscovery;
}
struct TemplateRole {
  union {
    none @0 :Void;
    allAccess @1 :Void;
    roleId @2 :Int32;
    # Matches Meteor roleAssignmentPattern (Match.Integer).
  }
  addPermissions @3 :List(Bool);
  removePermissions @4 :List(Bool);
}
struct TemplateDiscovery {
  options @0 :Options;
  resources @1 :List(Resource);
  struct Options { dav @0 :List(Text); }
  struct Resource {
    path @0 :Text;
    type @1 :Text;
    language @2 :Text;
    encoding @3 :Text;
    body @4 :Text;
  }
}
struct TemplateToken {
  token @0 :Text;
  host @1 :Text;
}

struct CreatedGrain { grainId @0 :Text; }
struct GrainTitle { title @0 :Text; ownerTitle @1 :Text; }

# The view and its lease are issued together only on success. Release late
# successes after cancellation; a failure carries no session capability.
struct OpenedGrain {
  view @0 :GrainView;
  session @1 :GrainSession;
  resumeKey @2 :Text;
}

struct AppPage { actions @0 :List(AppAction); limited @1 :Bool; mostUsed @2 :List(AppAction); total @3 :UInt32; }
struct OpenedSharedGrain { view @0 :GrainView; session @1 :SharedSession; resumeKey @2 :Text; recoverySeconds @3 :UInt32; }

# Metadata lists carry no capabilities or live session credentials. These
# selectors are account-bound. Each operation revalidates access.
interface AppActionHandle {
  create @0 (title :Text) -> (result :Result(CreatedGrain));
  # Durable creation is separate from opening a UI session. Never replay.
}
interface ViewReference {
  open @0 (resume :Resume) -> (result :Result(OpenedGrain));
  # A reference is independent of a particular iframe lease and route ID.
  # A fresh open creates a separately owned session. Closing it keeps this
  # reference usable, subject to current authorization. The grainView factory
  # currently resolves root views; future view sources can implement this API.
}

# Account-owned management selector; never requires opening a grain session.
enum GrainDisposition {
  active @0;
  trashed @1;
  unavailable @2;
  ownerTrashed @3; # Still in the recipient's list. Only the owner can restore access.
}
struct GrainManagementState { disposition @0 :GrainDisposition; }
struct BackupDownload { url @0 :Text; }
struct ScheduledTaskInfo {
  description @0 :Text;
  period @1 :Text;
  next @2 :Text;
  created @3 :Text;
  stopped @4 :Bool;
  grainId @5 :Text;
}
struct ScheduledTaskPage { tasks @0 :List(ScheduledTaskInfo); nextCursor @1 :Text; }
interface GrainHandle {
  cloneGrain @8 () -> (result :Result(CreatedGrain));
  acknowledgeActivity @6 (lease :Text) -> (result :Result(Empty));
  listScheduledTasks @7 (after :Text) -> (result :Result(ScheduledTaskPage));
  read @0 () -> (result :Result(GrainManagementState));
  trash @1 () -> (result :Result(Empty));
  restore @2 () -> (result :Result(Empty));
  remove @3 () -> (result :Result(Empty));
  # Permanently deletes owned trashed grains; forgets the caller's trashed shares.
  restart @4 () -> (result :Result(Empty));
  # Owner-only shutdown preserving sessions; caller reloads its iframe on success.
  prepareBackup @5 () -> (result :Result(BackupDownload));
  # Owner-only archive creation. URL is an account-bound Rust HTTP download.
}

# One upload and one restore per capability. Closing it does not replay or undo a
# restore; abandoned archives expire under the existing two-hour cleanup policy.
struct BackupUpload { url @0 :Text; restore @1 :BackupRestore; }
interface BackupRestore {
  restore @0 () -> (result :Result(CreatedGrain));
  cancel @1 () -> (result :Result(Empty));
}
