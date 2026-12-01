//! Permission proofs rooted in the grain owner’s sharing grants.
use super::{at, storage_error, Bson, Document, Error, HashSet, LinkRequirements, Repository};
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

#[derive(Clone, Eq, Hash, PartialEq)]
struct PermissionRequirement {
    grain: String,
    principal: Principal,
    bits: BTreeSet<usize>,
}

struct ProofAttempt<'a> {
    repo: &'a Repository,
    until: &'a mut i64,
    covered: Option<&'a mut HashSet<usize>>,
    proven: &'a HashSet<PermissionRequirement>,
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
        let mut until = i64::MAX;
        self.prove_permissions(snapshot, grain_id, principal, bits, &mut until, None)
            .await
    }

    pub(super) async fn prove_permissions(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        principal: Principal,
        bits: HashSet<usize>,
        until: &mut i64,
        mut covered: Option<&mut HashSet<usize>>,
    ) -> Result<bool, Error> {
        let root = PermissionRequirement {
            grain: grain_id.to_owned(),
            principal,
            bits: bits.into_iter().collect(),
        };
        // A condition can recur through another grain or token. Only successful
        // independent proofs wake their dependents; an ungrounded cycle goes idle.
        let mut proven = HashSet::new();
        let mut dependents =
            HashMap::<PermissionRequirement, HashSet<PermissionRequirement>>::new();
        let mut pending = vec![root.clone()];
        dependents.insert(root.clone(), HashSet::new());
        while let Some(request) = pending.pop() {
            if proven.contains(&request) {
                continue;
            }
            let mut attempt = ProofAttempt {
                repo: self,
                until,
                covered: if request == root {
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
                        return Ok(true);
                    }
                    pending.extend(dependents.remove(&request).unwrap_or_default());
                    proven.insert(request);
                }
                Ok(false) => {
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
        let grain = self.repo
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":grain_id,"trashed":{"$exists":false},"suspended":{"$ne":true}})
            .projection(doc! {"userId":1,"private":1,"cachedViewInfo.permissions":1,"cachedViewInfo.roles":1})
            .session(&mut *snapshot)
            .await
            .map_err(storage_error("shared_links.permissions_held"))?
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
        let (account, bits) = match principal {
            Principal::Account(account) => (account, bits),
            Principal::Token(token) => {
                let required = bits.len();
                let Some((issuer, allowed)) = self
                    .grant_permission_bits(snapshot, grain_id, Grant::Token(&token), roles, bits)
                    .await?
                else {
                    return Ok(false);
                };
                if !within_width || (self.covered.is_none() && allowed.len() != required) {
                    return Err(Error::SharedLinkUnavailable);
                }
                (issuer, allowed)
            }
        };
        let complete = requested_count == bits.len();
        if account == owner {
            return if within_width {
                if let Some(covered) = &mut self.covered {
                    covered.extend(&bits);
                }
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
                let Some(allowed) = granted_bits(None, roles, &bits) else {
                    return Ok(false);
                };
                if let Some(covered) = &mut self.covered {
                    covered.extend(&allowed);
                }
                Ok(complete && allowed == bits)
            }
            Some(Bson::Boolean(true)) => {
                // Only private non-owner proofs need a Mongo cursor and a graph walk.
                let covered = Box::pin(
                    self.recipient_grants_cover(snapshot, grain_id, owner, account, roles, bits),
                )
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
    ) -> Result<Option<(String, HashSet<usize>)>, Error> {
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
            let token = self.repo.sharing_token(snapshot, id).await?;
            let Some((source_grain, issuer)) = self
                .repo
                .read_link_chain(snapshot, id, token, accept)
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
            .check_token_dependencies(snapshot, dependencies, &mut requirements)
            .await?
        {
            return Ok(None);
        }
        if let Some(expiry) = requirements.earliest_expiry {
            *self.until = (*self.until).min(expiry);
        }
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
            if !self.proven.contains(&required) {
                self.missing.insert(required);
                ready = false;
            }
        }
        Ok(ready.then_some((issuer, bits)))
    }

    async fn recipient_grants_cover(
        &mut self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        owner: &str,
        account: String,
        roles: &[Bson],
        mut bits: HashSet<usize>,
    ) -> Result<bool, Error> {
        // Walk backwards from the recipient. Each (account, permission) needs
        // expanding only once. Basic access also needs a path for an empty mask.
        super::super::observation::network_read("apiTokens", "*");
        let basic_access = bits.is_empty();
        let mut pending = vec![(account, bits.clone())];
        let mut visited = HashMap::<String, HashSet<usize>>::new();
        while let Some((account, mut needed)) = pending.pop() {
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
                    Ok(Some((issuer, allowed))) if issuer == owner => {
                        if let Some(covered) = &mut self.covered {
                            covered.extend(&allowed);
                        }
                        bits.retain(|bit| !allowed.contains(bit));
                        if bits.is_empty() {
                            return Ok(true);
                        }
                    }
                    Ok(Some((issuer, allowed))) => {
                        if basic_access || !allowed.is_empty() {
                            pending.push((issuer, allowed));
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
            let index = match id {
                Bson::Int32(i) => usize::try_from(*i).ok()?,
                Bson::Int64(i) => usize::try_from(*i).ok()?,
                _ => return None,
            };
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
mod tests {
    use super::*;

    #[test]
    fn default_role_and_permission_overrides() {
        let roles = [
            Bson::Document(doc! {"permissions":[false,true]}),
            Bson::Document(doc! {"default":true,"permissions":[true,false]}),
        ];
        let read = HashSet::from([0]);
        let write = HashSet::from([1]);
        assert_eq!(granted_bits(None, &roles, &read), Some(read.clone()));
        assert_eq!(granted_bits(None, &roles, &write), Some(HashSet::new()));
        let modified = Bson::Document(doc! {"none":null,
        "addPermissions":[false,true],"removePermissions":[false,true]});
        assert_eq!(
            granted_bits(Some(&modified), &roles, &read),
            Some(read.clone())
        );
        assert_eq!(
            granted_bits(Some(&modified), &roles, &write),
            Some(HashSet::new())
        );
        assert_eq!(
            granted_bits(None, &[], &HashSet::new()),
            Some(HashSet::new())
        );
    }
}
