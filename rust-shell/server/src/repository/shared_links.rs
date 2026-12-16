//! Shared-link inspection is read-only. Opening a session independently checks
//! the webkey and proves its permissions in the gateway.
mod permissions;
pub(super) use permissions::{granted_bits, role_id, Principal, ProofRows};

use super::{
    account_settings::credential_ids,
    presentation::{at, truth},
    sessions::Account,
    storage_error, token_hash, Error, Repository,
};
use mongodb::bson::{doc, Bson, DateTime, Document};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Debug, PartialEq)]
pub enum SharedRenewal {
    Denied,
    Renewed,
    RefreshStorage(String),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum LinkScope {
    MainShell,
    BearerOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LinkPreview {
    pub title: String,
    pub guests_allowed: bool,
    pub can_save: bool,
    pub visitor: Option<SharedVisitor>,
    pub recipient_only: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SharedVisitor {
    pub name: String,
    pub picture: String,
    pub existing_grain_id: Option<String>,
}

struct SharedLink {
    first_uses: Vec<String>,
    can_save: bool,
    sharer: Option<String>,
    owner: String,
    grain_id: String,
    title: String,
    app_id: String,
    package_id: String,
    owner_identity: Option<String>,
    private: bool,
    guests_allowed: bool,
}

fn is_bearer_token(token: &Document) -> bool {
    // Older bearer tokens omit owner. forSharing selects an HTTP API identity.
    // A browser session uses the visitor’s explicit identity choice.
    match token.get("owner") {
        None => true,
        Some(Bson::Document(owner)) => owner == &doc! {"webkey":Bson::Null},
        _ => false,
    }
}

// User grants end at the recipient account. All other declared owner variants
// receive UiView permissions at the token itself (vertexIdOfTokenOwner).
fn is_token_vertex(token: &Document) -> bool {
    if is_bearer_token(token) {
        return true;
    }
    let Ok(owner) = token.get_document("owner") else {
        return false;
    };
    if owner.len() != 1 {
        return false;
    }
    let (kind, value) = owner.iter().next().unwrap();
    match kind.as_str() {
        "frontend" => matches!(value, Bson::Null),
        "internet" => true,
        "grain" => at(owner, "grain.grainId")
            .and_then(Bson::as_str)
            .is_some_and(|id| !id.is_empty()),
        "clientPowerboxRequest"
            if at(owner, "clientPowerboxRequest.grainId")
                .and_then(Bson::as_str)
                .is_some_and(|id| !id.is_empty()) =>
        {
            true
        }
        "clientPowerboxOffer" | "clientPowerboxRequest" => value
            .as_document()
            .and_then(|group| group.get_str("sessionId").ok())
            .is_some_and(|id| !id.is_empty()),
        _ => false,
    }
}

// Collect only the presented chain. A permissionsHeld or tokenValid dependency
// may constrain the proof without itself being redeemed.
tokio::task_local! {
    static FIRST_USES: (String, std::cell::RefCell<HashSet<String>>);
}

pub(super) async fn gateway_first_uses<T>(
    principal: &Principal,
    proof: impl std::future::Future<Output = Result<T, Error>>,
) -> Result<(T, Vec<String>), Error> {
    let Principal::Token(hash) = principal else {
        return Ok((proof.await?, Vec::new()));
    };
    FIRST_USES
        .scope((hash.clone(), Default::default()), async {
            let result = proof.await?;
            let ids = FIRST_USES.with(|(_, ids)| ids.take().into_iter().collect());
            Ok((result, ids))
        })
        .await
}

fn check_token_expiration(token: &Document) -> Result<(), Error> {
    let now = DateTime::now();
    for field in ["expires", "expiresIfUnused"] {
        match token.get(field) {
            None | Some(Bson::Null) => (),
            Some(Bson::DateTime(expiry)) if *expiry > now => (),
            _ => return Err(Error::SharedLinkUnavailable),
        }
    }
    Ok(())
}

pub(super) fn link_hash(webkey: &str) -> Result<String, Error> {
    if webkey.is_empty()
        || webkey.len() > 256
        || !webkey
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Error::SharedLinkUnavailable);
    }
    Ok(token_hash(webkey))
}

// A graph evaluation owns these rows for exactly one Mongo snapshot. A missing
// document is also stable in that snapshot. Database errors are never cached.
type CachedRows = HashMap<String, Option<Arc<Document>>>;

async fn snapshot_row(
    cache: Option<&mut CachedRows>,
    id: &str,
    load: impl std::future::Future<Output = Result<Option<Document>, Error>>,
) -> Result<Option<Arc<Document>>, Error> {
    if let Some(row) = cache.as_deref().and_then(|rows| rows.get(id)) {
        return Ok(row.clone());
    }
    let row = load.await?.map(Arc::new);
    if let Some(rows) = cache {
        rows.insert(id.to_owned(), row.clone());
    }
    Ok(row)
}

#[derive(Default)]
struct LinkRequirements {
    earliest_expiry: Option<i64>,
    admins: HashSet<String>,
    permissions: HashMap<(String, permissions::Principal), HashSet<usize>>,
}

impl LinkRequirements {
    fn token_dependencies(&mut self, token: &Document) -> Option<Vec<String>> {
        for field in ["expires", "expiresIfUnused"] {
            if let Ok(date) = token.get_datetime(field) {
                let millis = date.timestamp_millis();
                self.earliest_expiry =
                    Some(self.earliest_expiry.map_or(millis, |old| old.min(millis)));
            }
        }
        let mut dependencies = Vec::new();
        if let Some(requirements) = token.get("requirements") {
            for requirement in requirements.as_array()? {
                let requirement = requirement.as_document()?;
                if requirement.len() != 1 {
                    return None;
                }
                let (kind, value) = requirement.iter().next()?;
                match kind.as_str() {
                    "userIsAdmin" => {
                        self.admins
                            .insert(value.as_str().filter(|id| !id.is_empty())?.to_owned());
                    }
                    "tokenValid" => {
                        dependencies.push(value.as_str().filter(|id| !id.is_empty())?.to_owned())
                    }
                    "permissionsHeld" => self.record_permissions_held(value.as_document()?)?,
                    _ => return None,
                }
            }
        }
        Some(dependencies)
    }

    fn record_permissions_held(&mut self, held: &Document) -> Option<()> {
        if held.keys().any(|k| {
            !(k == "identityId" && held.contains_key("accountId"))
                && !matches!(
                    k.as_str(),
                    "grainId" | "accountId" | "tokenId" | "permissions"
                )
        }) {
            return None;
        }
        let grain = held.get_str("grainId").ok().filter(|id| !id.is_empty())?;
        let mut bits = Vec::new();
        if let Some(mask) = held.get("permissions") {
            for (index, bit) in mask.as_array()?.iter().enumerate() {
                if bit.as_bool()? {
                    bits.push(index);
                }
            }
        }
        let principal = match (held.get("accountId"), held.get("tokenId")) {
            (Some(Bson::String(id)), None) if !id.is_empty() => {
                permissions::Principal::Account(id.clone())
            }
            (None, Some(Bson::String(id))) if !id.is_empty() => {
                permissions::Principal::Token(id.clone())
            }
            _ => return None,
        };
        self.permissions
            .entry((grain.to_owned(), principal))
            .or_default()
            .extend(bits);
        Some(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SharedMount<'a> {
    pub origin: &'a str,
    pub domain: Option<&'a str>,
    pub cookie: Option<&'a str>,
}
impl Repository {
    pub(super) fn sharing_token_fields() -> Document {
        doc! {
            "grainId":1, "accountId":1, "owner":1, "revoked":1, "forSharing":1,
            "trashed":1, "suspended":1, "objectType":{"$type":"$objectId"}, "appRefType":{"$type":"$objectId.appRef"}, "wakeLockType":{"$type":"$objectId.wakeLockNotification"}, "objectId.wakeLockNotification":1, "frontendRef":1, "parentToken":1, "parentTokenKey":1,
            "roleAssignment":1, "requirements":1, "expires":1, "expiresIfUnused":1
        }
    }

    pub(super) async fn sharing_token(
        &self,
        snapshot: &mut mongodb::ClientSession,
        id: &str,
    ) -> Result<Document, Error> {
        self.sharing_token_row(snapshot, id)
            .await?
            .ok_or(Error::SharedLinkUnavailable)
    }

    async fn sharing_token_row(
        &self,
        snapshot: &mut mongodb::ClientSession,
        id: &str,
    ) -> Result<Option<Document>, Error> {
        super::observation::network_read("apiTokens", id);
        self.db
            .collection::<Document>("apiTokens")
            .find_one(doc! {"_id":id})
            .projection(Self::sharing_token_fields())
            .session(snapshot)
            .await
            .map_err(storage_error("shared_links.token"))
    }

    async fn check_link_admins(
        &self,
        snapshot: &mut mongodb::ClientSession,
        admins: HashSet<String>,
    ) -> Result<(), Error> {
        if !admins.is_empty() {
            for id in &admins {
                super::observation::network_read("users", id);
            }
            let required = admins.len() as u64;
            let count = self
                .db
                .collection::<Document>("users")
                .count_documents(doc! {"_id":{"$in":Vec::from_iter(admins)}, "isAdmin":true,"suspended":{"$exists":false}})
                .session(&mut *snapshot)
                .await
                .map_err(storage_error("shared_links.admin_requirements"))?;
            if count != required {
                return Err(Error::SharedLinkUnavailable);
            }
        }
        Ok(())
    }

    async fn check_token_dependencies(
        &self,
        snapshot: &mut mongodb::ClientSession,
        dependencies: Vec<String>,
        mut cache: Option<&mut CachedRows>,
        requirements: &mut LinkRequirements,
    ) -> Result<bool, Error> {
        enum Step {
            Visit(String),
            Finish(String),
        }
        let mut pending: Vec<_> = dependencies.into_iter().map(Step::Visit).collect();
        let mut visiting = HashSet::new();
        let mut proven = HashSet::new();
        while let Some(step) = pending.pop() {
            let id = match step {
                Step::Finish(id) => {
                    visiting.remove(&id);
                    proven.insert(id);
                    continue;
                }
                Step::Visit(id) => id,
            };
            if proven.contains(&id) {
                continue;
            }
            if !visiting.insert(id.clone()) {
                return Err(Error::SharedLinkUnavailable);
            }
            super::observation::network_read("apiTokens", &id);
            // Validity applies to every capability type. Read only the fields
            // that can revoke it, without loading its payload or owner.
            let load = async {
                self.db.collection::<Document>("apiTokens")
                    .find_one(doc! {"_id":&id,"revoked":{"$ne":true},"suspended":{"$ne":true},"trashed":{"$exists":false}})
                    .projection(doc! {"parentToken":1,"requirements":1,"expires":1,"expiresIfUnused":1})
                    .session(&mut *snapshot)
                    .await
                    .map_err(storage_error("shared_links.validity"))
            };
            let token = snapshot_row(cache.as_deref_mut(), &id, load)
                .await?
                .ok_or(Error::SharedLinkUnavailable)?;
            check_token_expiration(&token)?;
            let Some(children) = requirements.token_dependencies(&token) else {
                return Ok(false);
            };
            pending.push(Step::Finish(id));
            pending.extend(children.into_iter().map(Step::Visit));
            match token.get("parentToken") {
                None => (),
                Some(Bson::String(parent)) if !parent.is_empty() => {
                    pending.push(Step::Visit(parent.clone()))
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    pub(super) async fn check_grant_conditions(
        &self,
        tx: &mut mongodb::ClientSession,
        template: &Document,
    ) -> Result<(), Error> {
        self.grant_deadline(tx, template).await.map(|_| ())
    }
    pub(super) async fn grant_deadline(
        &self,
        tx: &mut mongodb::ClientSession,
        template: &Document,
    ) -> Result<i64, Error> {
        check_token_expiration(template)?;
        let mut requirements = LinkRequirements::default();
        let mut deps = requirements
            .token_dependencies(template)
            .ok_or(Error::GrainUnavailable)?;
        if let Some(parent) = template.get("parentToken") {
            deps.push(parent.as_str().ok_or(Error::GrainUnavailable)?.to_owned());
        }
        if !self
            .check_token_dependencies(tx, deps, None, &mut requirements)
            .await?
        {
            return Err(Error::GrainUnavailable);
        }
        self.link_deadline(tx, requirements)
            .await?
            .ok_or(Error::GrainUnavailable)
    }

    pub async fn save_shared_grain(&self, login: &str, webkey: &str) -> Result<String, Error> {
        super::writes::retry_aborted(|| self.try_save_shared_grain(login, webkey)).await
    }

    async fn try_save_shared_grain(&self, login: &str, webkey: &str) -> Result<String, Error> {
        let parent = link_hash(webkey)?;
        let mut write = self.begin_write(login).await?;
        let (tx, account) = write.parts();
        let result = async {
            let link = self
                .shared_link(tx, &parent)
                .await?
                .ok_or(Error::SharedLinkUnavailable)?;
            if !link.can_save {
                return Err(Error::SharedLinkUnavailable);
            }
            self.consume_first_uses(tx, link.first_uses).await?;
            let source = link.sharer.ok_or(Error::SharedLinkUnavailable)?;
            if account.account_id == link.owner || account.account_id == source {
                return Ok(link.grain_id);
            }
            // Keep the parent in the permission graph. Revocation and role
            // changes must still apply after the recipient adds the grain.
            let tokens = self.db.collection::<Document>("apiTokens");
            let mut grant = doc! {
                "_id": token_hash(&super::login::secret()?), "grainId": &link.grain_id,
                "accountId":&source, "parentToken":parent, "rustSavedLink":true,
                "roleAssignment":{"allAccess":null},
                "created":DateTime::now(),
            };
            let (owner, _) = self
                .prepare_recipient_grant(tx, &grant, &account.user, &link.title, true)
                .await?;
            if let Some(owner) = owner {
                if self.billing_enabled {
                    self.credit_sharing_referral(tx, &source).await?;
                }
                grant.insert("owner", owner);
                tokens
                    .insert_one(grant)
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("shared_links.save"))?;
            }
            Ok(link.grain_id)
        }
        .await;
        write.finish(result).await
    }

    #[cfg(test)]
    pub(crate) async fn inspect_shared_link(
        &self,
        webkey: &str,
    ) -> Result<Option<LinkPreview>, Error> {
        Box::pin(self.preview_shared_link(webkey, None, LinkScope::BearerOnly)).await
    }

    // A direct link is a bookmark for an existing grant. Check availability
    // before asking anyone to switch accounts, without naming the recipient.
    async fn preview_direct_link(
        &self,
        snapshot: &mut mongodb::ClientSession,
        token: &Document,
        account: Option<Account>,
    ) -> Result<LinkPreview, Error> {
        let recipient = at(token, "owner.user.accountId")
            .and_then(Bson::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(Error::SharedLinkUnavailable)?;
        let grain = token
            .get_str("grainId")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        if !token
            .get_document("owner")
            .is_ok_and(|owner| owner.len() == 1)
            || grain.is_empty()
            || truth(token.get("revoked"))
            || truth(token.get("suspended"))
            || token.contains_key("trashed")
            || token.get_str("objectType").ok() != Some("missing")
            || token.contains_key("frontendRef")
        {
            return Err(Error::SharedLinkUnavailable);
        }
        check_token_expiration(token)?;
        let existing = account.as_ref().is_some_and(|a| a.account_id == recipient);
        if !existing {
            super::observation::network_read("users", recipient);
            self.db.collection::<Document>("users")
                .find_one(doc! {"_id":recipient, "suspended":{"$exists":false}, "loginCredentials":{"$exists":true}})
                .projection(doc! {"_id":1})
                .session(&mut *snapshot)
                .await
                .map_err(storage_error("shared_links.recipient"))?
                .ok_or(Error::SharedLinkUnavailable)?;
        }
        if !self
            .check_permissions_held(
                snapshot,
                grain,
                Principal::Account(recipient.to_owned()),
                HashSet::new(),
            )
            .await?
        {
            return Err(Error::SharedLinkUnavailable);
        }
        Ok(LinkPreview {
            title: "Shared grain".into(),
            guests_allowed: false,
            can_save: false,
            recipient_only: true,
            visitor: account.map(|a| SharedVisitor {
                name: a.name,
                picture: a.picture,
                existing_grain_id: existing.then(|| grain.to_owned()),
            }),
        })
    }

    pub(crate) async fn preview_shared_link(
        &self,
        webkey: &str,
        login: Option<&str>,
        scope: LinkScope,
    ) -> Result<Option<LinkPreview>, Error> {
        self.inspect_shared_link_hash(&link_hash(webkey)?, login, scope)
            .await
    }

    pub(crate) async fn inspect_shared_link_hash(
        &self,
        hash: &str,
        login: Option<&str>,
        scope: LinkScope,
    ) -> Result<Option<LinkPreview>, Error> {
        let mut snapshot = self.gateway_snapshot().await?;
        let token = self.sharing_token(&mut snapshot, hash).await?;
        let account = match login {
            Some(key) => match self.authorize_key(key).await {
                Ok(account) => Some(account),
                Err(Error::Unauthorized) => None,
                Err(error) => return Err(error),
            },
            None => None,
        };
        if scope == LinkScope::MainShell && !is_bearer_token(&token) {
            return self
                .preview_direct_link(&mut snapshot, &token, account)
                .await
                .map(Some);
        }
        let Some(link) = self
            .shared_link_from_token(&mut snapshot, hash, token)
            .await?
        else {
            return Ok(None);
        };
        let visitor = if let Some(account) = account {
            // Access via a different link to this grain isn't consent to reveal identity.
            let existing = link.can_save
                && (account.account_id == link.owner
                    || link.sharer.as_ref() == Some(&account.account_id)
                    || self
                        .db
                        .collection::<Document>("apiTokens")
                        .find_one(doc! {
                            "parentToken":hash, "owner.user.accountId":&account.account_id,
                            "rustSavedLink":true, "revoked":{"$ne":true},
                            "suspended":{"$ne":true}, "trashed":{"$exists":false}
                        })
                        .projection(doc! {"_id":1})
                        .session(&mut snapshot)
                        .await
                        .map_err(storage_error("shared_links.saved"))?
                        .is_some());
            Some(SharedVisitor {
                name: account.name,
                picture: account.picture,
                existing_grain_id: existing.then_some(link.grain_id),
            })
        } else {
            None
        };
        Ok(Some(LinkPreview {
            title: link.title,
            recipient_only: false,
            guests_allowed: link.guests_allowed,
            can_save: link.can_save,
            visitor,
        }))
    }

    async fn read_link_chain(
        &self,
        snapshot: &mut mongodb::ClientSession,
        hash: &str,
        token: Document,
        accept: impl FnMut(&Document) -> Result<bool, Error>,
    ) -> Result<Option<(String, String)>, Error> {
        self.read_cached_link_chain(snapshot, hash, Arc::new(token), None, accept)
            .await
    }

    async fn read_cached_link_chain(
        &self,
        snapshot: &mut mongodb::ClientSession,
        hash: &str,
        mut token: Arc<Document>,
        mut cache: Option<&mut CachedRows>,
        mut accept: impl FnMut(&Document) -> Result<bool, Error>,
    ) -> Result<Option<(String, String)>, Error> {
        let mut seen = HashSet::new();
        let mut id = hash.to_owned();
        let grain_id = token
            .get_str("grainId")
            .map_err(|_| Error::SharedLinkUnavailable)?
            .to_owned();
        loop {
            if token.get_datetime("expiresIfUnused").is_ok() {
                let _ = FIRST_USES.try_with(|(presented, ids)| {
                    if presented == hash {
                        ids.borrow_mut().insert(id.clone());
                    }
                });
            }
            if !seen.insert(id) || token.get_str("grainId").ok() != Some(grain_id.as_str()) {
                return Err(Error::SharedLinkUnavailable);
            }
            if truth(token.get("revoked"))
                || truth(token.get("suspended"))
                || token.contains_key("trashed")
                || token.get_str("objectType").ok() != Some("missing")
                || truth(token.get("frontendRef"))
            {
                return Err(Error::SharedLinkUnavailable);
            }
            if !is_token_vertex(&token) {
                return Ok(None);
            }
            if !accept(&token)? {
                return Ok(None);
            }
            match token.get("parentToken") {
                None => {
                    return Ok(token
                        .get_str("accountId")
                        .ok()
                        .filter(|id| !id.is_empty())
                        .map(|issuer| (grain_id, issuer.to_owned())))
                }
                Some(Bson::String(parent)) if !parent.is_empty() => id = parent.clone(),
                _ => return Ok(None),
            }
            token = snapshot_row(
                cache.as_deref_mut(),
                &id,
                self.sharing_token_row(snapshot, &id),
            )
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
        }
    }

    pub(super) async fn authorize_bearer_view(
        &self,
        snapshot: &mut mongodb::ClientSession,
        hash: &str,
        presented: Document,
        first_use: impl FnMut(&str),
    ) -> Result<Option<(Document, String, Option<String>)>, Error> {
        if !is_bearer_token(&presented) {
            return Err(Error::SharedLinkUnavailable);
        }
        self.authorized_view_chain(snapshot, hash, presented, first_use)
            .await
    }

    pub(super) async fn authorized_view_chain(
        &self,
        snapshot: &mut mongodb::ClientSession,
        hash: &str,
        presented: Document,
        mut first_use: impl FnMut(&str),
    ) -> Result<Option<(Document, String, Option<String>)>, Error> {
        let mut requirements = LinkRequirements::default();
        let mut dependencies = Vec::new();
        let attributed = presented.get_str("accountId").ok().map(str::to_owned);
        let chain = self
            .read_link_chain(snapshot, hash, presented, |token| {
                check_token_expiration(token)?;
                if token.get_datetime("expiresIfUnused").is_ok() {
                    first_use(
                        token
                            .get_str("_id")
                            .map_err(|_| Error::SharedLinkUnavailable)?,
                    );
                }
                let Some(tokens) = requirements.token_dependencies(token) else {
                    return Ok(false);
                };
                dependencies.extend(tokens);
                Ok(true)
            })
            .await?;
        let Some((grain_id, sharer)) = chain else {
            return Ok(None);
        };
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":&grain_id,"trashed":{"$exists":false}})
            .projection(
                doc! {"userId":1,"title":1,"appId":1,"packageId":1,"suspended":1,"identityId":1,"private":1},
            )
            .session(&mut *snapshot)
            .await
            .map_err(storage_error("shared_links.grain"))?
            .ok_or(Error::SharedLinkUnavailable)?;
        if truth(grain.get("suspended")) {
            return Err(Error::SharedLinkUnavailable);
        }
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        if owner.is_empty() || sharer.is_empty() {
            return Ok(None);
        }
        if !self
            .check_token_dependencies(snapshot, dependencies, None, &mut requirements)
            .await?
        {
            return Ok(None);
        }
        if sharer != owner {
            // Basic access is sufficient to open a webkey. The gateway computes
            // the app permissions from the token, even for an identified visitor.
            requirements
                .permissions
                .entry((
                    grain_id.clone(),
                    permissions::Principal::Account(sharer.clone()),
                ))
                .or_default();
        }
        if !self.link_conditions_hold(snapshot, requirements).await? {
            return Ok(None);
        }
        Ok(Some((
            grain,
            grain_id,
            attributed.filter(|id| id == &sharer),
        )))
    }

    async fn link_conditions_hold(
        &self,
        tx: &mut mongodb::ClientSession,
        requirements: LinkRequirements,
    ) -> Result<bool, Error> {
        Ok(self.link_deadline(tx, requirements).await?.is_some())
    }

    async fn link_deadline(
        &self,
        tx: &mut mongodb::ClientSession,
        requirements: LinkRequirements,
    ) -> Result<Option<i64>, Error> {
        let mut until = requirements.earliest_expiry.unwrap_or(i64::MAX);
        for ((grain, principal), bits) in requirements.permissions {
            if !Box::pin(self.prove_permissions(tx, &grain, principal, bits, &mut until, None))
                .await?
            {
                return Ok(None);
            }
        }
        self.check_link_admins(tx, requirements.admins).await?;
        Ok((until > DateTime::now().timestamp_millis()).then_some(until))
    }

    #[cfg(test)]
    pub(super) async fn authorize_object_webkey(
        &self,
        tx: &mut mongodb::ClientSession,
        row: Document,
        first_uses: &mut Vec<String>,
    ) -> Result<(), Error> {
        if !is_bearer_token(&row) {
            return Err(Error::SharedLinkUnavailable);
        }
        self.authorized_object_root(tx, row, first_uses, |_| {})
            .await?
            .filter(|root| root.get_str("wakeLockType").ok() == Some("missing"))
            .ok_or(Error::SharedLinkUnavailable)?;
        Ok(())
    }

    // A supported object or service root has no accountId. Other capability
    // implementations can be dispatched to their own restorer by the caller.
    pub(super) async fn authorized_object_root(
        &self,
        tx: &mut mongodb::ClientSession,
        row: Document,
        first_uses: &mut Vec<String>,
        parent: impl FnMut(&Document),
    ) -> Result<Option<Document>, Error> {
        Ok(self
            .authorized_capability_root(tx, row, first_uses, parent)
            .await?
            .filter(|root| {
                root.contains_key("frontendRef")
                    || root.get_str("objectType").ok() == Some("object")
            }))
    }

    pub(super) async fn authorized_capability_root(
        &self,
        tx: &mut mongodb::ClientSession,
        mut row: Document,
        first_uses: &mut Vec<String>,
        mut parent: impl FnMut(&Document),
    ) -> Result<Option<Document>, Error> {
        let mut seen = HashSet::new();
        let mut requirements = LinkRequirements::default();
        let mut dependencies = Vec::new();
        loop {
            let id = row
                .get_str("_id")
                .map_err(|_| Error::SharedLinkUnavailable)?;
            if row.contains_key("accountId") {
                return Ok(None);
            }
            if !seen.insert(id.to_owned())
                || truth(row.get("revoked"))
                || truth(row.get("suspended"))
                || row.contains_key("trashed")
            {
                return Err(Error::SharedLinkUnavailable);
            }
            check_token_expiration(&row)?;
            if row.get_datetime("expiresIfUnused").is_ok() {
                first_uses.push(id.to_owned());
            }
            dependencies.extend(
                requirements
                    .token_dependencies(&row)
                    .ok_or(Error::SharedLinkUnavailable)?,
            );
            let object = row.get_str("objectType").ok();
            let service = row.get("frontendRef");
            match row.get("parentToken") {
                Some(Bson::String(id)) if object == Some("missing") && service.is_none() => {
                    parent(&row);
                    row = self.sharing_token(tx, id).await?;
                }
                None if object == Some("object")
                    && matches!(
                        (row.get_str("appRefType"), row.get_str("wakeLockType")),
                        (Ok("binData"), Ok("missing"))
                            | (Ok("missing"), Ok("int" | "long" | "double"))
                    )
                    && service.is_none()
                    && row.get_str("grainId").is_ok() =>
                {
                    break
                }
                None if object == Some("missing")
                    && service
                        .and_then(Bson::as_document)
                        .is_some_and(|r| r.len() == 1) =>
                {
                    break
                }
                None if object == Some("missing")
                    && service.is_none()
                    && row.get_str("grainId").is_ok_and(|id| !id.is_empty()) =>
                {
                    break
                }
                None => return Ok(None),
                _ => return Err(Error::SharedLinkUnavailable),
            }
        }
        if !self
            .check_token_dependencies(tx, dependencies, None, &mut requirements)
            .await?
        {
            return Err(Error::SharedLinkUnavailable);
        }
        if self.link_conditions_hold(tx, requirements).await? {
            Ok(Some(row))
        } else {
            Err(Error::SharedLinkUnavailable)
        }
    }

    pub(super) async fn guests_allowed(
        &self,
        tx: &mut mongodb::ClientSession,
    ) -> Result<bool, Error> {
        Ok(!self
            .policy_setting(tx, "organizationSettings")
            .await?
            .as_ref()
            .and_then(Bson::as_document)
            .is_some_and(|s| truth(s.get("disallowGuests"))))
    }

    async fn shared_link(
        &self,
        snapshot: &mut mongodb::ClientSession,
        hash: &str,
    ) -> Result<Option<SharedLink>, Error> {
        let token = self.sharing_token(snapshot, hash).await?;
        self.shared_link_from_token(snapshot, hash, token).await
    }

    async fn shared_link_from_token(
        &self,
        snapshot: &mut mongodb::ClientSession,
        hash: &str,
        token: Document,
    ) -> Result<Option<SharedLink>, Error> {
        let for_sharing = token.get_bool("forSharing").unwrap_or(false);
        let mut first_uses = Vec::new();
        let Some((grain, grain_id, sharer)) = Box::pin(self.authorize_bearer_view(
            snapshot,
            hash,
            token,
            |id| first_uses.push(id.to_owned()),
        ))
        .await?
        else {
            return Ok(None);
        };
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        let guests_allowed = self.guests_allowed(snapshot).await?;
        let title = if sharer.as_deref() == Some(owner) {
            grain.get_str("title").unwrap_or("Shared grain").to_owned()
        } else if let Some(sharer) = &sharer {
            let grant = self
                .db
                .collection::<Document>("apiTokens")
                .find_one(doc! {"grainId":&grain_id,"owner.user.accountId":sharer})
                .sort(doc! {"lastUsed":-1})
                .projection(doc! {"owner.user.title":1})
                .session(snapshot)
                .await
                .map_err(storage_error("shared_links.sharer_title"))?;
            grant
                .as_ref()
                .and_then(|row| at(row, "owner.user.title"))
                .and_then(Bson::as_str)
                .unwrap_or("shared grain")
                .to_owned()
        } else {
            "shared grain".into()
        };
        Ok(Some(SharedLink {
            first_uses,
            can_save: for_sharing && sharer.is_some(),
            sharer,
            owner: owner.to_owned(),
            owner_identity: grain.get_str("identityId").ok().map(str::to_owned),
            private: truth(grain.get("private")),
            grain_id,
            title,
            app_id: grain.get_str("appId").unwrap_or_default().into(),
            package_id: grain.get_str("packageId").unwrap_or_default().into(),
            guests_allowed,
        }))
    }

    pub async fn try_renew_shared_session(
        &self,
        id: &str,
        scope: &str,
        hash: &str,
        login_key: Option<&str>,
    ) -> Result<SharedRenewal, Error> {
        let mut snapshot = self
            .db
            .client()
            .start_session()
            .snapshot(true)
            .await
            .map_err(storage_error("shared_links.snapshot"))?;
        let Some(link) = self.shared_link(&mut snapshot, hash).await? else {
            return Ok(SharedRenewal::Denied);
        };
        if login_key.is_none() && !link.guests_allowed {
            return Err(Error::GuestAccessDisabled);
        }
        let refresh_storage = self.billing_enabled
            || truth(
                self.policy_setting(&mut snapshot, "quotaEnabled")
                    .await?
                    .as_ref(),
            );

        let now = DateTime::now();
        let millis = now.timestamp_millis();
        let mut selector = doc! {
            "_id":id, "rustSharedScope":scope, "rustShellSession":true,
            "grainId":&link.grain_id, "hashedToken":hash, "rustShellLeaseExpires":{"$gt":millis},
            "denied":{"$exists":false},
        };
        let mut expires = millis + super::grain_sessions::LEASE_MS;
        let visitor = if let Some(key) = login_key {
            let account = self.authorize_key(key).await?;
            expires = expires.min(account.expires);
            selector.insert("rustSharedLogin", key);
            selector.insert("identityId", doc! {"$type":"string"});
            selector.insert("userId", &account.account_id);
            Some(account.account_id)
        } else {
            selector.insert("identityId", doc! {"$exists":false});
            selector.insert("userId", doc! {"$exists":false});
            None
        };
        let update = super::grain_sessions::renew_view(millis, expires, visitor.is_none());
        let renewed = self
            .db
            .collection::<Document>("sessions")
            .update_one(selector, update)
            .await
            .map_err(storage_error("shared_links.renew"))?;
        if renewed.matched_count == 0 {
            return Err(Error::SharedLinkUnavailable);
        }
        self.record_session_activity(&link.grain_id, visitor.as_deref(), now)
            .await;
        Ok(if refresh_storage {
            SharedRenewal::RefreshStorage(link.owner)
        } else {
            SharedRenewal::Renewed
        })
    }

    pub(super) async fn record_session_activity(
        &self,
        grain_id: &str,
        visitor: Option<&str>,
        now: DateTime,
    ) {
        // Activity accounting is best effort in the gateway as well. A delayed
        // heartbeat must not move the grain's last-used time backwards.
        if let Err(error) = self
            .db
            .collection::<Document>("grains")
            .update_one(doc! {"_id":grain_id}, doc! {"$max":{"lastUsed":now}})
            .await
            .map_err(storage_error("shared_links.activity"))
        {
            eprintln!("Rust shell guest activity update failed: {error:?}");
        }
        if let Some(visitor) = visitor {
            let activity = async {
                self.db
                    .collection::<Document>("users")
                    .update_one(doc! {"_id":visitor}, doc! {"$max":{"lastActive":now}})
                    .await?;
                self.db
                    .collection::<Document>("apiTokens")
                    .update_many(
                        doc! {"grainId":grain_id,"owner.user.accountId":visitor},
                        doc! {"$max":{"lastUsed":now}},
                    )
                    .await?;
                mongodb::error::Result::Ok(())
            }
            .await;
            if let Err(error) = activity.map_err(storage_error("shared_links.visitor_activity")) {
                eprintln!("Rust shell shared visitor activity update failed: {error:?}");
            }
        }
    }

    #[cfg(test)]
    pub async fn issue_shared_session(
        &self,
        webkey: &str,
        scope: &str,
        mount: SharedMount<'_>,
        login_key: Option<&str>,
    ) -> Result<Option<crate::grain::View>, Error> {
        self.open_shared_session(webkey, scope, mount, login_key, None)
            .await
    }

    pub async fn open_shared_session(
        &self,
        webkey: &str,
        scope: &str,
        mount: SharedMount<'_>,
        login_key: Option<&str>,
        resume: Option<&super::Resume>,
    ) -> Result<Option<crate::grain::View>, Error> {
        super::writes::retry_aborted(|| {
            Box::pin(self.try_issue_shared_session(webkey, scope, mount, login_key, resume))
        })
        .await
    }

    async fn try_issue_shared_session(
        &self,
        webkey: &str,
        scope: &str,
        mount: SharedMount<'_>,
        login_key: Option<&str>,
        resume: Option<&super::Resume>,
    ) -> Result<Option<crate::grain::View>, Error> {
        if let Some(key) = login_key {
            let mut write = self.begin_write_with_key(key).await?;
            let (tx, account) = write.parts();
            let result = self
                .insert_shared_session(tx, webkey, scope, mount, Some((account, key)), resume)
                .await;
            return if matches!(result, Ok(None)) {
                write.abort(result).await
            } else {
                write.finish(result).await
            };
        }
        let mut tx = self
            .db
            .client()
            .start_session()
            .await
            .map_err(storage_error("shared_links.begin"))?;
        tx.start_transaction()
            .read_concern(mongodb::options::ReadConcern::snapshot())
            .await
            .map_err(storage_error("shared_links.begin"))?;
        let view = self
            .insert_shared_session(&mut tx, webkey, scope, mount, None, resume)
            .await?;
        if view.is_some() {
            super::writes::commit_once_more_if_unknown(&mut tx).await?;
        }
        Ok(view)
    }

    async fn insert_shared_session(
        &self,
        tx: &mut mongodb::ClientSession,
        webkey: &str,
        scope: &str,
        mount: SharedMount<'_>,
        visitor: Option<(&Account, &str)>,
        resume: Option<&super::Resume>,
    ) -> Result<Option<crate::grain::View>, Error> {
        let hash = &link_hash(webkey)?;
        let Some(link) = self.shared_link(tx, hash).await? else {
            return Ok(None);
        };
        if visitor.is_none() && !link.guests_allowed {
            return Err(Error::GuestAccessDisabled);
        }
        // Only a domain registered for this bearer link gets a cross-site frame cookie.
        let external = if let Some(host) = mount.domain {
            let linked = self
                .db
                .collection::<Document>("standaloneDomains")
                .find_one(doc! {"_id":host,"token":webkey})
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("shared_links.domain"))?;
            if linked.is_none() {
                return Err(Error::SharedLinkUnavailable);
            }
            true
        } else {
            false
        };
        let id = format!(
            "rs-{}{}",
            if external { "standalone-" } else { "" },
            super::login::secret()?
        );
        let id = resume
            .filter(|r| !r.lease.is_empty())
            .map_or(id, |r| r.lease.clone());
        let host = super::hash(&id);
        let tab = super::hash(&format!("tab:{id}"));
        let now = DateTime::now().timestamp_millis();
        let origin = format!(
            "{}://{}",
            self.main_url.scheme(),
            self.wildcard.replace('*', &format!("ui-{}", &host[..32]))
        );
        let package = self
            .grain_session_package(tx, &link.app_id, &link.package_id)
            .await?;
        let icon_src = self.package_icon(package.as_ref(), false);
        let expires = visitor.map_or(now + super::grain_sessions::LEASE_MS, |(account, _)| {
            account.expires.min(now + super::grain_sessions::LEASE_MS)
        });
        let mut row = doc! {
            "_id":&id,"grainId":&link.grain_id,"hashedToken":hash,"sharersTitle":&link.title,
            "hostId":&host[..32],"tabId":&tab[..32],"timestamp":now,"hasLoaded":false,"parentOrigin":mount.origin,
            "rustShellSession":true,"rustSharedScope":scope,"rustShellLeaseExpires":expires,
            "rustNativeExpiresAt":DateTime::from_millis(expires),
        };
        if let Some((account, login)) = visitor {
            row.insert("userId", &account.account_id);
            row.insert(
                "identityId",
                self.grain_identity(
                    tx,
                    &link.grain_id,
                    &link.owner,
                    link.owner_identity.as_deref(),
                    link.private,
                    &account.user,
                )
                .await?,
            );
            if mount.domain.is_some() {
                let cookie = super::hash(mount.cookie.ok_or(Error::Unauthorized)?);
                let updated = self
                    .db
                    .collection::<Document>("rustShellStandaloneLogins")
                    .update_one(
                        doc! {"cookie":&cookie, "origin":mount.origin, "tokenHash":hash,
                        "phase":"active", "loginKey":login, "expires":{"$gt":DateTime::now()}},
                        doc! {"$inc":{"writeRevision":1}},
                    )
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("standalone.issue"))?;
                if updated.matched_count != 1 {
                    return Err(Error::Unauthorized);
                }
                row.insert("rustStandaloneLogin", cookie);
            }
            row.insert("rustSharedLogin", login);
        }
        self.save_view(tx, row, resume).await?;
        if self.billing_enabled && resume.is_none_or(|r| r.lease.is_empty()) {
            if let Some(sharer) = &link.sharer {
                self.credit_sharing_referral(tx, sharer).await?;
            }
        }
        let title = super::presentation::clipped(&link.title, 256, "Shared grain");
        Ok(Some(crate::grain::View {
            url: format!("{origin}/_sandstorm-init?sessionid={id}&path=%2F"),
            origin,
            lease: id,
            main_href: self
                .main_url
                .join(&format!("/shared/{webkey}"))
                .map_err(|_| Error::Unavailable)?
                .to_string(),
            grain_id: link.grain_id,
            title: title.clone(),
            owner_title: title,
            icon_src,
            pin_icon_src: String::new(),
            owned: false,
            backup_warning: String::new(),
        }))
    }

    pub(super) async fn bearer_principal(
        &self,
        tx: &mut mongodb::ClientSession,
        hash: &str,
    ) -> Result<Principal, Error> {
        if !is_bearer_token(&self.sharing_token(tx, hash).await?) {
            return Err(Error::SharedLinkUnavailable);
        }
        Ok(Principal::Token(hash.to_owned()))
    }

    pub(super) async fn effective_permissions(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        principal: Principal,
        width: usize,
        until: &mut i64,
    ) -> Result<Vec<bool>, Error> {
        let mut covered = HashSet::new();
        let complete = self
            .prove_permissions(
                tx,
                grain,
                principal.clone(),
                (0..width).collect(),
                until,
                Some(&mut covered),
            )
            .await?;
        // A valid path may grant basic access without granting any named bits.
        if !complete
            && covered.is_empty()
            && (width == 0
                || !self
                    .prove_permissions(tx, grain, principal, HashSet::new(), until, None)
                    .await?)
        {
            return Err(Error::GrainUnavailable);
        }
        if *until <= DateTime::now().timestamp_millis() {
            return Err(Error::GrainUnavailable);
        }
        if complete {
            return Ok(vec![true; width]);
        }
        Ok((0..width).map(|bit| covered.contains(&bit)).collect())
    }

    pub(super) async fn require_account_grain_access(
        &self,
        tx: &mut mongodb::ClientSession,
        grain: &str,
        account: &str,
    ) -> Result<(), Error> {
        match self
            .check_permissions_held(
                tx,
                grain,
                permissions::Principal::Account(account.to_owned()),
                HashSet::new(),
            )
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) | Err(Error::SharedLinkUnavailable) => Err(Error::GrainUnavailable),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn grain_identity(
        &self,
        tx: &mut mongodb::ClientSession,
        grain_id: &str,
        owner: &str,
        owner_identity: Option<&str>,
        private: bool,
        user: &Document,
    ) -> Result<String, Error> {
        let identity = |value: Option<&str>| {
            value
                .filter(|id| id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_owned)
                .ok_or(Error::GrainUnavailable)
        };
        let account_id = user.get_str("_id").map_err(|_| Error::GrainUnavailable)?;
        if account_id == owner {
            return identity(owner_identity);
        }
        let tokens = self.db.collection::<Document>("apiTokens");
        // Even a revoked grant records the identity the app already knows.
        if let Some(row) = tokens.find_one(doc! {"grainId":grain_id,"owner.user.accountId":account_id,"owner.user.identityId":{"$exists":true}})
            .projection(doc! {"owner.user.identityId":1}).session(&mut *tx).await.map_err(storage_error("shared_links.identity"))? {
            return identity(at(&row,"owner.user.identityId").and_then(Bson::as_str));
        }
        let mut credentials = credential_ids(user, "loginCredentials");
        credentials.extend(credential_ids(user, "nonloginCredentials"));
        if !credentials.is_empty() {
            let old = self
                .db
                .collection::<Document>("grains")
                .find_one(doc! {"_id":grain_id,"oldUsers.credentialIds":{"$in":credentials}})
                .projection(doc! {"oldUsers.$":1})
                .session(&mut *tx)
                .await
                .map_err(storage_error("shared_links.old_identity"))?;
            if let Some(old) = old {
                let id = identity(
                    old.get_array("oldUsers")
                        .ok()
                        .and_then(|rows| rows.first())
                        .and_then(Bson::as_document)
                        .and_then(|u| u.get_str("identityId").ok()),
                )?;
                let claimed = tokens
                    .find_one(doc! {"grainId":grain_id,"owner.user.identityId":&id})
                    .projection(doc! {"_id":1})
                    .session(&mut *tx)
                    .await
                    .map_err(storage_error("shared_links.claimed_identity"))?;
                if claimed.is_none() {
                    return Ok(id);
                }
            }
        }
        if !private {
            return identity(at(user, "profile.identicon").and_then(Bson::as_str));
        }
        super::login::secret()
    }

    async fn credit_sharing_referral(
        &self,
        tx: &mut mongodb::ClientSession,
        sharer: &str,
    ) -> Result<(), Error> {
        let users = self.db.collection::<Document>("users");
        // Return the previous document so the referrer comes from the exact
        // pending referral that this transaction completed.
        let pending = users.find_one_and_update(
            doc! {"_id":sharer, "referredBy":{"$type":"string","$ne":""}, "referredByComplete":{"$exists":false}},
            doc! {"$rename":{"referredBy":"referredByComplete"}, "$currentDate":{"referredCompleteDate":true}},
        ).projection(doc! {"referredBy":1}).session(&mut *tx)
            .await.map_err(storage_error("shared_links.complete_referral"))?;
        if let Some(pending) = pending {
            let referrer = pending
                .get_str("referredBy")
                .map_err(|_| Error::Unavailable)?;
            users
                .update_one(
                    doc! {"_id":referrer},
                    doc! {"$addToSet":{"referredAccountIds":sharer}},
                )
                .session(&mut *tx)
                .await
                .map_err(storage_error("shared_links.credit_referrer"))?;
        }
        Ok(())
    }
}
