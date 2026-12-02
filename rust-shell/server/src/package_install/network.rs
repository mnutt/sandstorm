use crate::{outbound_http::server_client, repository::Repository};
use futures::{Stream, StreamExt};
use reqwest::{Response, Url};
use std::time::Duration;

const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) fn package_chunks<S, E>(
    source: S,
) -> impl Stream<Item = Result<axum::body::Bytes, String>>
where
    S: Stream<Item = Result<axum::body::Bytes, E>> + Unpin,
{
    futures::stream::unfold(Some(source), |source| async move {
        let mut source = source?;
        match tokio::time::timeout(IDLE_TIMEOUT, source.next()).await {
            Ok(Some(Ok(bytes))) => Some((Ok(bytes), Some(source))),
            Ok(Some(Err(_))) => Some((Err("Package transfer was interrupted.".into()), None)),
            Err(_) => Some((Err("Package transfer timed out.".into()), None)),
            Ok(None) => None,
        }
    })
}

pub async fn download(repo: &Repository, url: &str) -> Result<Response, String> {
    let mut url = Url::parse(url).map_err(|_| "Invalid package URL.")?;
    for redirects in 0..=5 {
        let response = tokio::time::timeout(IDLE_TIMEOUT, async {
            server_client(repo, &url)
                .await?
                .get(url.clone())
                .send()
                .await
                .map_err(|_| "Package download failed.".to_owned())
        })
        .await
        .map_err(|_| "Package download timed out.")??;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            if redirects == 5 {
                return Err("Package download exceeded the redirect limit.".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
                .ok_or("Invalid package redirect.")?;
            url = url
                .join(location)
                .map_err(|_| "Invalid package redirect.")?;
        } else if response.status() == reqwest::StatusCode::OK {
            return Ok(response);
        } else {
            return Err(format!(
                "Package download returned HTTP {}.",
                response.status().as_u16()
            ));
        }
    }
    unreachable!()
}
