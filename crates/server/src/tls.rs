/// Control-plane HTTPS clients also trust private roots installed in the bundle.
pub(crate) fn certificate_client() -> std::io::Result<reqwest::ClientBuilder> {
    let mut builder = reqwest::Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    match std::fs::read("/usr/lib/ssl/cert.pem") {
        Ok(pem) => {
            for cert in
                reqwest::Certificate::from_pem_bundle(&pem).map_err(std::io::Error::other)?
            {
                builder = builder.add_root_certificate(cert);
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e),
    }
    Ok(builder)
}
