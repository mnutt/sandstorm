//! Mongo invariants formerly installed by Sandstorm's Meteor collections.
use super::{storage_error, Error, Repository};
use mongodb::{
    bson::{doc, Bson, Document},
    options::IndexOptions,
    IndexModel,
};

#[cfg(test)]
mod list_indexes_tests;

fn index(keys: Document) -> IndexModel {
    IndexModel::builder().keys(keys).build()
}
fn sparse(field: &str, unique: bool) -> IndexModel {
    IndexModel::builder()
        .keys(doc! {(field):1})
        .options(
            IndexOptions::builder()
                .sparse(true)
                .unique(unique.then_some(true))
                .build(),
        )
        .build()
}

impl Repository {
    async fn standalone_indexes(&self) -> Result<(), Error> {
        // Use the same keys, options and generated names as existing installations.
        // A conflicting uniqueness constraint must stop startup before accepting sign-ins.
        let users = [
            "username",
            "emails.address",
            "services.resume.loginTokens.hashedToken",
            "services.resume.loginTokens.token",
            "services.email.email",
            "loginCredentials.id",
            "services.google.id",
            "services.github.id",
            "services.ldap.id",
            "services.oidc.id",
            "services.sandstorm.id",
        ]
        .into_iter()
        .map(|field| sparse(field, true))
        .chain(
            [
                "services.saml.id",
                "services.google.email",
                "services.github.emails.email",
                "services.oidc.email",
                "nonloginCredentials.id",
                "suspended.willDelete",
                "services.resume.haveLoginTokensToDelete",
                "services.resume.loginTokens.when",
                "services.password.reset.when",
                "services.password.enroll.when",
            ]
            .into_iter()
            .map(|field| sparse(field, false)),
        )
        .collect();
        for (collection, models) in [
            ("users", users),
            (
                "meteor_accounts_loginServiceConfiguration",
                vec![IndexModel::builder()
                    .keys(doc! {"service":1})
                    .options(IndexOptions::builder().unique(true).build())
                    .build()],
            ),
            (
                "grains",
                vec![
                    index(doc! {"userId":1}),
                    sparse("trashed", false),
                    sparse("cachedViewInfo.matchRequests.tags.id", false),
                ],
            ),
            ("contacts", vec![sparse("ownerId", false)]),
            (
                "apiTokens",
                [
                    "accountId",
                    "grainId",
                    "owner.user.accountId",
                    "frontendRef.emailVerifier.id",
                    "trashed",
                ]
                .map(|field| sparse(field, false))
                .into_iter()
                .chain([IndexModel::builder()
                    .keys(doc! {"created":-1,"_id":1})
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(doc! {"$or":[
                                {"frontendRef.ipInterface":{"$exists":true}},
                                {"frontendRef.ipNetwork":{"$exists":true}}
                            ]})
                            .build(),
                    )
                    .build()])
                .collect(),
            ),
            (
                "notifications",
                vec![
                    index(doc! {"userId":1,"timestamp":-1,"_id":1}),
                    IndexModel::builder()
                        .keys(doc! {"_id":1,"userId":1})
                        .options(
                            IndexOptions::builder()
                                .partial_filter_expression(doc! {"appUpdates":{"$exists":true}})
                                .build(),
                        )
                        .build(),
                ],
            ),
            (
                "userActions",
                vec![
                    index(doc! {"userId":1,"appId":1,"_id":1}),
                    index(doc! {"appId":1,"userId":1,"appVersion":1}),
                ],
            ),
            (
                "packages",
                vec![index(
                    doc! {"status":1,"isAutoUpdated":1,"_id":1,"rustShellUpdateNotified":1},
                )],
            ),
            (
                "rustShellMaintenance",
                vec![index(doc! {"nextRun":1,"_id":1})],
            ),
            ("apiHosts", vec![index(doc! {"hash2":1})]),
            (
                "activitySubscriptions",
                vec![
                    index(doc! {"accountId":1}),
                    index(doc! {"grainId":1,"threadPath":1}),
                ],
            ),
            (
                "incomingTransfers",
                vec![sparse("userId", false), sparse("downloading", false)],
            ),
            ("outgoingTransfers", vec![sparse("userId", false)]),
        ] {
            self.db
                .collection::<Document>(collection)
                .create_indexes(models)
                .await
                .map_err(storage_error("standalone.indexes"))?;
        }
        Ok(())
    }
}

pub(super) const PRIVATE_NETWORKS: &str = "10.0.0.0/8\n127.0.0.0/8\n169.254.0.0/16\n172.16.0.0/12\n192.168.0.0/16\n::1/128\nfc00::/7\nfe80::/10";
const DEFAULT_APPS: [&str; 5] = [
    "8aspz4sfjnp8u89000mh2v1xrdyx97ytn8hq71mdzv4p4d8n0n3h",
    "h37dm17aa89yrd8zuqpdn36p6zntumtv08fjpu8a8zrte7q1cn60",
    "a0n6hwm32zjsrzes8gnjg734dh6jwt7x83xdgytspe761pe2asw0",
    "m86q05rdvj14yvn78ghaxynqz7u2svw6rnttptxx49g1785cdv1h",
    "s3u2xgmqwznz2n3apf30sm3gw1d85y029enw5pymx734cnk5n78h",
];

fn default_apps() -> Document {
    doc! {"_id":"preinstalledApps","value":DEFAULT_APPS.map(|app|doc!{"appId":app,"status":"notReady","packageId":""}).to_vec()}
}

impl Repository {
    pub(crate) async fn initialize_schema(
        &self,
        testing: bool,
        dev_accounts: bool,
    ) -> Result<(), Error> {
        let revisions = self.db.collection::<Document>("migrations");
        let marker = self
            .find("migrations", doc! {"_id":"migrations_applied"})
            .await?;
        let version = match marker {
            None => None,
            Some(row) => Some(super::app_updates::number(row.get("value")).ok_or(
                Error::Invalid("Invalid Sandstorm database migration marker."),
            )?),
        };
        if version.is_some_and(|v| v < 42) {
            return Err(Error::Invalid("Upgrade this database to Sandstorm migration 42 before switching to standalone mode."));
        }
        if version.is_some_and(|v| v > 45) {
            return Err(Error::Invalid(
                "This database requires a newer version of the standalone shell.",
            ));
        }
        if version.is_none() {
            self.check_empty_database().await?;
        }
        self.standalone_indexes().await?;
        let Some(mut version) = version else {
            return self.initialize_empty_database(testing, dev_accounts).await;
        };
        if version == 42 {
            self.db.collection::<Document>("users").update_many(
                doc!{"dailySentMailCount":{"$exists":true},"dailySentMailDay":{"$exists":false}},
                vec![doc!{"$set":{"dailySentMailDay":{"$dateTrunc":{"date":"$$NOW","unit":"day"}}}}])
                .await.map_err(storage_error("schema.mail_quota"))?;
            revisions
                .update_one(
                    doc! {"_id":"migrations_applied","value":42},
                    doc! {"$set":{"value":43}},
                )
                .await
                .map_err(storage_error("schema.progress"))?;
            version = 43;
        }
        if version == 43 {
            self.withdraw_revoked_discovery().await?;
            revisions
                .update_one(
                    doc! {"_id":"migrations_applied","value":43},
                    doc! {"$set":{"value":44}},
                )
                .await
                .map_err(storage_error("schema.progress"))?;
            version = 44;
        }
        if version == 44 {
            self.withdraw_orphan_discovery().await?;
            revisions
                .update_one(
                    doc! {"_id":"migrations_applied","value":44},
                    doc! {"$set":{"value":45}},
                )
                .await
                .map_err(storage_error("schema.progress"))?;
        }
        if self
            .find(
                "migrations",
                doc! {"_id":"new_server_migrations_applied","value":false},
            )
            .await?
            .is_some()
        {
            if !testing && !dev_accounts {
                self.db
                    .collection::<Document>("settings")
                    .update_one(
                        doc! {"_id":"preinstalledApps"},
                        doc! {"$setOnInsert":default_apps()},
                    )
                    .upsert(true)
                    .await
                    .map_err(storage_error("schema.preinstalled"))?;
            }
            revisions
                .update_one(
                    doc! {"_id":"new_server_migrations_applied","value":false},
                    doc! {"$set":{"value":true}},
                )
                .await
                .map_err(storage_error("schema.progress"))?;
        }
        Ok(())
    }

    async fn withdraw_revoked_discovery(&self) -> Result<(), Error> {
        use futures::TryStreamExt;
        let tokens = self.db.collection::<Document>("apiTokens");
        let mut rows = tokens
            .find(doc! {"hasApiHost":true,"revoked":true})
            .projection(doc! {"_id":1})
            .await
            .map_err(storage_error("schema.revoked"))?;
        while let Some(row) = rows
            .try_next()
            .await
            .map_err(storage_error("schema.revoked"))?
        {
            let id = row.get_str("_id").map_err(|_| super::unavailable())?;
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("schema.transaction"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("schema.transaction"))?;
            let touched = tokens
                .update_one(
                    doc! {"_id":id,"hasApiHost":true,"revoked":true},
                    doc! {"$inc":{"rustShellRevision":1}},
                )
                .session(&mut tx)
                .await
                .map_err(storage_error("schema.revoked"))?;
            if touched.matched_count != 0 {
                self.db
                    .collection::<Document>("apiHosts")
                    .update_one(
                        doc! {"hash2":super::token_hash(id)},
                        doc! {"$set":{"revoked":true}},
                    )
                    .session(&mut tx)
                    .await
                    .map_err(storage_error("schema.discovery"))?;
            }
            super::writes::commit_once_more_if_unknown(&mut tx).await?;
        }
        Ok(())
    }

    async fn withdraw_orphan_discovery(&self) -> Result<(), Error> {
        use std::collections::HashMap;

        let hosts = self.db.collection::<Document>("apiHosts");
        let mut snapshot = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("schema.transaction"))?;
        let mut unmatched = HashMap::new();
        let mut rows = hosts
            .find(doc! {})
            .projection(doc! {"hash2":1})
            .session(&mut snapshot)
            .await
            .map_err(storage_error("schema.discovery"))?;
        while let Some(row) = rows.next(&mut snapshot).await {
            let row = row.map_err(storage_error("schema.discovery"))?;
            let id = row.get("_id").ok_or_else(super::unavailable)?;
            let hash2 = row.get("hash2").cloned().unwrap_or(Bson::Null);
            let selector = doc! {"_id":id.clone(),"hash2":{"$eq":hash2}};
            unmatched
                .entry(row.get_str("hash2").unwrap_or_default().to_owned())
                .or_insert_with(Vec::new)
                .push(selector);
        }
        if !unmatched.is_empty() {
            let mut tokens = self
                .db
                .collection::<Document>("apiTokens")
                .find(doc! {"hasApiHost":true})
                .projection(doc! {"_id":1})
                .session(&mut snapshot)
                .await
                .map_err(storage_error("schema.discovery"))?;
            while let Some(token) = tokens.next(&mut snapshot).await {
                let token = token.map_err(storage_error("schema.discovery"))?;
                if let Ok(id) = token.get_str("_id") {
                    unmatched.remove(&super::token_hash(id));
                }
            }
            // Issuers cannot attach a token to an existing host in place.
            drop(snapshot);
            let selectors: Vec<_> = unmatched.into_values().flatten().collect();
            for batch in selectors.chunks(250) {
                hosts
                    .delete_many(doc! {"$or":batch.to_vec()})
                    .await
                    .map_err(storage_error("schema.discovery"))?;
            }
        }
        Ok(())
    }

    async fn check_empty_database(&self) -> Result<(), Error> {
        // Index creation may already have created empty collections. Existing account or
        // grain data without migration history must never be stamped as a fresh installation.
        for name in self
            .db
            .list_collection_names()
            .await
            .map_err(storage_error("schema.collections"))?
        {
            if name.starts_with("system.") {
                continue;
            }
            let query = if name == "rustShellMaintenance" {
                // A side-by-side worker may already have initialized storage accounting.
                doc! {"_id":{"$ne":super::grain_storage::STORAGE_GENERATION}}
            } else if name == "settings" {
                // Provisioning scripts may install TLS keys before first startup.
                doc! {"_id":{"$nin":["tlsKeys","acmeAccount","acmeChallenge","tlsStatus"]}}
            } else {
                doc! {}
            };
            if self
                .db
                .collection::<Document>(&name)
                .find_one(query)
                .projection(doc! {"_id":1})
                .await
                .map_err(storage_error("schema.empty"))?
                .is_some()
            {
                return Err(Error::Invalid(
                    "Existing Sandstorm data has no migration history.",
                ));
            }
        }
        Ok(())
    }

    async fn initialize_empty_database(
        &self,
        testing: bool,
        dev_accounts: bool,
    ) -> Result<(), Error> {
        let host = self.main_url.host_str().ok_or_else(super::unavailable)?;
        let smtp = initial_smtp(host, std::env::var("MAIL_URL").ok().as_deref());
        let mut defaults = vec![
            doc! {"_id":"serverTitle","value":host},
            doc! {"_id":"appMarketUrl","value":"https://apps.sandstorm.io"},
            doc! {"_id":"appIndexUrl","value":"https://app-index.sandstorm.io"},
            doc! {"_id":"appUpdatesEnabled","value":true},
            doc! {"_id":"smtpConfig","value":smtp},
            doc! {"_id":"organizationMembership","value":{"google":{"enabled":false,"domain":""},"email":{"enabled":false,"domain":""},"ldap":{"enabled":false},"saml":{"enabled":false}}},
            doc! {"_id":"ipBlacklist","value":if testing {"192.168.0.0/16"} else {PRIVATE_NETWORKS}},
        ];
        if !dev_accounts && !testing {
            defaults.push(default_apps());
        }
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("schema.transaction"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("schema.transaction"))?;
        let settings = self.db.collection::<Document>("settings");
        for default in defaults {
            settings
                .update_one(
                    doc! {"_id":default.get_str("_id").map_err(|_|super::unavailable())?},
                    doc! {"$setOnInsert":&default},
                )
                .upsert(true)
                .session(&mut tx)
                .await
                .map_err(storage_error("schema.defaults"))?;
        }
        self.db
            .collection::<Document>("migrations")
            .insert_many([
                doc! {"_id":"migrations_applied","value":45},
                doc! {"_id":"new_server_migrations_applied","value":true},
            ])
            .session(&mut tx)
            .await
            .map_err(storage_error("schema.progress"))?;
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }
}

fn initial_smtp(host: &str, mail_url: Option<&str>) -> Document {
    let mut smtp = doc! {"hostname":"","port":25,"returnAddress":format!("no-reply@{host}")};
    if let Some(url) = mail_url {
        match crate::mail::configuration(Default::default(), Some(url)) {
            Ok(config) => {
                smtp.insert("hostname", config.hostname);
                smtp.insert("port", i32::from(config.port));
                if let Some(secure) = config.secure {
                    smtp.insert("secure", secure);
                }
                if !config.username.is_empty() || !config.password.is_empty() {
                    smtp.insert("auth", doc! {"user":config.username,"pass":config.password});
                }
            }
            Err(_) => eprintln!(
                "Ignoring invalid initial MAIL_URL. Configure outgoing mail in server setup."
            ),
        }
    }
    smtp
}

#[cfg(test)]
mod bootstrap_tests;
