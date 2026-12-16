//! Pull from an approved peer, one grain at a time. Restore uses the same
//! quota checks, staging files and cleanup worker as a local backup upload.
use super::*;
use crate::{
    outbound_http::server_client,
    restore::{self, RestoreSource},
};
use axum::body::Body;
use reqwest::{Method, Url};
use std::collections::HashSet;

async fn request(
    repo: &Repository,
    source: &str,
    method: Method,
    path: &str,
    token: Option<&str>,
) -> Result<reqwest::Response> {
    let url =
        Url::parse(&format!("{source}{path}")).map_err(|_| invalid("Invalid transfer URL."))?;
    let mut req = server_client(repo, &url)
        .await
        .map_err(|e| invalid(&e))?
        .request(method, url)
        .timeout(Duration::from_secs(3600));
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let response = req
        .send()
        .await
        .map_err(|_| invalid("Could not reach the source server."))?;
    if response.status() == StatusCode::TOO_EARLY && token.is_none() {
        return Err((
            StatusCode::TOO_EARLY,
            "Backup is still being prepared.".into(),
        ));
    }
    if response.status() != StatusCode::OK {
        return Err(invalid(&format!(
            "Source returned HTTP {}.",
            response.status()
        )));
    }
    Ok(response)
}
async fn read<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    limit: usize,
) -> Result<T> {
    let bytes = axum::body::to_bytes(Body::from_stream(response.bytes_stream()), limit)
        .await
        .map_err(|_| invalid("Invalid or oversized transfer response."))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| invalid("The source returned invalid transfer data."))
}
#[derive(Deserialize)]
struct List {
    // Preserve the spelling used by Sandstorm's original wire protocol.
    #[serde(rename = "isSansdtormTransferList")]
    marker: bool,
    grains: Vec<Grain>,
}
impl List {
    fn items(mut self) -> Result<Vec<Item>> {
        if self.grains.is_empty() {
            return Err(invalid("The source has no grains to transfer."));
        }
        let mut ids = HashSet::new();
        if !self.marker
            || self.grains.len() > MAX_GRAINS
            || self
                .grains
                .iter()
                .any(|g| g.id.len() > 128 || !crate::backup::valid_id(&g.id) || !ids.insert(&g.id))
        {
            return Err(invalid("Invalid grain list."));
        }
        self.grains.sort_by_key(|g| std::cmp::Reverse(g.last_used));
        Ok(self
            .grains
            .into_iter()
            .map(|grain| Item {
                grain,
                selected: true,
                local_id: None,
                error: None,
            })
            .collect())
    }
}
pub(super) async fn list(repo: &Repository, source: &str, token: &str) -> Result<Vec<Item>> {
    tokio::time::timeout(Duration::from_secs(45), async {
        let response = request(repo, source, Method::GET, "/transfers/list", Some(token)).await?;
        read::<List>(response, 8 * 1024 * 1024).await?.items()
    })
    .await
    .map_err(|_| invalid("Timed out listing grains."))?
}
impl Registry {
    pub(super) async fn revoke(
        &self,
        account: &str,
        id: &str,
        source: &str,
        token: &str,
    ) -> Result<bool> {
        // Fence publication before stopping the worker. Keep the grant until
        // the peer acknowledges DELETE, so a failed request can be retried.
        self.repo.revoke_transfer(account, id, false).await?;
        self.stop(id);
        if !matches!(
            tokio::time::timeout(
                Duration::from_secs(15),
                request(
                    &self.repo,
                    source,
                    Method::DELETE,
                    "/transfers/cancel",
                    Some(token)
                )
            )
            .await,
            Ok(Ok(_))
        ) {
            return Ok(false);
        }
        self.repo.revoke_transfer(account, id, true).await?;
        Ok(true)
    }

    pub(super) async fn copy_queue(
        &self,
        account: &str,
        id: &str,
        session: Session,
        stop: CancellationToken,
    ) -> Result<()> {
        let repo = &self.repo;
        while !stop.is_cancelled() {
            let Some(record) = repo.transfer(account).await?.filter(|t| t.id == id) else {
                break;
            };
            let TransferData::Receive {
                source,
                token,
                items,
                revoking: false,
                ..
            } = record.data
            else {
                break;
            };
            if items.iter().all(|i| i.local_id.is_some()) {
                self.revoke(account, id, &source, &token).await?;
                break;
            }
            let Some(item) = items
                .into_iter()
                .find(|i| i.selected && i.local_id.is_none() && i.error.is_none())
            else {
                break;
            };
            let grain = item.grain.id.clone();
            self.workers.borrow_mut().get_mut(id).unwrap().current = Some(grain.clone());
            // Pause network activity immediately. Once submitted, a restore must
            // run to completion so resuming cannot duplicate a committed grain.
            let result = async {
                let response = tokio::select! {
                    biased;
                    _ = stop.cancelled() => return Ok(None),
                    response = self.fetch_archive(&session,&source,&token,&grain)=>response?,
                };
                let upload = restore::prepare(&session).await?;
                let body = Body::from_stream(response.bytes_stream());
                let received = restore::store_upload_until(
                    repo,
                    &session.file_jobs,
                    &self.directory,
                    &session.token,
                    &upload,
                    body,
                    &stop,
                )
                .await;
                if stop.is_cancelled() || received.is_err() {
                    let _ = repo.cancel_restore_upload(&session.token, &upload).await;
                    if stop.is_cancelled() {
                        return Ok(None);
                    }
                    received?;
                }
                restore::restore(
                    session.clone(),
                    RestoreSource::Transfer(
                        upload,
                        TransferCopy {
                            id: id.to_owned(),
                            grain: item.grain,
                        },
                    ),
                )
                .await
                .map(Some)
            }
            .await;
            self.workers.borrow_mut().get_mut(id).unwrap().current = None;
            if let Err((status, message)) = result {
                let current = repo.transfer(account).await?.filter(|t| t.id == id);
                let Some(Transfer {
                    data:
                        TransferData::Receive {
                            items,
                            revoking: false,
                            ..
                        },
                    ..
                }) = current
                else {
                    break;
                };
                if items
                    .iter()
                    .any(|i| i.grain.id == grain && i.local_id.is_some())
                {
                    continue;
                }
                repo.transfer_error(account, id, &grain, &message).await?;
                if matches!(
                    status,
                    StatusCode::UNAUTHORIZED | StatusCode::PAYMENT_REQUIRED
                ) {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn fetch_archive(
        &self,
        session: &Session,
        source: &str,
        token: &str,
        grain: &str,
    ) -> Result<reqwest::Response> {
        let repo = session.repository.as_ref().ok_or_else(unavailable)?;
        restore::refresh_ldap_quota(session).await?;
        repo.transfer_account(&session.token, true).await?;
        let response = request(
            repo,
            source,
            Method::POST,
            &format!("/transfers/prepare/{grain}"),
            Some(token),
        )
        .await?;
        let metadata = read::<Value>(response, 4096).await?;
        let file = metadata["fileToken"]
            .as_str()
            .filter(|s| s.len() <= 256 && crate::backup::valid_id(s))
            .ok_or_else(|| invalid("Invalid backup reference."))?;
        let path = format!("/downloadBackup/{file}");
        let mut retries = 0;
        let response = loop {
            match request(repo, source, Method::GET, &path, None).await {
                Err((StatusCode::TOO_EARLY, _)) if retries < 60 => {
                    retries += 1;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                result => break result?,
            }
        };
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grain(id: &str, last_used: i64) -> Value {
        json!({"_id":id,"appId":"test","appVersion":1,"packageId":"pkg","title":"Notes","lastUsed":last_used})
    }

    #[test]
    fn transfer_list_is_validated_before_any_restore() {
        let list = |grains: Value| {
            serde_json::from_value::<List>(json!({"isSansdtormTransferList":true,"grains":grains}))
                .unwrap()
                .items()
        };
        assert!(list(json!([])).is_err());
        assert!(list(json!([grain("one", 1), grain("one", 2)])).is_err());
        assert!(list(json!([grain("one", 1), grain("two/three", 2)])).is_err());
        let items = list(json!([grain("first", 1), grain("recent", 42)])).unwrap();
        assert_eq!(items[0].grain.id, "recent");
        assert!(items
            .iter()
            .all(|item| item.selected && item.local_id.is_none()));
    }

    #[test]
    fn transfer_invitations_use_server_origins() {
        assert!(valid_origin("https://sandstorm.example.test:7443"));
        for invalid in [
            "http://example.test",
            "https://example.test/apps",
            "https://example.test?key=x",
            "https://example.test#fragment",
            "https://user@example.test",
        ] {
            assert!(!valid_origin(invalid));
        }
    }
}
