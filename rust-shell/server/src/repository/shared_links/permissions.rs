//! Permission checks for a bearer token with an unconditional, owner-issued grant chain.
use super::{at, storage_error, Bson, Document, Error, HashSet, Repository};
use mongodb::{bson::doc, ClientSession};

impl Repository {
    pub(super) async fn check_link_permissions(
        &self,
        snapshot: &mut ClientSession,
        grain_id: &str,
        token: &str,
        bits: &HashSet<usize>,
    ) -> Result<bool, Error> {
        let grain = self
            .db
            .collection::<Document>("grains")
            .find_one(doc! {"_id":grain_id,"trashed":{"$exists":false},"suspended":{"$ne":true}})
            .projection(doc! {"userId":1,"cachedViewInfo.permissions":1,"cachedViewInfo.roles":1})
            .session(&mut *snapshot)
            .await
            .map_err(storage_error("shared_links.token_permissions"))?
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

        // Defer conditional grants to the graph evaluator. A condition can refer
        // back to the original link, so it cannot be treated as an independent proof.
        let mut granted = bits.iter().all(|&bit| bit < width);
        let chain = self
            .read_link_chain(snapshot, token, |grant| {
                if !matches!(grant.get("requirements"), None | Some(Bson::Array(_)))
                    || grant.get_array("requirements").is_ok_and(|r| !r.is_empty())
                    || ["expires", "expiresIfUnused"]
                        .iter()
                        .any(|k| !matches!(grant.get(*k), None | Some(Bson::Null)))
                {
                    return Ok(false);
                }
                let Some(allowed) = grant_covers(grant, roles, bits) else {
                    return Ok(false);
                };
                granted &= allowed;
                Ok(true)
            })
            .await?;
        let Some((source_grain, sharer)) = chain else {
            return Ok(false);
        };
        if source_grain != grain_id {
            return Err(Error::SharedLinkUnavailable);
        }
        if sharer != owner {
            return Ok(false);
        }
        if !granted {
            return Err(Error::SharedLinkUnavailable);
        }
        Ok(true)
    }
}

fn mask_bit(mask: Option<&Bson>, bit: usize) -> Option<bool> {
    match mask {
        None => Some(false),
        Some(mask) => mask.as_array()?.get(bit).map_or(Some(false), Bson::as_bool),
    }
}

fn grant_covers(grant: &Document, roles: &[Bson], bits: &HashSet<usize>) -> Option<bool> {
    let assignment = grant.get("roleAssignment");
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
    for &bit in bits {
        let allowed = all || mask_bit(base, bit)? || mask_bit(role.get("addPermissionSet"), bit)?;
        if !allowed || mask_bit(role.get("removePermissionSet"), bit)? {
            return Some(false);
        }
    }
    Some(true)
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
        assert_eq!(grant_covers(&doc! {}, &roles, &read), Some(true));
        assert_eq!(grant_covers(&doc! {}, &roles, &write), Some(false));
        let modified = doc! {"roleAssignment":{"none":null,
        "addPermissionSet":[false,true],"removePermissionSet":[false,true]}};
        assert_eq!(grant_covers(&modified, &roles, &read), Some(true));
        assert_eq!(grant_covers(&modified, &roles, &write), Some(false));
        assert_eq!(grant_covers(&doc! {}, &[], &HashSet::new()), Some(true));
    }
}
