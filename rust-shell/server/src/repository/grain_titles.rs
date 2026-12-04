//! Naming an entry does not grant permission to open the grain.
use super::{
    error::storage_error,
    grain_management::validate_id,
    presentation::{at, clipped, shared_title, string},
    Error, Repository,
};
use crate::read_model::GrainTitles;
use mongodb::bson::{doc, Document};

impl Repository {
    pub async fn rename_grain(
        &self,
        token: &str,
        id: &str,
        title: &str,
    ) -> Result<GrainTitles, Error> {
        validate_id(id)?;
        let title = title.trim();
        if title.is_empty() {
            return Err(Error::Invalid("Enter a grain title."));
        }
        let mut write = self.begin_write(token).await?;
        let (tx, account) = write.parts();
        let outcome = async {
            let grains = self.db.collection::<Document>("grains");
            let tokens = self.db.collection::<Document>("apiTokens");
            let grain = grains
                .find_one(doc! {"_id": id})
                .session(&mut *tx)
                .await
                .map_err(storage_error("grain_titles.read"))?
                .ok_or(Error::GrainUnavailable)?;
            let (title, owner_title) = if string(&grain, "userId") == account.account_id {
                grains.update_one(doc! {"_id":id,"userId":&account.account_id},doc! {"$set":{"title":title}})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain_titles.rename_owner"))?;
                tokens.update_many(doc! {"grainId":id,"owner.user":{"$exists":true}},doc! {"$set":{"owner.user.upstreamTitle":title}})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain_titles.propagate"))?;
                (title.to_owned(), title.to_owned())
            } else {
                let mine = doc! {"grainId":id,"owner.user.accountId":&account.account_id};
                let mut selector = mine.clone();
                selector.insert("objectId",doc! {"$exists":false});
                let saved = tokens.find_one(selector).sort(doc! {"created":1,"_id":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("grain_titles.read_recipient"))?
                    .ok_or(Error::GrainUnavailable)?;
                let mut owner = at(&saved,"owner.user").and_then(|v|v.as_document()).cloned()
                    .ok_or(Error::GrainUnavailable)?;
                // Match the legacy oldest-token source of truth, including its
                // no-op when the requested name already equals the saved name.
                if string(&owner,"title") != title {
                    let upstream = string(&owner,"upstreamTitle");
                    let update = if upstream == title {
                        owner.remove("upstreamTitle");
                        owner.remove("renamed");
                        doc! {"$set":{"owner.user.title":title},"$unset":{"owner.user.upstreamTitle":1,"owner.user.renamed":1}}
                    } else {
                        let mut fields = doc! {"owner.user.title":title,"owner.user.renamed":true};
                        if upstream.is_empty() {
                            let old = string(&owner,"title");
                            fields.insert("owner.user.upstreamTitle",&old);
                            owner.insert("upstreamTitle",old);
                        }
                        owner.insert("renamed",true);
                        doc! {"$set":fields}
                    };
                    owner.insert("title",title);
                    tokens.update_many(mine,update).session(&mut *tx)
                    .await
                        .map_err(storage_error("grain_titles.rename_recipient"))?;
                }
                let title = shared_title(&owner);
                let upstream = string(&owner,"upstreamTitle");
                let owner_title = if upstream.is_empty() { title.clone() } else { upstream };
                (title,owner_title)
            };
            Ok(GrainTitles {
                title: clipped(&title, 256, ""),
                owner_title: clipped(&owner_title, 256, ""),
            })
        }
        .await;
        write.finish(outcome).await
    }
}
