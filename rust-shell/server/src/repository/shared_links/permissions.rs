//! Permission proofs rooted in the grain owner’s sharing grants.
use super::{
    at, snapshot_row, storage_error, Bson, CachedRows, Document, Error, HashSet, LinkRequirements,
    Repository,
};
use mongodb::{bson::doc, ClientSession};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Eq, Hash, PartialEq)]
pub(in crate::repository) enum Principal {
    Account(String),
    Token(String),
}

enum Grant<'a> {
    Token(&'a str),
    Recipient(&'a Document),
}

// Rights and deadline carried together along one candidate path to the owner.
struct GrantPath {
    account: String,
    bits: HashSet<usize>,
    until: i64,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct PermissionRequirement {
    grain: String,
    principal: Principal,
    bits: BTreeSet<usize>,
}

#[derive(Default)]
pub(in crate::repository) struct ProofRows {
    grains: CachedRows,
    sharing: CachedRows,
    validity: CachedRows,
}

struct ProofAttempt<'a> {
    repo: &'a Repository,
    until: i64,
    rows: &'a mut ProofRows,
    covered: Option<&'a mut HashSet<usize>>,
    proven: &'a HashMap<PermissionRequirement, i64>,
    missing: HashSet<PermissionRequirement>,
}

impl Repository {
    pub(in crate::repository) async fn check_permissions_held(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        principal: Principal,
        bits: HashSet<usize>,
    ) -> Result<bool, Error> {
        ProofRows::default()
            .permits(self, snapshot, grain_id, principal, bits)
            .await
    }

    pub(super) async fn prove_permissions(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        principal: Principal,
        bits: HashSet<usize>,
        until: &mut i64,
        covered: Option<&mut HashSet<usize>>,
    ) -> Result<bool, Error> {
        let root = PermissionRequirement::new(grain_id, principal, bits);
        ProofRows::default()
            .prove(self, snapshot, root, until, covered)
            .await
    }
}

impl PermissionRequirement {
    fn new(grain: &str, principal: Principal, bits: HashSet<usize>) -> Self {
        Self {
            grain: grain.to_owned(),
            principal,
            bits: bits.into_iter().collect(),
        }
    }
}

impl ProofRows {
    pub(in crate::repository) fn set_grain(&mut self, id: &str, projection: Document) {
        self.grains
            .insert(id.to_owned(), Some(std::sync::Arc::new(projection)));
    }

    // Reuse only immutable reads within the same transaction. Each principal
    // has an independent proof, including expiration and dynamic requirements.
    pub(in crate::repository) async fn permits(
        &mut self,
        repo: &Repository,
        snapshot: &mut ClientSession,
        grain: &str,
        principal: Principal,
        bits: HashSet<usize>,
    ) -> Result<bool, Error> {
        let root = PermissionRequirement::new(grain, principal, bits);
        let mut until = i64::MAX;
        let proven = self.prove(repo, snapshot, root, &mut until, None).await?;
        Ok(proven && until > mongodb::bson::DateTime::now().timestamp_millis())
    }

    async fn prove(
        &mut self,
        repo: &Repository,
        snapshot: &mut ClientSession,
        root: PermissionRequirement,
        until: &mut i64,
        mut covered: Option<&mut HashSet<usize>>,
    ) -> Result<bool, Error> {
        // A condition can recur through another grain or token. Only successful
        // independent proofs wake their dependents; an ungrounded cycle goes idle.
        let mut proven = HashMap::new();
        let mut root_until = i64::MAX;
        let mut dependents =
            HashMap::<PermissionRequirement, HashSet<PermissionRequirement>>::new();
        let mut pending = vec![root.clone()];
        dependents.insert(root.clone(), HashSet::new());
        while let Some(request) = pending.pop() {
            if proven.contains_key(&request) {
                continue;
            }
            let mut attempt = ProofAttempt {
                repo,
                until: i64::MAX,
                rows: self,
                covered: if request == root {
                    if let Some(bits) = covered.as_deref_mut() {
                        bits.clear();
                    }
                    covered.as_deref_mut()
                } else {
                    None
                },
                proven: &proven,
                missing: HashSet::new(),
            };
            match Box::pin(attempt.evaluate(
                snapshot,
                &request.grain,
                request.principal.clone(),
                request.bits.iter().copied().collect(),
            ))
            .await
            {
                Ok(true) => {
                    if request == root {
                        *until = (*until).min(attempt.until);
                        return Ok(true);
                    }
                    pending.extend(dependents.remove(&request).unwrap_or_default());
                    let deadline = attempt.until;
                    proven.insert(request, deadline);
                }
                Ok(false) => {
                    if request == root {
                        root_until = attempt.until;
                    }
                    for required in attempt.missing {
                        let waiting = dependents.entry(required.clone()).or_insert_with(|| {
                            pending.push(required);
                            HashSet::new()
                        });
                        waiting.insert(request.clone());
                    }
                }
                Err(Error::SharedLinkUnavailable) if request != root => (),
                Err(error) => return Err(error),
            }
        }
        if covered.is_some_and(|bits| !bits.is_empty()) {
            *until = (*until).min(root_until);
        }
        Ok(false)
    }
}

impl ProofAttempt<'_> {
    async fn evaluate(
        &mut self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        principal: Principal,
        bits: HashSet<usize>,
    ) -> Result<bool, Error> {
        super::super::observation::network_read("grains", grain_id);
        let load = async {
            self.repo.db.collection::<Document>("grains")
                .find_one(doc! {"_id":grain_id,"trashed":{"$exists":false},"suspended":{"$ne":true}})
                .projection(doc! {"userId":1,"private":1,"cachedViewInfo.permissions":1,"cachedViewInfo.roles":1})
                .session(&mut *snapshot)
                .await
                .map_err(storage_error("shared_links.permissions_held"))
        };
        let grain = snapshot_row(Some(&mut self.rows.grains), grain_id, load)
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
        let owner = grain
            .get_str("userId")
            .map_err(|_| Error::SharedLinkUnavailable)?;
        let width = at(&grain, "cachedViewInfo.permissions")
            .and_then(Bson::as_array)
            .map_or(0, Vec::len);
        let roles = at(&grain, "cachedViewInfo.roles")
            .and_then(Bson::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();

        let within_width = bits.iter().all(|&bit| bit < width);
        let requested_count = bits.len();
        let path = match principal {
            Principal::Account(account) => GrantPath {
                account,
                bits,
                until: i64::MAX,
            },
            Principal::Token(token) => {
                let required = bits.len();
                let Some(path) = self
                    .grant_permission_bits(snapshot, grain_id, Grant::Token(&token), roles, bits)
                    .await?
                else {
                    return Ok(false);
                };
                if !within_width || (self.covered.is_none() && path.bits.len() != required) {
                    return Err(Error::SharedLinkUnavailable);
                }
                path
            }
        };
        let complete = requested_count == path.bits.len();
        if path.account == owner {
            return if within_width {
                if let Some(covered) = &mut self.covered {
                    covered.extend(&path.bits);
                }
                self.until = path.until;
                Ok(complete)
            } else {
                Err(Error::SharedLinkUnavailable)
            };
        }
        if !within_width {
            return Ok(false);
        }
        match grain.get("private") {
            // Legacy public grains grant every account the default role.
            None | Some(Bson::Boolean(false)) => {
                let Some(allowed) = granted_bits(None, roles, &path.bits) else {
                    return Ok(false);
                };
                if let Some(covered) = &mut self.covered {
                    covered.extend(&allowed);
                }
                self.until = path.until;
                Ok(complete && allowed == path.bits)
            }
            Some(Bson::Boolean(true)) => {
                // Only private non-owner proofs need a Mongo cursor and a graph walk.
                let covered =
                    Box::pin(self.recipient_grants_cover(snapshot, grain_id, owner, roles, path))
                        .await?;
                Ok(complete && covered)
            }
            _ => Ok(false),
        }
    }

    // Intersect the role on every ancestor. Even an empty requested mask needs
    // an intact path to the owner to prove basic access.
    async fn grant_permission_bits(
        &mut self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        grant: Grant<'_>,
        roles: &[Bson],
        mut bits: HashSet<usize>,
    ) -> Result<Option<GrantPath>, Error> {
        let mut requirements = LinkRequirements::default();
        let mut dependencies = Vec::new();
        let mut accept = |row: &Document| {
            let Some(tokens) = requirements.token_dependencies(row) else {
                return Ok(false);
            };
            super::check_token_expiration(row)?;
            let Some(allowed) = granted_bits(row.get("roleAssignment"), roles, &bits) else {
                return Ok(false);
            };
            dependencies.extend(tokens);
            bits = allowed;
            Ok(true)
        };
        let parent = match grant {
            Grant::Token(id) => Some(id),
            Grant::Recipient(row) => {
                if let Ok(id) = row.get_str("_id") {
                    super::super::observation::network_read("apiTokens", id);
                }
                if !accept(row)? {
                    return Ok(None);
                }
                match row.get("parentToken") {
                    None => None,
                    Some(Bson::String(id)) if !id.is_empty() => Some(id.as_str()),
                    _ => return Ok(None),
                }
            }
        };
        let issuer = if let Some(id) = parent {
            // A saved grant receives its rights from its parent. Child accountId
            // is denormalized metadata and cannot confer permissions.
            let token = snapshot_row(
                Some(&mut self.rows.sharing),
                id,
                self.repo.sharing_token_row(snapshot, id),
            )
            .await?
            .ok_or(Error::SharedLinkUnavailable)?;
            let Some((source_grain, issuer)) = self
                .repo
                .read_cached_link_chain(snapshot, id, token, Some(&mut self.rows.sharing), accept)
                .await?
            else {
                return Ok(None);
            };
            if source_grain != grain_id {
                return Err(Error::SharedLinkUnavailable);
            }
            issuer
        } else if let Grant::Recipient(row) = grant {
            let Some(issuer) = row.get_str("accountId").ok().filter(|id| !id.is_empty()) else {
                return Ok(None);
            };
            issuer.to_owned()
        } else {
            return Ok(None);
        };
        if !self
            .repo
            .check_token_dependencies(
                snapshot,
                dependencies,
                Some(&mut self.rows.validity),
                &mut requirements,
            )
            .await?
        {
            return Ok(None);
        }
        let mut deadline = requirements.earliest_expiry.unwrap_or(i64::MAX);
        self.repo
            .check_link_admins(snapshot, requirements.admins)
            .await?;
        let mut ready = true;
        for ((grain, principal), bits) in requirements.permissions {
            let required = PermissionRequirement {
                grain,
                principal,
                bits: bits.into_iter().collect(),
            };
            if let Some(until) = self.proven.get(&required) {
                deadline = deadline.min(*until);
            } else {
                self.missing.insert(required);
                ready = false;
            }
        }
        Ok(ready.then_some(GrantPath {
            account: issuer,
            bits,
            until: deadline,
        }))
    }

    async fn recipient_grants_cover(
        &mut self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        owner: &str,
        roles: &[Bson],
        path: GrantPath,
    ) -> Result<bool, Error> {
        // Walk backwards from the recipient. Each (account, permission) needs
        // expanding only once. Basic access also needs a path for an empty mask.
        super::super::observation::network_read("apiTokens", "*");
        let mut bits = path.bits.clone();
        let basic_access = bits.is_empty();
        let mut pending = vec![path];
        let mut visited = HashMap::<String, HashSet<usize>>::new();
        while let Some(GrantPath {
            account,
            bits: mut needed,
            until: path_until,
        }) = pending.pop()
        {
            let first_visit = !visited.contains_key(&account);
            let expanded = visited.entry(account.clone()).or_default();
            needed.retain(|bit| bits.contains(bit) && expanded.insert(*bit));
            if needed.is_empty() && !(basic_access && first_visit) {
                continue;
            }
            let mut grants = self.repo
            .db
            .collection::<Document>("apiTokens")
            .find(doc! {
                "grainId":grain_id,"owner.user.accountId":&account,
                "objectId":{"$exists":false},
                "frontendRef":{"$exists":false},"trashed":{"$exists":false},
                "suspended":{"$ne":true},"revoked":{"$ne":true},
            })
            .projection(
                doc! {"expires":1,"expiresIfUnused":1,"requirements":1,"parentToken":1,"roleAssignment":1,"grainId":1,"accountId":1,"owner.user.accountId":1},
            )
            .session(&mut *snapshot)
            .await
            .map_err(storage_error("shared_links.recipient_grants"))?;
            while let Some(row) = grants
                .next(&mut *snapshot)
                .await
                .transpose()
                .map_err(storage_error("shared_links.recipient_grants"))?
            {
                if row.get_str("grainId").ok() != Some(grain_id)
                    || at(&row, "owner.user.accountId").and_then(Bson::as_str)
                        != Some(account.as_str())
                {
                    continue;
                }
                match self
                    .grant_permission_bits(
                        snapshot,
                        grain_id,
                        Grant::Recipient(&row),
                        roles,
                        needed.clone(),
                    )
                    .await
                {
                    Ok(Some(path)) if path.account == owner => {
                        let allowed = path.bits;
                        if basic_access || !bits.is_disjoint(&allowed) {
                            self.until = self.until.min(path_until).min(path.until);
                        }
                        if let Some(covered) = &mut self.covered {
                            covered.extend(&allowed);
                        }
                        bits.retain(|bit| !allowed.contains(bit));
                        if bits.is_empty() {
                            return Ok(true);
                        }
                    }
                    Ok(Some(mut path)) => {
                        if basic_access || !path.bits.is_empty() {
                            path.until = path_until.min(path.until);
                            pending.push(path);
                        }
                    }
                    // Another grant may still prove these permissions.
                    Ok(None) | Err(Error::SharedLinkUnavailable) => continue,
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(false)
    }
}

pub(in crate::repository) fn role_id(value: &Bson) -> Option<u32> {
    match value {
        Bson::Int32(n) => u32::try_from(*n).ok(),
        Bson::Int64(n) => u32::try_from(*n).ok(),
        Bson::Double(n) if (0.0..=u32::MAX as f64).contains(n) && n.fract() == 0.0 => {
            Some(*n as u32)
        }
        _ => None,
    }
}

fn mask_bit(mask: Option<&Bson>, bit: usize) -> Option<bool> {
    match mask {
        None => Some(false),
        Some(mask) => mask.as_array()?.get(bit).map_or(Some(false), Bson::as_bool),
    }
}

pub(in crate::repository) fn granted_bits(
    assignment: Option<&Bson>,
    roles: &[Bson],
    bits: &HashSet<usize>,
) -> Option<HashSet<usize>> {
    let empty = Document::new();
    let role = match assignment {
        None | Some(Bson::Null) => &empty,
        Some(value) => value.as_document()?,
    };
    let use_default = matches!(assignment, None | Some(Bson::Null)) || role.contains_key("none");
    let all = !use_default && role.contains_key("allAccess");
    let mut base = None;
    if use_default {
        for value in roles {
            let def = value.as_document()?;
            match def.get("default") {
                Some(Bson::Boolean(true)) => {
                    base = def.get("permissions");
                    break;
                }
                Some(Bson::Boolean(false)) | None => (),
                _ => return None,
            }
        }
    } else if !all {
        if let Some(id) = role.get("roleId") {
            let index = role_id(id)? as usize;
            if let Some(def) = roles.get(index) {
                base = def.as_document()?.get("permissions");
            }
        }
    }
    let mut granted = HashSet::new();
    for &bit in bits {
        let allowed = all || mask_bit(base, bit)? || mask_bit(role.get("addPermissions"), bit)?;
        if allowed && !mask_bit(role.get("removePermissions"), bit)? {
            granted.insert(bit);
        }
    }
    Some(granted)
}

#[cfg(test)]
mod tests;
