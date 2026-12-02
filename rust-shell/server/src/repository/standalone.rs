//! A standalone visitor can delegate one primary login to one published link.
//! Only hashes of browser secrets and of the source session are persisted.
use super::{denied, hash, login::secret, storage_error, token_hash, Error, Repository};
use mongodb::bson::{doc, DateTime, Document};
use serde::Deserialize;

use super::LOGIN_LIFETIME_SECONDS;

const ATTEMPTS: &str = "rustShellStandaloneLogins";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StandaloneAttempt {
    pub origin: String,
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
        browser: &str,
    ) -> Result<String, Error> {
        let token = self
            .standalone_token(domain)
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
        let nonce = secret()?;
        // Concurrent exchanges serialize on a browser-owned row. The socket captures
        // a separate generation so replacing the delegation revokes already-open views.
        self.prepare_standalone_browser(origin, browser).await?;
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

    pub(crate) async fn prepare_standalone_browser(
        &self,
        origin: &str,
        browser: &str,
    ) -> Result<(), Error> {
        self.db.collection::<Document>(ATTEMPTS).update_one(
            doc! {"_id":browser_slot(browser)},
            doc! {"$setOnInsert":{"origin":origin},"$max":{"expires":DateTime::from_millis(DateTime::now().timestamp_millis() + i64::from(LOGIN_LIFETIME_SECONDS) * 1000)}}
        ).upsert(true).await.map_err(storage_error("standalone.browser"))?;
        Ok(())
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
        self.authorize(login).await?;
        let code = secret()?;
        let modified = self
            .db
            .collection::<Document>(ATTEMPTS)
            .update_one(
                doc! {"_id":id,"phase":"pending","expires":{"$gt":DateTime::now()}},
                doc! {"$set":{"phase":"approved","code":hash(&code),"loginKey":hash(login)}},
            )
            .await
            .map_err(storage_error("standalone.approve"))?;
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
        browser: &str,
        grants: &[String],
    ) -> Result<(String, String), Error> {
        let id = hash(nonce);
        let cookie = secret()?;
        let digest = hash(&cookie);
        let filter = doc! {"_id":&id,"phase":"approved","origin":origin,"code":hash(code)};
        let attempts = self.db.collection::<Document>(ATTEMPTS);
        let approved = attempts
            .find_one(filter.clone())
            .projection(doc! {"loginKey":1})
            .await
            .map_err(storage_error("standalone.complete"))?
            .ok_or_else(denied)?;
        let login = approved.get_str("loginKey").map_err(|_| denied())?;
        super::writes::retry_aborted(|| async {
            let mut write = self.begin_write_with_key(login).await?;
            let (tx, account) = write.parts();
            let slot_id = browser_slot(browser);
            let slot = attempts
                .find_one_and_update(
                    doc! {"_id":&slot_id,"origin":origin,"expires":{"$gt":DateTime::now()}},
                    doc! {"$set":{"grantHash":&digest}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("standalone.rotate"))?
                .ok_or_else(denied)?;
            let browser_expiry = slot.get_datetime("expires").map_err(|_| denied())?;
            let expires =
                DateTime::from_millis(account.expires.min(browser_expiry.timestamp_millis()));
            let mut live = filter.clone();
            live.insert("$expr", doc! {"$gt":["$expires","$$NOW"]});
            let approved = attempts
                .find_one_and_update(live, doc! {
                    "$set":{"phase":"active","browser":slot_id,"cookie":&digest,"expires":expires},
                    "$unset":{"code":"","sessionExpires":""},
                })
                .session(&mut *tx)
                .await
                .map_err(storage_error("standalone.complete"))?
                .ok_or_else(denied)?;
            let domain = approved.get_str("domain").map_err(|_| denied())?;
            let expected = approved.get_str("tokenHash").map_err(|_| denied())?;
            let mapping = self
                .db
                .collection::<Document>("standaloneDomains")
                .find_one_and_update(
                    doc! {"_id":domain},
                    doc! {"$inc":{"rustDelegationRevision":1}},
                )
                .projection(doc! {"token":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("standalone.mapping"))?
                .ok_or_else(denied)?;
            if mapping.get_str("token").ok().map(token_hash).as_deref() != Some(expected) {
                return Err(denied());
            }
            self.retire_standalone(tx, origin, slot.get_str("grantHash").ok(), browser, grants)
                .await?;
            let path = approved.get_str("path").map_err(|_| denied())?.to_owned();
            write.finish(Ok((cookie.clone(), path))).await
        })
        .await
    }

    /// Resolve the presented grant once. A socket retains the individual rotating
    /// secret, so a later browser login cannot change its identity.
    pub(crate) async fn standalone_binding(
        &self,
        origin: &str,
        browser: &str,
        token: &str,
        grants: &[String],
    ) -> Result<Option<(String, String)>, Error> {
        let presented: Vec<_> = grants.iter().map(|grant| (hash(grant), grant)).collect();
        let digests: Vec<_> = presented
            .iter()
            .map(|(digest, _)| digest.as_str())
            .collect();
        let legacy = hash(browser);
        let row = self.db.collection::<Document>(ATTEMPTS).find_one(doc! {
            "phase":"active","origin":origin,"tokenHash":token_hash(token),"expires":{"$gt":DateTime::now()},
            "$or":[{"cookie":&legacy,"browser":{"$exists":false}},{"cookie":{"$in":digests},"browser":browser_slot(browser)}]
        }).projection(doc! {"cookie":1,"loginKey":1}).await.map_err(storage_error("standalone.identity"))?;
        Ok(row.and_then(|row| {
            let digest = row.get_str("cookie").ok()?;
            let cookie = if digest == legacy {
                browser
            } else {
                presented.iter().find(|(d, _)| d == digest)?.1.as_str()
            };
            Some((cookie.to_owned(), row.get_str("loginKey").ok()?.to_owned()))
        }))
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
        grants: &[String],
    ) -> Result<(), Error> {
        super::writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("standalone.end"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("standalone.end"))?;
            let slot = self
                .db
                .collection::<Document>(ATTEMPTS)
                .find_one_and_delete(doc! {"_id":browser_slot(cookie),"origin":origin})
                .session(&mut tx)
                .await
                .map_err(storage_error("standalone.end"))?;
            self.retire_standalone(
                &mut tx,
                origin,
                slot.as_ref().and_then(|s| s.get_str("grantHash").ok()),
                cookie,
                grants,
            )
            .await?;
            super::writes::commit_once_more_if_unknown(&mut tx).await
        })
        .await
    }

    async fn retire_standalone(
        &self,
        tx: &mut mongodb::ClientSession,
        origin: &str,
        previous: Option<&str>,
        browser: &str,
        grants: &[String],
    ) -> Result<(), Error> {
        // Two first visits may receive distinct browser selectors. Also retire
        // grants the browser presented, and cookies issued by the previous release.
        let mut digests: Vec<_> = grants.iter().map(|g| hash(g)).collect();
        digests.push(hash(browser));
        if let Some(previous) = previous {
            digests.push(previous.to_owned());
        }
        self.db
            .collection::<Document>(ATTEMPTS)
            .delete_many(doc! {"cookie":{"$in":&digests},"origin":origin,"phase":"active"})
            .session(&mut *tx)
            .await
            .map_err(storage_error("standalone.end"))?;
        // A TTL deletion can precede logout. The cookie still identifies its views.
        self.delete_views(
            tx,
            doc! {"rustStandaloneLogin":{"$in":digests},"parentOrigin":origin},
        )
        .await?;
        Ok(())
    }
}

fn browser_slot(browser: &str) -> String {
    format!("browser-{}", hash(browser))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shared::{SharedShell, StandaloneBinding},
        shell_capnp::{result, shared_shell},
    };

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn concurrent_standalone_exchange_rotates_views_and_revalidates_authority() {
        let (_dir, _db, repo) = super::super::test_replica::fixture().await;
        let domain = "viewer.test";
        let origin = "https://viewer.test";
        let browser = "first-browser";
        let other = "other-browser";
        let webkey = "published-view";
        let login = hash("primary-cookie");
        let primary = hash(&login);
        let now = DateTime::now();
        let domains = repo.db.collection::<Document>("standaloneDomains");
        let sessions = repo.db.collection::<Document>("sessions");
        let links = repo.db.collection::<Document>("rustShellLinkedSessions");
        domains
            .insert_one(doc! {"_id":domain,"token":webkey})
            .await
            .unwrap();
        repo.db.collection::<Document>("users").insert_one(doc! {
            "_id":"visitor","loginCredentials":[],"services":{"resume":{"loginTokens":[{"hashedToken":"source","when":now}]}}
        }).await.unwrap();
        let primary_deadline = now.timestamp_millis() + 2 * 86_400_000;
        links.insert_one(doc! {"_id":&primary,"accountId":"visitor","loginHash":"source","expires":primary_deadline}).await.unwrap();

        let prepare = async |browser: &str, path: &str| {
            let nonce = repo
                .start_standalone_login(domain, origin, path, browser)
                .await
                .unwrap();
            let (_, code) = repo
                .approve_standalone(&hash(&nonce), &login)
                .await
                .unwrap();
            (nonce, code)
        };
        let open = async |browser: &str, path: &str| {
            let (nonce, code) = prepare(browser, path).await;
            let (cookie, returned) = repo
                .complete_standalone(origin, &nonce, &code, browser, &[])
                .await
                .unwrap();
            assert_eq!(returned, path);
            cookie
        };
        repo.db.collection::<Document>(ATTEMPTS).insert_one(doc! {"_id":"legacy","phase":"active",
            "cookie":hash(browser),"origin":origin,"loginKey":&primary,"tokenHash":token_hash(webkey),
            "expires":DateTime::from_millis(now.timestamp_millis()+3_600_000)}).await.unwrap();
        assert_eq!(
            repo.standalone_binding(origin, browser, webkey, &[])
                .await
                .unwrap(),
            Some((browser.to_owned(), primary.clone()))
        );
        let old = open(browser, "/first").await;
        let active = repo
            .db
            .collection::<Document>(ATTEMPTS)
            .find_one(doc! {"cookie":hash(&old)})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            active.get_datetime("expires").unwrap().timestamp_millis(),
            primary_deadline
        );
        assert!(repo
            .standalone_login_key(origin, browser, webkey)
            .await
            .unwrap()
            .is_none());
        let independent = open(other, "/independent").await;
        sessions
            .insert_many([
                doc! {"_id":"old","parentOrigin":origin,"rustStandaloneLogin":hash(&old)},
                doc! {"_id":"other","parentOrigin":origin,"rustStandaloneLogin":hash(&independent)},
                doc! {"_id":"guest","parentOrigin":origin},
            ])
            .await
            .unwrap();

        let (a, b) = tokio::join!(prepare(browser, "/a"), prepare(browser, "/b"));
        let (a_result, b_result) = tokio::join!(
            repo.complete_standalone(origin, &a.0, &a.1, browser, &[]),
            repo.complete_standalone(origin, &b.0, &b.1, browser, &[])
        );
        let (a_cookie, a_path) = a_result.unwrap();
        let (b_cookie, b_path) = b_result.unwrap();
        assert_eq!((a_path.as_str(), b_path.as_str()), ("/a", "/b"));
        assert!(repo
            .standalone_login_key(origin, &old, webkey)
            .await
            .unwrap()
            .is_none());
        assert!(sessions
            .find_one(doc! {"_id":"old"})
            .await
            .unwrap()
            .is_none());
        let auth = repo
            .standalone_binding(
                origin,
                browser,
                webkey,
                &[a_cookie.clone(), b_cookie.clone()],
            )
            .await
            .unwrap()
            .unwrap();
        let (current, retired) = if auth.0 == a_cookie {
            (&a_cookie, &b_cookie)
        } else {
            assert_eq!(auth.0, b_cookie);
            (&b_cookie, &a_cookie)
        };
        assert!(repo
            .standalone_binding(origin, browser, webkey, &[])
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            repo.standalone_login_key(origin, current, webkey)
                .await
                .unwrap(),
            Some(primary.clone())
        );
        assert!(repo
            .standalone_login_key(origin, retired, webkey)
            .await
            .unwrap()
            .is_none());

        let (stale, code) = prepare(browser, "/changed").await;
        domains
            .update_one(doc! {"_id":domain}, doc! {"$set":{"token":"replacement"}})
            .await
            .unwrap();
        assert!(repo
            .complete_standalone(origin, &stale, &code, browser, &[])
            .await
            .is_err());
        sessions
            .insert_one(
                doc! {"_id":"current","parentOrigin":origin,"rustStandaloneLogin":hash(current)},
            )
            .await
            .unwrap();
        // Cleanup also owns views whose login row has already been collected by TTL.
        repo.db
            .collection::<Document>(ATTEMPTS)
            .delete_one(doc! {"cookie":hash(current)})
            .await
            .unwrap();
        repo.end_standalone_login(origin, browser, &[])
            .await
            .unwrap();
        assert!(repo
            .standalone_login_key(origin, current, webkey)
            .await
            .unwrap()
            .is_none());
        assert!(sessions
            .find_one(doc! {"_id":"current"})
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            sessions
                .count_documents(doc! {"_id":{"$in":["guest","other"]}})
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            repo.standalone_login_key(origin, &independent, webkey)
                .await
                .unwrap(),
            Some(primary.clone())
        );
        assert!(repo.session_by_key(&primary).await.is_ok());

        let (n, c) = prepare(other, "/primary-ended").await;
        links.delete_one(doc! {"_id":&primary}).await.unwrap();
        assert!(repo
            .complete_standalone(origin, &n, &c, other, &[])
            .await
            .is_err());
    }

    #[tokio::test]
    #[ignore = "requires bundled mongod7"]
    async fn expired_delegation_allows_only_the_anonymous_view() {
        let (_dir, _db, repo) = super::super::test_replica::fixture().await;
        let domain = "viewer.test";
        let origin = "https://viewer.test";
        let webkey = "published-view";
        let token = token_hash(webkey);
        repo.db
            .collection::<Document>("standaloneDomains")
            .insert_one(doc! {"_id":domain, "token":webkey})
            .await
            .unwrap();
        repo.db
            .collection::<Document>("grains")
            .insert_one(doc! {"_id":"published","userId":"owner","private":true})
            .await
            .unwrap();
        repo.db.collection::<Document>("apiTokens").insert_one(
            doc! {"_id":&token,"grainId":"published","accountId":"owner","roleAssignment":{"allAccess":null}}
        ).await.unwrap();

        let now = DateTime::now();
        repo.db
            .collection::<Document>("users")
            .insert_one(doc! {
                "_id":"visitor","type":"account","loginCredentials":[],
                "services":{"resume":{"loginTokens":[{"hashedToken":"source","when":now}]}}
            })
            .await
            .unwrap();
        repo.db
            .collection::<Document>("rustShellLinkedSessions")
            .insert_one(doc! {
                "_id":hash("prior-login"),"accountId":"visitor","loginHash":"source",
                "expires":now.timestamp_millis()+3_600_000
            })
            .await
            .unwrap();
        assert!(repo.session_by_key(&hash("prior-login")).await.is_ok());
        tokio::task::LocalSet::new()
            .run_until(async {
                // Both connections captured the identity before the delegated login ended.
                let connect = || {
                    let mut shell =
                        SharedShell::new(repo.clone(), None, None, origin.into()).unwrap();
                    shell.bind_standalone(StandaloneBinding {
                        domain: domain.into(),
                        token_hash: token.clone(),
                        cookie: Some("ended".into()),
                        login_key: Some(hash("prior-login")),
                    });
                    capnp_rpc::new_client::<shared_shell::Client, _>(shell)
                };
                let anonymous = connect();
                let info = anonymous.inspect_request().send().promise.await.unwrap();
                let result::Value(info) =
                    info.get().unwrap().get_result().unwrap().which().unwrap()
                else {
                    panic!("the public mount should remain available");
                };
                assert!(!info.unwrap().get_signed_in());

                let signed = connect();
                let mut open = signed.open_request();
                open.get().set_reveal_identity(true);
                let response = open.send().promise.await.unwrap();
                assert!(matches!(
                    response
                        .get()
                        .unwrap()
                        .get_result()
                        .unwrap()
                        .which()
                        .unwrap(),
                    result::Failure(_)
                ));

                let response = anonymous.open_request().send().promise.await.unwrap();
                let result::Value(opened) = response
                    .get()
                    .unwrap()
                    .get_result()
                    .unwrap()
                    .which()
                    .unwrap()
                else {
                    panic!("the anonymous grain should open");
                };
                let lease = opened.unwrap().get_session().unwrap();
                let row = repo
                    .db
                    .collection::<Document>("sessions")
                    .find_one(doc! {"hashedToken":token})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(!row.contains_key("userId"));
                assert!(!row.contains_key("rustStandaloneLogin"));
                lease.close_request().send().promise.await.unwrap();
            })
            .await;
    }
}
