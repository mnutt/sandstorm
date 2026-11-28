//! Permission proofs rooted in the grain owner’s sharing grants.
use super::{at, storage_error, Bson, Document, Error, HashSet, LinkRequirements, Repository};
use mongodb::{bson::doc, ClientSession};

#[derive(Eq, Hash, PartialEq)]
pub(super) enum Principal {
    Account(String),
    Token(String),
}

enum Grant<'a> {
    Webkey(&'a str),
    Recipient(&'a Document),
}

impl Repository {
    pub(super) async fn check_permissions_held(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        principal: Principal,
        bits: HashSet<usize>,
    ) -> Result<bool, Error> {
        let grain = self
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
        let token = match principal {
            Principal::Token(token) => token,
            Principal::Account(account) if account == owner => {
                return if within_width {
                    Ok(true)
                } else {
                    Err(Error::SharedLinkUnavailable)
                };
            }
            Principal::Account(account) => {
                if !within_width {
                    return Ok(false);
                }
                match grain.get("private") {
                    // Legacy grains may predate the private flag. Every account
                    // receives the default role on these grains.
                    None | Some(Bson::Boolean(false)) => {
                        return Ok(
                            granted_bits(None, roles, &bits).is_some_and(|allowed| allowed == bits)
                        );
                    }
                    Some(Bson::Boolean(true)) => (),
                    _ => return Ok(false),
                }
                return self
                    .recipient_grants_cover(snapshot, grain_id, owner, &account, roles, bits)
                    .await;
            }
        };
        let required_count = bits.len();
        let Some(allowed) = self
            .grant_permission_bits(
                snapshot,
                grain_id,
                owner,
                Grant::Webkey(&token),
                roles,
                bits,
            )
            .await?
        else {
            return Ok(false);
        };
        if !within_width || allowed.len() != required_count {
            return Err(Error::SharedLinkUnavailable);
        }
        Ok(true)
    }

    // Intersect the role on every ancestor. Even an empty requested mask needs
    // an intact path to the owner to prove basic access.
    async fn grant_permission_bits(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        owner: &str,
        grant: Grant<'_>,
        roles: &[Bson],
        mut bits: HashSet<usize>,
    ) -> Result<Option<HashSet<usize>>, Error> {
        let mut requirements = LinkRequirements::default();
        let mut dependencies = Vec::new();
        let mut accept = |row: &Document| {
            let Some(tokens) = requirements.token_dependencies(row) else {
                return Ok(false);
            };
            if !requirements.permissions.is_empty()
                || ["expires", "expiresIfUnused"]
                    .iter()
                    .any(|key| !matches!(row.get(*key), None | Some(Bson::Null)))
            {
                return Ok(false);
            }
            let Some(allowed) = granted_bits(row.get("roleAssignment"), roles, &bits) else {
                return Ok(false);
            };
            dependencies.extend(tokens);
            bits = allowed;
            Ok(true)
        };
        let parent = match grant {
            Grant::Webkey(id) => Some(id),
            Grant::Recipient(row) => {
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
        if let Some(id) = parent {
            let Some((source_grain, sharer)) = self.read_link_chain(snapshot, id, accept).await?
            else {
                return Ok(None);
            };
            if source_grain != grain_id {
                return Err(Error::SharedLinkUnavailable);
            }
            if sharer != owner {
                return Ok(None);
            }
        }
        // Dependencies may introduce more admin checks. A nested permissionsHeld
        // condition needs the full graph evaluator to resolve interdependent grants.
        if !self
            .check_token_dependencies(snapshot, dependencies, &mut requirements)
            .await?
            || !requirements.permissions.is_empty()
        {
            return Ok(None);
        }
        self.check_link_admins(snapshot, requirements.admins)
            .await?;
        Ok(Some(bits))
    }

    async fn recipient_grants_cover(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        owner: &str,
        account: &str,
        roles: &[Bson],
        mut bits: HashSet<usize>,
    ) -> Result<bool, Error> {
        // Independent grants to one recipient combine by union.
        // Other paths can still prove the requirement if these grants fall short.
        let mut grants = self
            .db
            .collection::<Document>("apiTokens")
            .find(doc! {
                "grainId":grain_id,"accountId":owner,"owner.user.accountId":account,
                "objectId":{"$exists":false},
                "frontendRef":{"$exists":false},"trashed":{"$exists":false},
                "suspended":{"$ne":true},"revoked":{"$ne":true},
                "expires":null,"expiresIfUnused":null,
            })
            .projection(
                doc! {"requirements":1,"parentToken":1,"roleAssignment":1,"grainId":1,"accountId":1,"owner.user.accountId":1},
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
                || row.get_str("accountId").ok() != Some(owner)
                || at(&row, "owner.user.accountId").and_then(Bson::as_str) != Some(account)
            {
                continue;
            }
            match self
                .grant_permission_bits(
                    snapshot,
                    grain_id,
                    owner,
                    Grant::Recipient(&row),
                    roles,
                    bits.clone(),
                )
                .await
            {
                Ok(Some(allowed)) => bits.retain(|bit| !allowed.contains(bit)),
                // Another grant may still prove these permissions.
                Ok(None) | Err(Error::SharedLinkUnavailable) => continue,
                Err(error) => return Err(error),
            }
            if bits.is_empty() {
                return Ok(true);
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

fn granted_bits(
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
