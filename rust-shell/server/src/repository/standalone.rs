//! A standalone visitor can delegate one primary login to one published link.
//! Only hashes of browser secrets and of the source session are persisted.
use super::{denied, hash, login::secret, storage_error, token_hash, Error, Repository};
use mongodb::bson::{doc, DateTime, Document};
use serde::Deserialize;

const ATTEMPTS: &str = "rustShellStandaloneLogins";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StandaloneAttempt {
    pub origin: String,
    pub path: String,
    domain: String,
    token_hash: String,
}
impl Repository {
    /// Recheck the mount in the same snapshot as the grain and bearer chain.
    /// The parent origin also identifies mounts issued before this check existed.
    pub(super) async fn standalone_lease_deadline(
        &self,
        tx: &mut mongodb::ClientSession,
        row: &Document,
    ) -> Result<i64, Error> {
        let origin = row
            .get_str("parentOrigin")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        let host = origin
            .strip_prefix("https://")
            .and_then(|s| s.parse::<axum::http::uri::Authority>().ok())
            .ok_or(Error::SharedLinkUnavailable)?
            .host()
            .to_ascii_lowercase();
        let hash = row
            .get_str("hashedToken")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        super::observation::network_read("standaloneDomains", &host);
        let mapping = self
            .db
            .collection::<Document>("standaloneDomains")
            .find_one(doc! {"_id":host})
            .projection(doc! {"token":1})
            .session(&mut *tx)
            .await
            .map_err(storage_error("gateway.standalone_mapping"))?
            .ok_or(Error::SharedLinkUnavailable)?;
        if mapping.get_str("token").ok().map(token_hash).as_deref() != Some(hash) {
            return Err(Error::SharedLinkUnavailable);
        }
        if !row.contains_key("userId") {
            return Ok(i64::MAX);
        }
        let cookie = row
            .get_str("rustStandaloneLogin")
            .map_err(|_| Error::Unauthorized)?;
        let login = row
            .get_str("rustSharedLogin")
            .map_err(|_| Error::Unauthorized)?;
        let attempt = self
            .db
            .collection::<Document>(ATTEMPTS)
            .find_one(doc! {"cookie":cookie,"origin":origin,"phase":"active",
            "loginKey":login,"tokenHash":hash,"expires":{"$gt":DateTime::now()}})
            .projection(doc! {"expires":1})
            .session(tx)
            .await
            .map_err(storage_error("gateway.standalone_login"))?
            .ok_or(Error::Unauthorized)?;
        super::observation::network_read(
            ATTEMPTS,
            attempt.get_str("_id").map_err(|_| Error::Unauthorized)?,
        );
        Ok(attempt
            .get_datetime("expires")
            .map_err(|_| Error::Unauthorized)?
            .timestamp_millis())
    }

    pub(crate) async fn start_standalone_login(
        &self,
        domain: &str,
        origin: &str,
        path: &str,
    ) -> Result<String, Error> {
        let token = self
            .standalone_token(domain)
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
        let nonce = secret()?;
        self.db
            .collection::<Document>(ATTEMPTS)
            .insert_one(doc! {
                "_id":hash(&nonce),"domain":domain,"origin":origin,"path":path,
                "tokenHash":token_hash(&token),"phase":"pending",
                "expires":DateTime::from_millis(DateTime::now().timestamp_millis()+300_000),
            })
            .await
            .map_err(storage_error("standalone.start"))?;
        Ok(nonce)
    }

    pub(crate) async fn standalone_attempt(&self, id: &str) -> Result<StandaloneAttempt, Error> {
        let attempt = self
            .db
            .collection::<StandaloneAttempt>(ATTEMPTS)
            .find_one(doc! {"_id":id,"phase":"pending","expires":{"$gt":DateTime::now()}})
            .await
            .map_err(storage_error("standalone.attempt"))?
            .ok_or_else(denied)?;
        let current = self
            .standalone_token(&attempt.domain)
            .await?
            .ok_or_else(denied)?;
        if token_hash(&current) != attempt.token_hash {
            return Err(denied());
        }
        Ok(attempt)
    }

    pub(crate) async fn approve_standalone(
        &self,
        id: &str,
        login: &str,
    ) -> Result<(String, String), Error> {
        let attempt = self.standalone_attempt(id).await?;
        let account = self.authorize(login).await?;
        let code = secret()?;
        let modified = self.db.collection::<Document>(ATTEMPTS)
            .update_one(doc! {"_id":id,"phase":"pending","expires":{"$gt":DateTime::now()}},
                doc! {"$set":{"phase":"approved","code":hash(&code),"loginKey":hash(login),"sessionExpires":DateTime::from_millis(account.expires)}})
            .await.map_err(storage_error("standalone.approve"))?;
        if modified.matched_count != 1 {
            return Err(denied());
        }
        Ok((attempt.origin, code))
    }

    pub(crate) async fn complete_standalone(
        &self,
        origin: &str,
        nonce: &str,
        code: &str,
    ) -> Result<(String, String), Error> {
        let cookie = secret()?;
        let row = self.db.collection::<StandaloneAttempt>(ATTEMPTS)
            .find_one_and_update(doc! {"_id":hash(nonce),"origin":origin,"phase":"approved","code":hash(code),"expires":{"$gt":DateTime::now()}},
                vec![doc! {"$set":{"phase":"active","cookie":hash(&cookie),"expires":"$sessionExpires"}},doc!{"$unset":["sessionExpires","code"]}])
            .await.map_err(storage_error("standalone.complete"))?.ok_or_else(denied)?;
        Ok((cookie, row.path))
    }

    pub(crate) async fn standalone_login_key(
        &self,
        origin: &str,
        cookie: &str,
        token: &str,
    ) -> Result<Option<String>, Error> {
        Ok(self.db.collection::<Document>(ATTEMPTS)
            .find_one(doc! {"cookie":hash(cookie),"origin":origin,"tokenHash":token_hash(token),"phase":"active","expires":{"$gt":DateTime::now()}})
            .projection(doc!{"loginKey":1}).await.map_err(storage_error("standalone.identity"))?
            .and_then(|d| d.get_str("loginKey").ok().map(str::to_owned)))
    }

    pub(crate) async fn end_standalone_login(
        &self,
        origin: &str,
        cookie: &str,
    ) -> Result<(), Error> {
        let digest = hash(cookie);
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("standalone.end"))?;
        tx.start_transaction()
            .await
            .map_err(storage_error("standalone.end"))?;
        self.db
            .collection::<Document>(ATTEMPTS)
            .delete_one(doc! {"cookie":&digest,"origin":origin})
            .session(&mut tx)
            .await
            .map_err(storage_error("standalone.end"))?;
        self.delete_views(
            &mut tx,
            doc! {"rustStandaloneLogin":digest,"parentOrigin":origin},
        )
        .await?;
        super::writes::commit_once_more_if_unknown(&mut tx).await
    }
}
