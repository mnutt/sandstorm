# Nightwatch coverage in Rust shell tests

Each row describes a legacy case, including conditional demo variants and the disabled upgrade gate.
Paths in the first column are relative to the repository's tests directory.
Playwright files are in [frontend/tests](frontend/tests). Rust RPC tests are in [server/src/repository](server/src/repository). A different fixture app or accessible label
is acceptable when the observable behavior is the same. This table assesses behavior, excluding
pixel comparisons. It records code coverage by inspection, not a successful run of every suite.

* **Rust** exercises the behavior through the Rust UI or its installed gateway.
* **Rust RPC** exercises public Cap’n Proto methods through an authenticated, in-process
  shell client. The evidence column lists complementary repository, Playwright or worker checks.
* **Bridge** runs the legacy client or server assertion through Playwright on a dual-shell installation.
  It provides no evidence of native Rust implementation.
* **Partial** identifies related coverage and the remaining assertion or flow.
* **Unsupported** marks a legacy workflow deliberately omitted from the Rust shell.
* **Gap** has no identified equivalent.

Run `make -C rust-shell test-interop` for Bridge coverage and the two Meteor grain
fixtures (profile propagation and AppHooks). A prebuilt `SANDSTORM_METEOR_TESTAPP_PATH`
also enables those grain fixtures on the standalone server.

Run `node --test tests/nightwatch-coverage.test.mjs` from `rust-shell/frontend` to check the
inventory against both values of RUN_XFAIL. The check catches missing and stale rows.
Reviewers still need to compare the assertions when a case changes.

| Legacy file | Nightwatch export | Coverage | Evidence or remaining work |
| --- | --- | --- | --- |
| apps/backgrounding.js | Install | Rust | standalone-grain.mjs installs the same local app used in verifyBackgrounding |
| apps/backgrounding.js | Test Notification | Rust | recovery.mjs verifyBackgrounding checks the badge, user cancellation and supervisor log |
| apps/backgrounding.js | Install Wakelock Dropper | Rust | standalone-grain.mjs installs the local app with timed wake lock release |
| apps/backgrounding.js | Test Notification Wakelock Dropper | Rust | recovery.mjs verifyBackgrounding checks timed release without cancellation |
| apps/collections.js | Test Collections | Rust | collections-click.mjs checks editor and viewer roles, a cycle, Bob sharing with Carol and Carol losing access after unlinking |
| apps/collections.js | Test collections anonymous user | Rust | collections-click.mjs follows viewer and editor links anonymously, then reopens the editor link as Dave |
| apps/ip-networking.js | Test Ip Networking | Rust | recovery.mjs outboundNetwork |
| apps/ip-networking.js | Test Ip Interface | Rust | recovery.mjs inboundNetwork |
| apps/powerbox.js | Test Powerbox | Unsupported | Generic offer links and manual import are omitted. |
| apps/powerbox.js | Test PowerboxSave | Unsupported | Saving a capability transferred by manual link is omitted. |
| apps/powerbox.js | Test Powerbox with failing requirements | Unsupported | The manual offer flow for testing failed requirements is omitted. |
| apps/powerbox.js | Test Powerbox embedded request flow | Rust | recovery.mjs verifyPowerboxQueries selects another grain as the embedded provider and checks its result |
| apps/powerbox.js | Test Powerbox query | Rust | recovery.mjs verifyPowerboxQueries compares two candidates for exact, unmatched, wildcard and multi-descriptor queries |
| apps/roundcube.js | Install | Rust | roundcube.mjs installs the same package, creates a mailbox and checks the Rust default title “New Roundcube Mailbox” |
| apps/roundcube.js | Incoming Mail | Rust | roundcube.mjs reads the mailbox identity, delivers a message over SMTP and checks the first inbox subject |
| apps/roundcube.js | Sending Mail | Rust | roundcube.mjs sends from the mailbox identity and checks sender, recipient, subject and exact text at a local SMTP sink |
| apps/schedule.js | Test periodic tasks | Rust | recovery.mjs verifyScheduledJobs checks two periods in the debug log |
| apps/schedule.js | Test canceling tasks | Rust | recovery.mjs verifyScheduledJobs checks two periods in the debug log |
| apps/schedule.js | Test one-shot tasks | Rust | recovery.mjs verifyScheduledJobs checks two periods in the debug log |
| apps/web-publishing.js | Basic web publishing | Rust | recovery.mjs web-publishing opens the public page in new browser contexts |
| apps/web-publishing.js | Web publishing with grain shutdown | Rust | recovery.mjs web-publishing opens the public page in new browser contexts |
| tests/account-settings.js | Test profile changes passing to testapp | Rust | recovery.mjs verifyProfileInApp checks name, picture, handle, pronouns and runtime in the Meteor app |
| tests/account-suspension.js | Test account suspension and deletion | Partial | admin_rpc_tests.rs checks non-admin denial. account-suspension.mjs checks billing refusal, admin and voluntary deletion notices, feedback, organization restrictions, suspension and reactivation of linked resources, cancellation by signing in, and overdue cleanup. installed.mjs retains the legacy bridge for payment callbacks. |
| tests/account.js | Test link credentials | Partial | account_settings/rpc_tests.rs covers primary email selection, login changes and unlink restrictions. account-linking.mjs checks an existing login conflict, demotion and sharing a non-login email between accounts. The installed Rust shell lacks the demo upgrade and its profile defaults. |
| tests/account.js | Test try login with non-login credential | Rust | standalone-setup.mjs verifyCredentialLink checks the refusal message and signed-out session |
| tests/account.js | Test link credential from unused account | Rust | standalone-setup.mjs verifyCredentialLink checks reassignment, old session closure and login into the destination account |
| tests/account.js | Test LDAP quota lookup returns current value | Rust | recovery.mjs nativeDirectoryLogin checks quota refresh and cache retention without a directory lookup when the primary address loses verification |
| tests/account.js | Test email credential link waits for link result | Rust | account_settings/rpc_tests.rs checks invalid codes, successful linking, replay and unlinking. account-linking.mjs checks link failure, expiration and one successful submission across two tabs. recovery.mjs hostedPowerbox checks correction of a mistyped verification code. |
| tests/account.js | Test email token creation and login behavior | Rust | account-linking.mjs and recovery.mjs nativeEmailDelivery check SMTP content, origin validation, standalone confirmation, pending-code limits, correction, whitespace and one-use sign-in |
| tests/admin.js | Test admin methods | Partial | standalone-setup.mjs and standalone-admin.mjs check providers, SMTP envelopes and individual invitation links, organization rules, TLS, monitoring, capabilities and access restrictions. admin_rpc_tests.rs checks configuration and identity permission failures. invitations/rpc_tests.rs checks admin demotion and redemption of legacy quota and plan metadata. standalone-admin-identity.mjs, standalone-setup.mjs and admin_identity/sign_out_tests.rs check provider-wide sign-out. Bulk quota edits by email address and quotas on new invitations are **unsupported in Rust**. Only the Meteor AdminMethods bridge exercises those operations. |
| tests/admin.js | Test admin cannot remove own admin permission | Rust RPC | admin_rpc_tests.rs checks rejection of self-demotion and its message. standalone-setup.mjs checks the read-only role |
| tests/admin.js | Test admin pages | Rust | standalone-admin.mjs checks navigation to every legacy section. The standalone setup and admin tests exercise the controls on each page. |
| tests/apihost.js | Install and launch test app | Rust | standalone-grain.mjs verifyGrainCreation and verifyClientOffer |
| tests/apihost.js | Test renderTemplate with static host info | Rust | standalone-grain.mjs verifyGrainCreation and verifyClientOffer |
| tests/appHooks.js | Test saving and restoring capabilities via AppHooks | Rust | recovery.mjs app-hooks schedules a Meteor callback, stops the grain, and verifies restoration and execution of the saved ID in the debug log |
| tests/appdemo.js | Test appdemo link | Unsupported | Rust omits the `/appdemo/:appId` flow that starts a temporary demo account and opens a new grain for the selected app. |
| tests/autoupdate.js | Test autoupdates | Rust | recovery.mjs verifyAutoupdate refreshes a local app index, opens the update notification, installs the release, and verifies the persisted version and cleared notification |
| tests/backend-restore.js | Backend restores clean up failures and serialize deletion | Rust | recovery.mjs creates a grain in the Rust UI. fixture/backend-restore.c++ checks ID rejection, failed extraction cleanup, existing files, metadata, and deletion during restore |
| tests/backup-restore.js | Test backup and restore | Rust | recovery.mjs web-publishing checks metadata and changed data in the downloaded ZIP and the independently restored app |
| tests/basic.js | Test title | Rust | auth.test.mjs signInAccountAndApps |
| tests/basic.js | Test login command | Rust | auth.test.mjs signInAccountAndApps |
| tests/basic.js | Test setup session clear invalidates token | Rust | recovery.mjs verifyBrowserSetup checks authorized configuration, session removal after promotion, and denial with the old cookie |
| tests/basic.js | Test OIDC signin URL and index migration coverage | Rust | recovery.mjs nativeOidcLogin and rust-only check the authorization URL, missing configuration and index upgrade. oidc_tests.rs checks email claims and bootstrap_tests.rs checks duplicate IDs |
| tests/basic.js | Test replica migration coordination | Rust | recovery.mjs rust-only checks pending initialization at startup. bootstrap_tests.rs concurrent_standalone_migrations checks both callers, restart and read failure. Rust runs migrations directly without Meteor observers |
| tests/basic.js | Test demo login command | Unsupported | Rust omits temporary account sign-in through `/demo`. |
| tests/grain.js | Demo: Test local install | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test upgrade | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test downgrade | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test remote install | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test new grain | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test grain frame | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test grain restart | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Demo: Test grain debug | Unsupported | This variant requires a temporary demo account. See the separate dev account case. |
| tests/grain.js | Dev Account- Test local install | Rust | standalone-grain.mjs verifyUploadedUpgrade installs a local SPK |
| tests/grain.js | Dev Account- Test upgrade | Rust | standalone-grain.mjs verifyUploadedUpgrade checks replacement and downgrade refusal |
| tests/grain.js | Dev Account- Test downgrade | Rust | standalone-grain.mjs verifyUploadedUpgrade checks replacement and downgrade refusal |
| tests/grain.js | Dev Account- Test remote install | Rust | standalone-grain.mjs verifyGrainCreation downloads the package, creates a grain and checks the app heading |
| tests/grain.js | Dev Account- Test new grain | Rust | standalone-grain.mjs verifyGrainCreation downloads the package, creates a grain and checks the app heading |
| tests/grain.js | Dev Account- Test grain frame | Rust | standalone-grain.mjs verifyGrainCreation downloads the package, creates a grain and checks the app heading |
| tests/grain.js | Dev Account- Test grain restart | Rust | auth.test.mjs Grain management restarts and checks the new frame |
| tests/grain.js | Dev Account- Test grain debug | Rust | recovery.mjs verifyGrainDebugLog |
| tests/grain.js | Test grain not found | Rust | recovery.mjs verifyGrainLinks checks sign-in first, then the missing grain message |
| tests/grain.js | Test clone grain title | Rust | recovery.mjs verifyGrainLinks checks a distinct copy, persisted title, independent app data and unchanged source title. shared-workspace.test.mjs checks pending clones across tab switches |
| tests/grain.js | Sign in at grain URL | Rust | recovery.mjs verifyGrainLinks and verifyResharing sign in at direct and shared URLs, save access and repeat after logout |
| tests/grain.js | Logging out closes grain | Rust | recovery.mjs verifyGrainLinks checks logout and frame cleanup |
| tests/grain.js | Test grain anonymous user | Rust | recovery.mjs verifyGrainLinks opens a shared app while signed out |
| tests/grain.js | Test roleless sharing | Rust | recovery.mjs verifyResharing creates and follows a three-person chain with no app roles, checks that revoking the source removes both recipients’ account access |
| tests/grain.js | Test role sharing | Rust | recovery.mjs verifyResharing checks the default editor role and effective edit permission for both recipients before revocation |
| tests/grain.js | Test grain reveal identity interstitial | Rust | recovery.mjs verifyResharing checks anonymous access, automatic redemption on identity reveal, stable identity after login, and direct opening for owners and link creators |
| tests/i18n.js | Test TAPi18n replacement behavior | Unsupported | The Svelte shell omits the Meteor TAPi18n API and Blaze template helpers. installed.mjs still checks lookup, interpolation, locale fallback and wrapper behavior in Meteor. |
| tests/notifications.js | Test notification server behavior | Rust RPC | notifications/rpc_tests.rs notification_account_scope checks ownership, typed failures and account-wide reads. recovery.mjs verifyNotifications checks sender visibility, dismissal and two-app package cleanup with Meteor paused |
| tests/organization.js | Test organization membership and login validation | Rust RPC | organization_tests.rs checks the eight legacy cases plus whitespace, provider precedence and empty values in Rust and Account.readUser. It verifies each account’s credential IDs, login flags and membership, disabled sign-in, and distinct 400 creation and 403 login denials |
| tests/payments.js | Test payment customer, card, and subscription methods | Bridge | installed.mjs PaymentMethods |
| tests/payments.js | Test payment webhooks and Mailchimp refresh | Bridge | installed.mjs PaymentWebhooksAndMailchimp |
| tests/postmessage-api.js | Install and launch test app | Rust | standalone-grain.mjs verifyGrainCreation launches the local test app |
| tests/postmessage-api.js | Test setPath | Rust | auth.test.mjs Workspace and Powerbox exercises frame messages and native sharing |
| tests/postmessage-api.js | Test setTitle | Rust | auth.test.mjs Workspace and Powerbox exercises frame messages and native sharing |
| tests/postmessage-api.js | Test setTitle to blank | Rust | auth.test.mjs Workspace and Powerbox exercises frame messages and native sharing |
| tests/postmessage-api.js | Test startSharing | Rust | auth.test.mjs Workspace and Powerbox exercises frame messages and native sharing |
| tests/postmessage-api.js | Test startSharing with pathname and hash | Rust | auth.test.mjs Workspace and Powerbox exercises frame messages and native sharing |
| tests/postmessage-api.js | Test showConnectionGraph | Rust | auth.test.mjs Workspace and Powerbox exercises frame messages and native sharing |
| tests/postmessage-api.js | Test renderTemplate | Rust | auth.test.mjs template rendering and standalone-grain.mjs verifyClientOffer exercise issued API credentials |
| tests/powerbox-contacts.js | Test powerbox request contact | Rust | recovery.mjs hostedPowerbox shares with a contact through the picker and checks that the app can restore the saved identity until the recipient trashes the grain |
| tests/release-gate-upgrade.js | Existing build-308 grain survives the platform upgrade | Rust | Opt-in test-upgrade-308 runs upgrade-from-308.mjs to reopen the original grain in standalone Rust and check its URL, profile and classic runtime after migration |
| tests/restore-open-grains.js | Test restore open grains | Rust | auth.test.mjs workspace restoration and shared-workspace.test.mjs saved tabs |
| tests/scheduled-jobs.js | Test scheduled jobs publication authorization | Rust RPC | scheduled_task_list.rs checks owner and admin scope, metadata without callbacks, moved jobs and admin demotion. standalone-grain.mjs checks automatic updates in the open toolbar and the server-wide admin list. |
| tests/sharing.js | Test open direct share link | Rust | recovery.mjs verifyDirectShare checks the recipient’s personal title, grain URL and editor access when already signed in, signed out or switching accounts, plus failed logout, deep links, workspace cleanup, revocation and retention of the original grant |
| tests/sharing.js | Test revoked share link | Rust | recovery.mjs verifyGrainLinks checks the revoked link message as guest and member |
| tests/sharing.js | Test share popup no permission | Rust | recovery.mjs verifyGrainLinks checks missing controls before and after sign-in |
| tests/system-api.js | Test system api | Rust | recovery.mjs verifyGrainDebugLog checks testSystemApi success |
| tests/transfers.js | Test transfer methods | Rust | standalone-transfers.mjs checks authorization, invalid invitations, concurrent offers, grain selection, start, pause, retry, stale controls and cancellation. repository/transfers.rs checks membership, ownership, metadata, lost commit acknowledgments and duplicate prevention. |
| tests/transfers.js | Test transfer routes | Rust | standalone-transfers.mjs checks listing, preparing an owned grain, rejection of an unknown grain, one-use backup delivery and revocation. |
| tests/transfers.js | Test transfer downloader | Rust | standalone-transfers.mjs uses a loopback peer and a real grain backup to check fresh preparation after HTTP 403, retry of the same file after HTTP 425, restore, queue advancement and pause without error, server restart, reload and retry after failed revocation. |
| tests/trash.js | Test grain trash | Rust | grain_management/rpc_tests.rs checks owner and recipient dispositions across grant, trash, restore and removal. recovery.mjs verifyGrainTrash checks separate owner and recipient messages, list actions, restoration from the grain URL and reopening. withoutMeteor checks permanent deletion and recipient-only removal. |
| tests/trash.js | Test topbar trash button | Rust | recovery.mjs verifyGrainTrash opens a new direct grant after toolbar trash and checks the new title and available actions. auth.test.mjs Grain management checks cancellation, denial and retry. |
