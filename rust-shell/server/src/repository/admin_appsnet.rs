//! Legacy preinstalledApps selections, installer jobs, and network Powerbox roots.
use super::{
    account_settings::credential_ids,
    app_updates::number,
    error::storage_error,
    installations::{http_url, validate_package_id},
    new_sturdy_ref,
    presentation::{at, date, string, truth},
    token_hash, Error, NetworkChoice, Repository,
};
use crate::{
    admin_appsnet::{App, Change, Grant},
    shell_capnp::admin_resources::Kind,
};
use mongodb::{
    bson::{doc, oid::ObjectId, Bson, DateTime, Document},
    ClientSession,
};
use std::collections::{BTreeMap, HashMap, HashSet};

fn suite(id: &str) -> &'static str {
    match id {
        "8aspz4sfjnp8u89000mh2v1xrdyx97ytn8hq71mdzv4p4d8n0n3h"
        | "h37dm17aa89yrd8zuqpdn36p6zntumtv08fjpu8a8zrte7q1cn60"
        | "a0n6hwm32zjsrzes8gnjg734dh6jwt7x83xdgytspe761pe2asw0"
        | "m86q05rdvj14yvn78ghaxynqz7u2svw6rnttptxx49g1785cdv1h" => "Productivity suite",
        "s3u2xgmqwznz2n3apf30sm3gw1d85y029enw5pymx734cnk5n78h" => "System suite",
        _ => "",
    }
}

fn selections(setting: Option<Document>) -> Result<BTreeMap<String, Document>, Error> {
    let mut rows = BTreeMap::new();
    if let Some(setting) = setting {
        for item in setting.get_array("value").map_err(|_| Error::Unavailable)? {
            let row = item.as_document().ok_or(Error::Unavailable)?;
            let id = row.get_str("appId").map_err(|_| Error::Unavailable)?;
            rows.insert(id.to_owned(), row.clone());
        }
    }
    Ok(rows)
}

fn grant_document(kind: Kind, secret: &str, admin: &str) -> Document {
    let choice = match kind {
        Kind::Inbound => NetworkChoice::Interface,
        Kind::Tls => NetworkChoice::Tls,
        Kind::Outbound => NetworkChoice::Plain,
    };
    doc! {"_id":token_hash(secret),"frontendRef":choice.reference(),"requirements":[{"userIsAdmin":admin}],"owner":{"webkey":Bson::Null},"created":DateTime::now()}
}

fn network_selector() -> Document {
    doc! {"$or":[
        {"frontendRef.ipInterface":{"$exists":true}},
        {"frontendRef.ipNetwork":{"$exists":true},"owner.clientPowerboxRequest":{"$exists":false},
         "$or":[{"frontendRef.ipNetwork.encryption":{"$exists":false}},{"frontendRef.ipNetwork.encryption.none":{"$exists":true}},{"frontendRef.ipNetwork.encryption.tls":{"$exists":true}}]}
    ]}
}

fn introducer(row: &Document) -> String {
    row.get_array("requirements")
        .into_iter()
        .flatten()
        .filter_map(Bson::as_document)
        .find_map(|r| {
            ["permissionsHeld.accountId", "userIsAdmin"]
                .iter()
                .find_map(|path| at(r, path).and_then(Bson::as_str).filter(|s| !s.is_empty()))
        })
        .unwrap_or_default()
        .into()
}

fn intrinsic_name(row: &Document) -> Option<String> {
    for (service, field) in [
        ("github", "username"),
        ("google", "name"),
        ("email", "email"),
        ("oidc", "id"),
        ("dev", "name"),
        ("ldap", "username"),
        ("saml", "nameID"),
        ("saml", "id"),
    ] {
        let value = string(row, &format!("services.{service}.{field}"));
        if !value.is_empty() {
            return Some(format!("{service}: {value}"));
        }
    }
    if at(row, "services.demo").is_some() {
        return Some(format!(
            "demo on {}",
            date(row.get("createdAt"))
                .get(..10)
                .unwrap_or("unknown date")
        ));
    }
    None
}

fn account_label(
    row: Option<&Document>,
    id: &str,
    credentials: &HashMap<String, Document>,
) -> String {
    let Some(row) = row else { return id.to_owned() };
    let name = string(row, "profile.name");
    let handle = string(row, "profile.handle");
    let label = if handle.is_empty() {
        if name.is_empty() {
            id.to_owned()
        } else {
            name
        }
    } else {
        format!("{name} @{handle}")
    };
    let badges: Vec<_> = credential_ids(row, "loginCredentials")
        .iter()
        .filter_map(|id| credentials.get(id).and_then(intrinsic_name))
        .collect();
    if badges.is_empty() {
        label
    } else {
        format!("{label} ({})", badges.join(", "))
    }
}

impl Repository {
    async fn resource_rows(
        &self,
        collection: &str,
        ids: Vec<String>,
        projection: Document,
    ) -> Result<HashMap<String, Document>, Error> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(self
            .aggregate(
                collection,
                vec![
                    doc! {"$match":{"_id":{"$in":ids}}},
                    doc! {"$project":projection},
                ],
            )
            .await?
            .into_iter()
            .map(|d| (string(&d, "_id"), d))
            .collect())
    }

    pub(crate) async fn resource_apps(&self, token: &str) -> Result<Vec<App>, Error> {
        self.admin_id(token).await?;
        let mut selected = selections(
            self.find("settings", doc! {"_id":"preinstalledApps"})
                .await?,
        )?;
        let packages = self
            .resource_rows(
                "packages",
                selected.values().map(|r| string(r, "packageId")).collect(),
                doc! {"status":1,"progress":1},
            )
            .await?;
        let mut catalog = self
            .aggregate(
                "appIndex",
                vec![doc! {"$project":{"name":1,"packageId":1,"shortDescription":1}}],
            )
            .await?;
        let indexed: HashSet<_> = catalog.iter().map(|r| string(r, "_id")).collect();
        // Preserve and allow removal of selections from a former index.
        catalog.extend(
            selected
                .keys()
                .filter(|id| !indexed.contains(*id))
                .map(|id| doc! {"_id":id,"name":id}),
        );
        let mut apps = Vec::new();
        for row in catalog {
            let id = string(&row, "_id");
            let saved = selected.remove(&id);
            let selected_package = saved.as_ref().map(|s| string(s, "packageId"));
            let pkg = selected_package.as_ref().and_then(|id| packages.get(id));
            apps.push(App {
                suite: suite(&id),
                id,
                name: string(&row, "name"),
                description: string(&row, "shortDescription"),
                package: string(&row, "packageId"),
                selected: selected_package,
                status: pkg
                    .map(|r| string(r, "status"))
                    .or_else(|| saved.map(|r| string(&r, "status")))
                    .unwrap_or_default(),
                progress: pkg
                    .and_then(|r| r.get("progress"))
                    .and_then(|n| n.as_f64().or_else(|| number(Some(n)).map(|n| n as f64)))
                    .unwrap_or_default(),
            });
        }
        apps.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        self.admin_id(token).await?;
        Ok(apps)
    }

    async fn prepare_resource_package(
        &self,
        tx: &mut ClientSession,
        change: &Change,
        base: &str,
    ) -> Result<&'static str, Error> {
        validate_package_id(&change.package)?;
        let entry = self
            .db
            .collection::<Document>("appIndex")
            .find_one(doc! {"_id":&change.id,"packageId":&change.package})
            .session(&mut *tx)
            .await
            .map_err(storage_error("preinstall.index"))?
            .ok_or(Error::Invalid("The app catalog changed. Reload the list."))?;
        let packages = self.db.collection::<Document>("packages");
        let filter = doc! {"_id":&change.package};
        let pkg = packages
            .find_one(filter.clone())
            .session(&mut *tx)
            .await
            .map_err(storage_error("preinstall.package"))?;
        let state = pkg
            .as_ref()
            .map(|p| string(p, "status"))
            .unwrap_or_default();
        let mut fields = doc! {"rustShellExpectedAppId":&change.id};
        if let Some(version) = number(entry.get("versionNumber")) {
            fields.insert("rustShellExpectedVersion", version);
        }
        let status = match state.as_str() {
            "ready" => {
                if !pkg
                    .as_ref()
                    .is_some_and(|p| string(p, "appId") == change.id)
                {
                    return Err(Error::Invalid(
                        "The installed package belongs to another app.",
                    ));
                }
                "ready"
            }
            "download" | "verify" | "unpack" | "analyze" => "downloading",
            "" | "failed" if base.is_empty() => return Ok("notReady"),
            "" | "failed" => {
                let url = http_url(&format!(
                    "{}/packages/{}",
                    base.trim_end_matches('/'),
                    change.package
                ))?;
                fields.extend(doc!{"url":url,"status":"download","progress":0,"error":Bson::Null,"rustShellInstaller":ObjectId::new().to_hex(),"isAutoUpdated":false});
                "downloading"
            }
            _ => {
                return Err(Error::Invalid(
                    "The package is unavailable. Try again after cleanup.",
                ))
            }
        };
        packages.update_one(filter,doc!{"$set":fields,"$inc":{"rustShellInstallRevision":1},"$unset":{"shouldCleanup":""}})
            .upsert(true).session(&mut *tx).await.map_err(storage_error("preinstall.queue"))?;
        Ok(status)
    }

    pub(crate) async fn change_resource_apps(
        &self,
        token: &str,
        changes: &[Change],
    ) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let tx = write.parts().0;
        let outcome = async {
            let settings = self.db.collection::<Document>("settings");
            let filter = doc! {"_id":"preinstalledApps"};
            let mut selected = selections(
                settings
                    .find_one(filter.clone())
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("preinstall.read"))?,
            )?;
            let base = settings
                .find_one(doc! {"_id":"appIndexUrl"})
                .session(&mut *tx)
                .await
                .map_err(storage_error("preinstall.source"))?
                .map(|r| string(&r, "value"))
                .unwrap_or_default();
            let mut seen = HashSet::new();
            for change in changes {
                if !seen.insert(&change.id)
                    || selected.get(&change.id).map(|s| string(s, "packageId")) != change.expected
                {
                    return Err(Error::Invalid("The selection changed. Reload the list."));
                }
                if change.select {
                    let status = self.prepare_resource_package(tx, change, &base).await?;
                    selected.insert(
                        change.id.clone(),
                        doc! {"appId":&change.id,"packageId":&change.package,"status":status},
                    );
                } else {
                    selected.remove(&change.id);
                }
            }
            settings
                .update_one(
                    filter,
                    doc! {"$set":{"value":selected.into_values().collect::<Vec<_>>()}},
                )
                .upsert(true)
                .session(&mut *tx)
                .await
                .map_err(storage_error("preinstall.save"))?;
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }

    pub(crate) async fn resource_grants_page(
        &self,
        token: &str,
        after: &str,
    ) -> Result<(Vec<Grant>, String), Error> {
        self.admin_id(token).await?;
        let mut selector = network_selector();
        if !after.is_empty() {
            let (timestamp, id) = after
                .split_once(':')
                .ok_or(Error::Invalid("Invalid grant cursor."))?;
            let date = if timestamp.is_empty() {
                Bson::Null
            } else {
                let ms = timestamp
                    .parse()
                    .map_err(|_| Error::Invalid("Invalid grant cursor."))?;
                Bson::DateTime(DateTime::from_millis(ms))
            };
            let mut later = vec![doc! {"created":&date,"_id":{"$gt":id}}];
            if date != Bson::Null {
                later.push(doc! {"created":{"$lt":date}});
                later.push(doc! {"created":Bson::Null});
            }
            selector = doc! {"$and":[selector,{"$or":later}]};
        }
        const PAGE_SIZE: usize = 100;
        let mut tokens = self.aggregate("apiTokens",vec![doc!{"$match":selector},doc!{"$sort":{"created":-1,"_id":1}},doc!{"$limit":(PAGE_SIZE + 1) as i64},
            doc!{"$project":{"frontendRef.ipInterface":1,"frontendRef.ipNetwork":1,"requirements":1,"owner.grain.grainId":1,"owner.webkey":1,"created":1,"revoked":1}}]).await?;
        let mut next = String::new();
        if tokens.len() > PAGE_SIZE {
            tokens.truncate(PAGE_SIZE);
            let last = &tokens[PAGE_SIZE - 1];
            let timestamp = last
                .get_datetime("created")
                .ok()
                .map(|t| t.timestamp_millis().to_string())
                .unwrap_or_default();
            next = format!("{timestamp}:{}", string(last, "_id"));
        }
        let grains = self
            .resource_rows(
                "grains",
                tokens
                    .iter()
                    .map(|r| string(r, "owner.grain.grainId"))
                    .collect(),
                doc! {"title":1,"userId":1,"packageId":1},
            )
            .await?;
        let accounts = self
            .resource_rows(
                "users",
                tokens
                    .iter()
                    .map(introducer)
                    .chain(grains.values().map(|r| string(r, "userId")))
                    .collect(),
                doc! {"profile.name":1,"profile.handle":1,"profile.picture":1,"profile.identicon":1,"loginCredentials.id":1},
            )
            .await?;
        let credentials = self.resource_rows("users", accounts.values().flat_map(|a|credential_ids(a,"loginCredentials")).collect(),
            doc!{"services.github.username":1,"services.google.name":1,"services.email.email":1,"services.oidc.id":1,"services.dev.name":1,
                 "services.ldap.username":1,"services.saml.nameID":1,"services.saml.id":1,"services.demo":1,"createdAt":1}).await?;
        let packages = self
            .resource_rows(
                "packages",
                grains.values().map(|r| string(r, "packageId")).collect(),
                doc! {"appId":1,"manifest.appTitle":1,"manifest.metadata.icons":1},
            )
            .await?;
        let mut grants = Vec::new();
        for row in tokens {
            let grantor = introducer(&row);
            let grain_id = string(&row, "owner.grain.grainId");
            let grain = grains.get(&grain_id);
            if !grain_id.is_empty() && grain.is_none() {
                continue;
            }
            let owner = grain.map(|g| string(g, "userId")).unwrap_or_default();
            let pkg = grain.and_then(|g| packages.get(&string(g, "packageId")));
            grants.push(Grant {
                id: string(&row, "_id"),
                created: date(row.get("created")),
                revoked: truth(row.get("revoked")),
                kind: if at(&row, "frontendRef.ipInterface").is_some() {
                    Kind::Inbound
                } else if at(&row, "frontendRef.ipNetwork.encryption.tls").is_some() {
                    Kind::Tls
                } else {
                    Kind::Outbound
                },
                introducer: account_label(accounts.get(&grantor), &grantor, &credentials),
                introducer_id: grantor.clone(),
                recipient: grain.map(|g| string(g, "title")).unwrap_or_else(|| {
                    if !row.contains_key("owner") || at(&row, "owner.webkey").is_some() {
                        "Anyone with the link"
                    } else {
                        "Unknown recipient"
                    }
                    .into()
                }),
                grain_id,
                owner: if owner == grantor {
                    String::new()
                } else {
                    account_label(accounts.get(&owner), &owner, &credentials)
                },
                app_id: pkg.map(|p| string(p, "appId")).unwrap_or_default(),
                app_title: pkg
                    .map(|p| string(p, "manifest.appTitle.defaultText"))
                    .unwrap_or_default(),
                icon: self.package_icon(pkg, false),
                introducer_picture: accounts
                    .get(&grantor)
                    .map(|row| self.canonical_picture(row, 32))
                    .unwrap_or_default(),
                owner_picture: accounts
                    .get(&owner)
                    .map(|row| self.canonical_picture(row, 32))
                    .unwrap_or_default(),
            });
        }
        self.admin_id(token).await?;
        Ok((grants, next))
    }

    pub(crate) async fn create_network_grant(
        &self,
        token: &str,
        kind: Kind,
    ) -> Result<String, Error> {
        let mut write = self.begin_admin_write(token).await?;
        let (tx, admin) = write.parts();
        let secret = new_sturdy_ref()?;
        let row = grant_document(kind, &secret, &admin.account_id);
        self.db
            .collection::<Document>("apiTokens")
            .insert_one(row)
            .session(tx)
            .await
            .map_err(storage_error("network.grant"))?;
        write
            .finish(Ok(format!(
                "{}://{}/#{}",
                self.main_url.scheme(),
                self.wildcard.replace('*', "api"),
                secret
            )))
            .await
    }

    pub(crate) async fn revoke_network_grant(&self, token: &str, id: &str) -> Result<(), Error> {
        let mut write = self.begin_admin_write(token).await?;
        let mut filter = network_selector();
        filter.insert("_id", id);
        let tx = write.parts().0;
        let outcome = async {
            let token = self
                .db
                .collection::<Document>("apiTokens")
                .find_one_and_update(filter, doc! {"$set":{"revoked":true}})
                .projection(doc! {"hasApiHost":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("network.revoke"))?
                .ok_or(Error::Invalid("Network capability no longer exists."))?;
            if truth(token.get("hasApiHost")) {
                self.db
                    .collection::<Document>("apiHosts")
                    .update_one(
                        doc! {"hash2":token_hash(id)},
                        doc! {"$set":{"revoked":true}},
                    )
                    .session(tx)
                    .await
                    .map_err(storage_error("network.revoke_host"))?;
            }
            Ok(())
        }
        .await;
        write.finish(outcome).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn issued_webkeys_retain_admin_authority_for_every_network_mode() {
        for (kind, choice) in [
            (Kind::Inbound, NetworkChoice::Interface),
            (Kind::Outbound, NetworkChoice::Plain),
            (Kind::Tls, NetworkChoice::Tls),
        ] {
            let secret = new_sturdy_ref().unwrap();
            let row = grant_document(kind, &secret, "admin-account");
            assert_eq!(
                row.get_document("frontendRef").unwrap(),
                &choice.reference()
            );
            assert_eq!(
                row.get_document("owner").unwrap(),
                &doc! {"webkey":Bson::Null}
            );
            assert_eq!(
                row.get_array("requirements").unwrap(),
                &[Bson::Document(doc! {"userIsAdmin":"admin-account"})]
            );
            assert_eq!(row.get_str("_id").unwrap(), token_hash(&secret));
            assert!(!row.to_string().contains(&secret));
        }
    }

    #[test]
    fn account_search_uses_only_public_login_credential_names() {
        let account = doc! {"profile":{"name":"Admin","handle":"alice"},"loginCredentials":[{"id":"public"}],"nonloginCredentials":[{"id":"private"}]};
        let credentials = HashMap::from([
            (
                "public".into(),
                doc! {"services":{"google":{"name":"Display Name","email":"private@example.test"}}},
            ),
            (
                "private".into(),
                doc! {"services":{"github":{"username":"private-name"}}},
            ),
        ]);
        assert_eq!(
            account_label(Some(&account), "account", &credentials),
            "Admin @alice (google: Display Name)"
        );
    }

    #[test]
    fn legacy_requirements_attribute_the_first_named_account() {
        let row = doc! {"requirements":[{"permissionsHeld":{"grainId":"grain"}},{"permissionsHeld":{"accountId":"first"}},{"userIsAdmin":"second"}]};
        assert_eq!(introducer(&row), "first");
        assert_eq!(
            introducer(&doc! {"requirements":[{"userIsAdmin":"admin"}]}),
            "admin"
        );
        assert_eq!(introducer(&doc! {}), "");
    }

    #[test]
    fn retains_unindexed_and_pending_selection_records() {
        let old = doc! {"appId":"legacy","packageId":"old","status":"ready","extra":true};
        let rows = selections(Some(
            doc! {"value":[old.clone(),{"appId":"pending","packageId":"","status":"notReady"}]},
        ))
        .unwrap();
        assert_eq!(rows["legacy"], old);
        assert_eq!(string(&rows["pending"], "packageId"), "");
        assert!(selections(Some(doc! {"value":"invalid"})).is_err());
    }
}
