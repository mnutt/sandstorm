use crate::{
    outbound_http::{pinned_client, Route},
    repository::Repository,
};
use reqwest::{Response, Url};
pub async fn download(repo: &Repository, url: &str) -> Result<Response, String> {
    let mut url = Url::parse(url).map_err(|_| "Invalid package URL.")?;
    for redirects in 0..=5 {
        let response = pinned_client(repo, &url, Route::Server)
            .await?
            .get(url.clone())
            .send()
            .await
            .map_err(|_| "Package download failed.")?;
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
