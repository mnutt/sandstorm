use crate::{outbound_http::server_client, repository::Repository};
use futures::{Stream, StreamExt};
use reqwest::{Response, Url};
use std::time::Duration;

const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) fn package_chunks<'a, S, E>(
    source: S,
    limit: usize,
    too_large: &'a mut bool,
) -> impl Stream<Item = Result<axum::body::Bytes, String>> + 'a
where
    S: Stream<Item = Result<axum::body::Bytes, E>> + Unpin + 'a,
{
    futures::stream::unfold(Some((source, limit, too_large)), |state| async move {
        let (mut source, remaining, too_large) = state?;
        match tokio::time::timeout(IDLE_TIMEOUT, source.next()).await {
            Ok(Some(Ok(bytes))) => match remaining.checked_sub(bytes.len()) {
                Some(left) => Some((Ok(bytes), Some((source, left, too_large)))),
                None => {
                    *too_large = true;
                    Some((Err(super::PACKAGE_TOO_LARGE.into()), None))
                }
            },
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;

    #[tokio::test]
    async fn package_limit_counts_all_chunks_and_stops_on_overflow() {
        let chunk = Bytes::from_static(b"ab");
        for (count, overflow) in [(2, false), (4, true)] {
            let source = futures::stream::iter(vec![Ok::<_, ()>(chunk.clone()); count]);
            let mut too_large = false;
            let result: Vec<_> = package_chunks(source, 4, &mut too_large).collect().await;
            let mut expected = vec![Ok(chunk.clone()), Ok(chunk.clone())];
            if overflow {
                expected.push(Err(crate::package_install::PACKAGE_TOO_LARGE.into()));
            }
            assert_eq!(result, expected);
            assert_eq!(too_large, overflow);
        }
    }
}
