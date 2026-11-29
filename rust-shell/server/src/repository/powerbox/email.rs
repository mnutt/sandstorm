//! Redeem the one-use save made by an email proof, preserving both grants' conditions.
use super::*;

impl Repository {
    pub(crate) async fn check_verifier(&self, template: &Document) -> Result<(), Error> {
        let mut snapshot = self.gateway_snapshot().await?;
        self.check_grant_conditions(&mut snapshot, template).await
    }

    pub(crate) async fn verify_email_proof(
        &self,
        verifier: &Document,
        stage: &str,
        token: &str,
        tab: &str,
        verifier_id: Option<&str>,
    ) -> Result<String, Error> {
        let hash = token_hash(token);
        writes::retry_aborted(|| async {
            let mut tx = self
                .db
                .client()
                .start_session()
                .await
                .map_err(storage_error("powerbox.email_session"))?;
            tx.start_transaction()
                .await
                .map_err(storage_error("powerbox.email_begin"))?;
            let row = self.sharing_token(&mut tx, &hash).await?;
            let owner = doc! {"clientPowerboxOffer":{"sessionId":stage}};
            if row.get_document("owner").ok() != Some(&owner) {
                return Err(Error::GrainUnavailable);
            }
            self.check_grant_conditions(&mut tx, verifier).await?;
            let mut uses = Vec::new();
            let root = self
                .authorized_object_root(&mut tx, row, &mut uses, |_| {})
                .await?;
            let proof = root
                .as_ref()
                .and_then(|r| at(r, "frontendRef.verifiedEmail"))
                .and_then(Bson::as_document);
            let address = proof
                .filter(|p| {
                    p.get_str("tabId").ok() == Some(tab)
                        && verifier_id.is_none_or(|id| p.get_str("verifierId").ok() == Some(id))
                })
                .and_then(|p| p.get_str("address").ok())
                .map(str::to_owned);
            if address.is_some() {
                self.consume_powerbox_first_uses(&mut tx, uses).await?;
            }
            let deleted = self
                .db
                .collection::<Document>("apiTokens")
                .delete_one(doc! {"_id":&hash,"owner":owner})
                .session(&mut tx)
                .await
                .map_err(storage_error("powerbox.consume_email_proof"))?;
            if deleted.deleted_count != 1 {
                return Err(Error::GrainUnavailable);
            }
            writes::commit_once_more_if_unknown(&mut tx).await?;
            address.ok_or(Error::Invalid("Email verification did not match."))
        })
        .await
    }
}
