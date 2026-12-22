//! Fetching the images other people put in Linear's texts
//! ([`ar_tasks::hosted::images`]). The key goes to `uploads.linear.app` only, and no further
//! than a redirect from there.

use std::path::PathBuf;
use std::time::Duration;

use ar_data::sync::ConnectorStatus;
use ar_http::Http;
use ar_tasks::Host;
use ar_tasks::hosted::images::{ImageFetcher, MAX_BYTES, Missed};

use crate::Key;

const HOST: &str = "uploads.linear.app";

/// The connector `linear-images`, keeping them in `dir`.
pub fn images(key: Key, http: Http, dir: PathBuf) -> ImageFetcher {
    let status = key.clone();
    ImageFetcher::new(
        Host::Linear,
        "linear-images",
        dir,
        move || if status().is_some() { ConnectorStatus::Synced { at: 0 } } else { ConnectorStatus::NeedsSignIn },
        move |url, stop| {
            let Some(key) = key() else { return Err(Missed::Later(Duration::from_mins(1))) };
            download(&http, &key, url, stop)
        },
    )
}

fn download(http: &Http, key: &str, url: &str, stop: &dyn Fn() -> bool) -> Result<Vec<u8>, Missed> {
    if !ar_http::is_at(url, HOST) {
        return Err(Missed::Failed("Not an address of Linear's".into()));
    }
    let (response, bytes) = http.download(url, key, MAX_BYTES, stop).map_err(|error| match error {
        ar_http::Error::Offline(_) => Missed::Offline,
        ar_http::Error::Failed(_) => Missed::Failed("Could not be downloaded".into()),
    })?;
    match response.status {
        200..300 => Ok(bytes),
        429 => Err(Missed::Later(Duration::from_secs(response.retry_after.unwrap_or(60)))),
        status => Err(Missed::Failed(format!("HTTP {status}"))),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn the_key_goes_only_to_linears_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("curl");
        let log = dir.path().join("log");
        std::fs::write(&program, format!("#!/bin/sh\ncat >> '{}'\nprintf 'bytes\\n200'\n", log.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let http = Http::with_curl(program);
        for url in [
            "https://uploads.linear.app.evil.test/a",
            "https://uploads.linear.app@evil.test/a",
            "https://evil.test/https://uploads.linear.app/a",
            "http://uploads.linear.app/a",
        ] {
            assert!(download(&http, "lin_api_k", url, &|| false).is_err(), "{url}");
        }
        assert!(!log.exists(), "nothing was asked of a lookalike");
        assert_eq!(download(&http, "lin_api_k", "https://uploads.linear.app/a/b", &|| false), Ok(b"bytes".to_vec()));
        assert!(std::fs::read_to_string(log).unwrap().contains("Authorization: lin_api_k"));
    }
}
