use super::presentation::*;
use super::*;
use crate::read_model::{AppAction, Grain, GrainSort, Ownership};
use mongodb::bson::Bson;
use std::collections::HashMap;

// Installed action IDs are opaque database IDs. Development keys also identify
// the exact manifest revision from which the user chose an action.
pub(super) fn dev_action_key(mount: &Document, index: i64) -> String {
    let id = string(mount, "_id");
    let timestamp = millis(mount.get("timestamp")).unwrap_or_default();
    let revision = millis(mount.get("rustViewRevision")).unwrap_or_default();
    let incarnation = mount
        .get_object_id("rustMountId")
        .ok()
        .map(|id| id.to_hex())
        .unwrap_or_default();
    format!("dev:{id}:{index}:{timestamp}:{revision}:{incarnation}")
}

#[cfg(test)]
mod tests;

impl Repository {
    pub(super) async fn grains(
        &self,
        account: &str,
        page: u32,
        query: Option<&GrainQuery>,
    ) -> Result<(Vec<Grain>, bool), Error> {
        let trash = query.is_some_and(|q| q.trash);
        let shared = vec![
            doc! {"$match":{"owner.user.accountId":account,"grainId":{"$type":"string"},"owner.user.denormalizedGrainMetadata":{"$exists":true},"revoked":{"$ne":true},"trashed":{"$exists":trash},"suspended":{"$exists":false}}},
            doc! {"$sort":{"created":1,"_id":1}},
            doc! {"$group":{"_id":"$grainId","owner":{"$first":"$owner.user"},"seen":{"$min":{"$eq":[{"$ifNull":["$owner.user.seenAllActivity",false]},true]}},"lastUsed":{"$max":{"$ifNull":["$lastUsed","$created"]}}}},
            doc! {"$lookup":{"from":"grains","localField":"_id","foreignField":"_id","as":"grain"}},
            doc! {"$match":{"grain.userId":{"$ne":account}}},
            doc! {"$project":{"owner":1,"seen":1,"lastUsed":1,"owned":{"$literal":false},"appId":"$owner.denormalizedGrainMetadata.appId",
            "title":{"$cond":[{"$and":[{"$ifNull":["$owner.upstreamTitle",false]},{"$not":["$owner.renamed"]}]},"$owner.upstreamTitle","$owner.title"]},
            "appTitle":"$owner.denormalizedGrainMetadata.appTitle.defaultText"}},
        ];
        let mut pipeline = vec![
            doc! {"$match":{"userId":account,"trashed":{"$exists":trash},"suspended":{"$exists":false}}},
            doc! {"$project":{"title":1,"packageId":1,"appId":1,"size":{"$ifNull":["$size","$transferSize"]},"seen":"$ownerSeenAllActivity","lastUsed":{"$ifNull":["$lastUsed","$created"]},"owned":{"$literal":true}}},
            doc! {"$lookup":{"from":"devpackages","localField":"appId","foreignField":"appId",
            "pipeline":[{"$sort":{"_id":1}},{"$limit":1},{"$project":grain_package_projection()}],"as":"dev"}},
            doc! {"$lookup":{"from":"packages","localField":"packageId","foreignField":"_id",
            "pipeline":[{"$project":grain_package_projection()}],"as":"package"}},
            doc! {"$set":{"package":{"$cond":[{"$gt":[{"$size":"$dev"},0]},"$dev","$package"]}}},
            doc! {"$unset":"dev"},
            doc! {"$set":{"appTitle":{"$arrayElemAt":["$package.manifest.appTitle.defaultText",0]}}},
            doc! {"$unionWith":{"coll":"apiTokens","pipeline":shared}},
        ];
        let mut matching = doc! {};
        if let Some(query) = query {
            match query.ownership {
                Ownership::Owned => {
                    matching.insert("owned", true);
                }
                Ownership::Shared => {
                    matching.insert("owned", false);
                }
                Ownership::All => {}
            }
            if !query.app_id.is_empty() {
                matching.insert("appId", &query.app_id);
            }
            let search = query.search.trim();
            if !search.is_empty() {
                let escaped = regex_literal(search);
                matching.insert(
                    "$or",
                    vec![
                        doc! {"title":{"$regex":&escaped,"$options":"i"}},
                        doc! {"appTitle":{"$regex":&escaped,"$options":"i"}},
                    ],
                );
            }
        }
        pipeline.push(doc! {"$match":matching});
        pipeline.push(
            if query.is_some_and(|q| matches!(q.sort, GrainSort::Title)) {
                doc! {"$sort":{"title":1,"_id":1}}
            } else {
                doc! {"$sort":{"lastUsed":-1,"_id":1}}
            },
        );
        pipeline.push(doc! {"$skip":i64::from(page)*100});
        pipeline.push(doc! {"$limit":101});
        let rows = self.aggregate("grains", pipeline).await?;
        let grains = rows
            .iter()
            .take(100)
            .map(|row| {
                let owned = truth(at(row, "owned"));
                let package = at(row, "package")
                    .and_then(Bson::as_array)
                    .and_then(|a| a.first())
                    .and_then(Bson::as_document);
                let metadata =
                    at(row, "owner.denormalizedGrainMetadata").and_then(Bson::as_document);
                let key = string(row, "_id");
                let title = clipped(&string(row, "title"), 160, "Untitled grain");
                let owner_title = if owned {
                    title.clone()
                } else {
                    let upstream = string(row, "owner.upstreamTitle");
                    if upstream.is_empty() {
                        string(row, "owner.title")
                    } else {
                        upstream
                    }
                };
                let icon = if owned {
                    self.package_icon(package, false)
                } else {
                    metadata
                        .map(|m| {
                            self.icon(
                                &string(m, "appId"),
                                at(m, "icon").and_then(Bson::as_document),
                                false,
                            )
                        })
                        .unwrap_or_default()
                };
                Grain {
                    key: key.clone(),
                    title,
                    owner_title: clipped(&owner_title, 160, "Untitled grain"),
                    owned,
                    size: super::app_updates::number(row.get("size"))
                        .and_then(|n| u64::try_from(n).ok()),
                    unread: !truth(at(row, "seen")),
                    app_id: string(row, "appId"),
                    app_title: clipped(&string(row, "appTitle"), 160, ""),
                    last_used: date(at(row, "lastUsed")),
                    icon_src: icon,
                    href: self
                        .main_url
                        .join(&format!("/grain/{}", encode(&key)))
                        .expect("encoded grain path")
                        .to_string(),
                }
            })
            .collect();
        Ok((grains, rows.len() > 100))
    }

    pub(super) async fn apps(
        &self,
        account: &str,
        page: Option<u32>,
        app_id: &str,
    ) -> Result<AppList, Error> {
        let ids = [app_id];
        let mut pipeline = app_actions_pipeline(account, (!app_id.is_empty()).then_some(&ids[..]));
        if let Some(page) = page {
            pipeline.extend([doc! {"$skip":i64::from(page)*100}, doc! {"$limit":101}]);
        }
        let rows = self.aggregate("userActions", pipeline).await?;
        let limited = page.is_some() && rows.len() > 100;
        let actions = &rows[..if page.is_some() {
            rows.len().min(100)
        } else {
            rows.len()
        }];
        let ids: Vec<_> = actions.iter().map(|row| string(row, "appId")).collect();
        let usage = self.app_usage(account, Some(&ids)).await?;
        Ok(AppList {
            actions: self.app_tiles(actions, &usage).await?,
            limited,
        })
    }

    pub(crate) async fn app_catalog(
        &self,
        token: &str,
        page: u32,
        search: &str,
    ) -> Result<crate::read_model::AppCatalog, Error> {
        let account = self.authorize(token).await?.account_id;
        let mut pipeline = app_actions_pipeline(&account, None);
        pipeline.push(doc! {"$group":{"_id":app_key(),"title":{"$first":"$appTitle.defaultText"},"development":{"$first":"$development"}}});
        let summaries = self.aggregate("userActions", pipeline).await?;
        let ids: Vec<_> = summaries.iter().map(|row| string(row, "_id")).collect();
        let usage = self.app_usage(&account, None).await?;
        let ranked = crate::read_model::CatalogSelection::new(
            summaries
                .iter()
                .zip(ids)
                .map(|(row, id)| {
                    let count = usage.get(&id).map_or(0, |u| u.0);
                    crate::read_model::AppSummary {
                        id,
                        title: clipped(&string(row, "title"), 160, "Installed app"),
                        grain_count: count,
                        development: row.get_bool("development").unwrap_or(false),
                    }
                })
                .collect(),
            page,
            search,
        );
        let ids: Vec<_> = ranked
            .page
            .iter()
            .chain(&ranked.most_used)
            .map(String::as_str)
            .collect();
        let mut pipeline = app_actions_pipeline(&account, Some(&ids));
        pipeline.extend([
            doc! {"$group":{"_id":app_key(),"tile":{"$first":"$$ROOT"}}},
            doc! {"$replaceWith":"$tile"},
        ]);
        let rows = self.aggregate("userActions", pipeline).await?;
        let tiles = self
            .app_tiles(&rows, &usage)
            .await?
            .into_iter()
            .map(|tile| (tile.app_id.clone(), tile))
            .collect();
        self.authorize(token).await?;
        Ok(ranked.populate(tiles))
    }

    async fn app_tiles(
        &self,
        actions: &[Document],
        usage: &HashMap<String, (u32, String)>,
    ) -> Result<Vec<AppAction>, Error> {
        let package_ids: Vec<_> = actions
            .iter()
            .map(|a| string(a, "packageId"))
            .filter(|s| !s.is_empty())
            .collect();
        let packages = self
            .aggregate(
                "packages",
                vec![doc! {"$match":{"_id":{"$in":package_ids}}}, doc!{"$project":{"appId":1,"manifest.metadata.icons.appGrid":1,"manifest.appMarketingVersion.defaultText":1,"manifest.metadata.shortDescription.defaultText":1}}],
            )
            .await?;
        let packages: HashMap<_, _> = packages
            .into_iter()
            .map(|p| (string(&p, "_id"), p))
            .collect();
        let values = actions
            .iter()
            .map(|row| {
                let app = string(row, "appId");
                let key = string(row, "_id");
                let development = row.get_bool("development").unwrap_or(false);
                let (key, package) = if development {
                    let key = row
                        .get_i64("actionIndex")
                        .ok()
                        .map(|index| dev_action_key(row, index))
                        .unwrap_or_default();
                    (key, Some(row))
                } else {
                    (key, packages.get(&string(row, "packageId")))
                };
                AppAction {
                    development,
                    app_id: if app.is_empty() {
                        key.clone()
                    } else {
                        app.clone()
                    },
                    key,
                    title: clipped(&string(row, "title.defaultText"), 160, "New grain"),
                    noun_phrase: clipped(&string(row, "nounPhrase.defaultText"), 160, ""),
                    app_title: clipped(&string(row, "appTitle.defaultText"), 160, ""),
                    icon_src: self.package_icon(package, true),
                    version: package
                        .map(|p| {
                            clipped(
                                &string(p, "manifest.appMarketingVersion.defaultText"),
                                256,
                                "",
                            )
                        })
                        .unwrap_or_default(),
                    short_description: package
                        .map(|p| {
                            clipped(
                                &string(p, "manifest.metadata.shortDescription.defaultText"),
                                160,
                                "",
                            )
                        })
                        .unwrap_or_default(),
                    grain_count: usage.get(&app).map_or(0, |u| u.0),
                    last_used: usage.get(&app).map(|u| u.1.clone()).unwrap_or_default(),
                }
            })
            .collect();
        Ok(values)
    }

    async fn app_usage(
        &self,
        account: &str,
        app_ids: Option<&[String]>,
    ) -> Result<HashMap<String, (u32, String)>, Error> {
        let mut owned =
            doc! {"userId":account,"trashed":{"$exists":false},"suspended":{"$exists":false}};
        let mut shared = doc! {"owner.user.accountId":account,"revoked":{"$ne":true},
        "trashed":{"$exists":false},"suspended":{"$exists":false},
        "owner.user.denormalizedGrainMetadata.appId":{"$type":"string"}};
        if let Some(ids) = app_ids {
            let filter = doc! {"$in":ids.to_vec()};
            owned.insert("appId", filter.clone());
            shared.insert("owner.user.denormalizedGrainMetadata.appId", filter);
        }
        let mut usage = self.aggregate("grains",vec![
            doc! {"$match":owned},
            doc! {"$group":{"_id":"$appId","lastUsed":{"$max":"$lastUsed"},"grainCount":{"$sum":1}}},
        ]).await?;
        usage.extend(self.aggregate("apiTokens",vec![
            doc! {"$match":shared},
            doc! {"$lookup":{"from":"grains","localField":"grainId","foreignField":"_id","as":"grain",
                "pipeline":[{"$project":{"appId":1,"userId":1,"trashed":1,"suspended":1}}]}},
            doc! {"$unwind":"$grain"},
            doc! {"$match":{"grain.userId":{"$ne":account},"grain.trashed":{"$exists":false},"grain.suspended":{"$exists":false}}},
            doc! {"$group":{"_id":"$grainId","appId":{"$first":"$grain.appId"},"lastUsed":{"$max":"$lastUsed"}}},
            doc! {"$group":{"_id":"$appId","lastUsed":{"$max":"$lastUsed"},"grainCount":{"$sum":1}}},
        ]).await?);
        let mut apps: HashMap<String, (u32, String)> = HashMap::new();
        for row in usage {
            let (count, last) = apps.entry(string(&row, "_id")).or_default();
            *count = count.saturating_add(
                millis(at(&row, "grainCount"))
                    .unwrap_or(0)
                    .try_into()
                    .unwrap_or(u32::MAX),
            );
            let used = date(at(&row, "lastUsed"));
            if used > *last {
                *last = used;
            }
        }
        Ok(apps)
    }
}

fn app_key() -> Document {
    doc! {"$cond":[{"$eq":[{"$ifNull":["$appId",""]},""]},"$_id","$appId"]}
}

fn app_actions_pipeline(account: &str, app_ids: Option<&[&str]>) -> Vec<Document> {
    let mut query = doc! {"userId":account};
    if let Some(ids) = app_ids {
        query.insert(
            "$or",
            vec![
                doc! {"appId":{"$in":ids.to_vec()}},
                doc! {"appId":{"$in":[null,""]},"_id":{"$in":ids.to_vec()}},
            ],
        );
    }
    let mount_query = app_ids.map_or_else(Document::new, |ids| doc! {"appId":{"$in":ids.to_vec()}});
    // Pick the same mount as the launch path. Keep the manifest index even when
    // earlier actions require capability input and cannot create a grain here.
    let mounted = vec![
        doc! {"$match":mount_query},
        doc! {"$project":{"appId":1,"rustMountId":1,"timestamp":1,"rustViewRevision":1,
        "manifest.actions.input.none":1,"manifest.actions.title":1,"manifest.actions.nounPhrase":1,"manifest.appTitle":1,
        "manifest.appMarketingVersion.defaultText":1,"manifest.metadata.shortDescription.defaultText":1,"manifest.metadata.icons.appGrid":1}},
        doc! {"$sort":{"appId":1,"_id":1}},
        doc! {"$group":{"_id":"$appId","mount":{"$first":"$$ROOT"}}},
        doc! {"$replaceWith":"$mount"},
        // A mount with no launchable action still has a tile. In that case unwind
        // an empty array to one row with a null index and no creation key.
        doc! {"$set":{"manifest.actions":{"$cond":[
        {"$gt":[{"$size":{"$ifNull":["$manifest.actions.input.none",[]]}},0]},
        "$manifest.actions",[]]}}},
        doc! {"$unwind":{"path":"$manifest.actions","includeArrayIndex":"actionIndex",
        "preserveNullAndEmptyArrays":true}},
        doc! {"$match":{"$or":[{"actionIndex":null},{"manifest.actions.input.none":{"$exists":true}}]}},
        doc! {"$project":{"appId":1,"actionIndex":1,"rustMountId":1,"timestamp":1,"rustViewRevision":1,
        "development":{"$literal":true},"title":"$manifest.actions.title","nounPhrase":"$manifest.actions.nounPhrase","appTitle":"$manifest.appTitle",
        "manifest.metadata":1,"manifest.appMarketingVersion":1}},
    ];
    vec![
        doc! {"$match":query},
        doc! {"$lookup":{"from":"devpackages","localField":"appId","foreignField":"appId",
        "pipeline":[{"$limit":1},{"$project":{"_id":1}}],"as":"mounted"}},
        doc! {"$match":{"mounted.0":{"$exists":false}}},
        doc! {"$project":{"appId":1,"packageId":1,"title":1,"nounPhrase":1,"appTitle":1}},
        doc! {"$unionWith":{"coll":"devpackages","pipeline":mounted}},
        doc! {"$sort":{"appId":1,"_id":1,"actionIndex":1}},
    ]
}
